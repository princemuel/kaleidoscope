//! The Kaleidoscope Parser

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::iter::Peekable;

use crate::ast::{
    ANON_EXPR,
    DEFAULT_BINARY_PRECEDENCE,
    Expr,
    Function,
    LOWEST_PRECEDENCE,
    MAX_PRECEDENCE,
    MAX_SYNTAX_TREE_NESTING,
    MIN_PRECEDENCE,
    Operator,
    Program,
    Prototype,
};
use crate::error::{Expected, ParseError};
use crate::lexer::Lexer;
use crate::token::Token;

/// Is `source` a valid *prefix* of a program, i.e. would more input help? Every
/// error must be "ran out of input" for this to hold.
#[must_use]
pub fn is_incomplete(source: &str) -> bool {
    Parser::new(Lexer::new(source))
        .parse_program()
        .is_err_and(|errors| errors.iter().all(ParseError::is_incomplete))
}

/// `BinopPrecedence` - This holds the precedence for each binary operator that
/// is defined.
#[derive(Clone, Debug)]
pub struct BinopPrecedence(BTreeMap<char, u8>);

impl Default for BinopPrecedence {
    fn default() -> Self {
        Self(BTreeMap::from([('=', 2), ('<', 10), ('+', 20), ('-', 20), ('*', 40)]))
    }
}

impl BinopPrecedence {
    /// A table with no operators at all.
    #[must_use]
    pub const fn empty() -> Self { Self(BTreeMap::new()) }

    #[must_use]
    pub fn get(&self, op: char) -> Option<u8> { self.0.get(&op).copied() }

    /// Define (or redefine) `op`, returning its previous precedence if it had
    /// one.
    pub fn insert(&mut self, op: char, precedence: u8) -> Option<u8> {
        self.0.insert(op, precedence)
    }
}

#[derive(Debug)]
pub struct Parser<'a> {
    tokens:      Peekable<Lexer<'a>>,
    depth:       usize,
    precedences: BinopPrecedence,
}

impl<'a> Parser<'a> {
    /// A parser that knows the built-in operators.
    #[must_use]
    pub fn new(lexer: Lexer<'a>) -> Self {
        Self::with_precedences(lexer, BinopPrecedence::default())
    }

    /// Consumes the parser and returns its accumulated operator precedences.
    #[must_use]
    pub fn into_precedences(self) -> BinopPrecedence { self.precedences }

    /// A parser that starts out knowing `precedences`: how a REPL carries the
    /// operators defined by earlier input into the next line.
    #[must_use]
    pub fn with_precedences(lexer: Lexer<'a>, precedences: BinopPrecedence) -> Self {
        Self { tokens: lexer.peekable(), depth: 0, precedences }
    }

    /// The operators known so far, including any defined by input already
    /// parsed.
    #[must_use]
    pub const fn precedences(&self) -> &BinopPrecedence { &self.precedences }

    /// Parse everything, collecting every error instead of stopping at the
    /// first.
    ///
    /// # Errors
    ///
    /// Returns a `Vec<ParseError>` containing every syntax error encountered
    /// if any top-level item fails to parse.
    pub fn parse_program(&mut self) -> Result<Program<'a>, Vec<ParseError<'a>>> {
        let mut items = Vec::new();
        let mut errors = Vec::new();

        while let Some(item) = self.next_item() {
            match item {
                Ok(item) => items.push(item),
                Err(error) => errors.push(error),
            }
        }

        if errors.is_empty() { Ok(Program(items)) } else { Err(errors) }
    }

    /// Parse the next top-level item, or `None` once the input is used up.
    ///
    /// This is the tutorial's REPL loop: hand each item to codegen before
    /// parsing the next. Since a `def binary` changes how the *following* input
    /// parses, that is how a driver sees operators the moment they're defined.
    ///
    /// After an error the bad item is skipped, so calling this again carries
    /// on with what follows it.
    pub fn next_item(&mut self) -> Option<Result<Function<'a>, ParseError<'a>>> {
        // `;` only separates top-level items, so any number of them is fine.
        while self.eat(&Token::Semicolon) {}
        let _ = self.tokens.peek()?;

        let start = self.tokens.clone();
        let item = self.parse_item();

        if item.is_err() {
            self.tokens = start;
            self.skip_item();
        }
        Some(item)
    }

    /// toplevel ::= definition | external | expression
    fn parse_item(&mut self) -> Result<Function<'a>, ParseError<'a>> {
        match self.tokens.peek() {
            Some(Token::Def) => self.parse_definition(),
            Some(Token::Extern) => self.parse_extern(),
            _ => self.parse_top_level_expr(),
        }
    }

    /// definition ::= 'def' prototype expression
    fn parse_definition(&mut self) -> Result<Function<'a>, ParseError<'a>> {
        self.advance(); // `def`
        let proto = self.parse_prototype()?;
        let body = self.parse_expr(LOWEST_PRECEDENCE)?;

        // Only now does the operator exist: not in its own body, and not at all
        // if the definition turned out to be malformed.
        if let Some(Operator::Binary { op, precedence }) = proto.operator {
            let _ = self.precedences.insert(op, precedence);
        }
        Ok(Function { proto, body: Some(body) })
    }

    /// external ::= 'extern' prototype
    fn parse_extern(&mut self) -> Result<Function<'a>, ParseError<'a>> {
        self.advance(); // `extern`
        Ok(Function { proto: self.parse_prototype()?, body: None })
    }

    /// toplevelexpr ::= expression
    ///
    /// We make an anonymous proto so the expression can be compiled and run
    /// like any other function.
    fn parse_top_level_expr(&mut self) -> Result<Function<'a>, ParseError<'a>> {
        let body = self.parse_expr(LOWEST_PRECEDENCE)?;
        let proto = Prototype::new(ANON_EXPR, Vec::new());
        Ok(Function { proto, body: Some(body) })
    }

    /// prototype
    ///   ::= id '(' id* ')'
    ///   ::= 'binary' LETTER number? '(' id id ')'
    ///   ::= 'unary' LETTER '(' id ')'
    ///
    /// Parameters are separated by whitespace, not commas: `def add(x y) x + y`
    fn parse_prototype(&mut self) -> Result<Prototype<'a>, ParseError<'a>> {
        enum ProtoKind<'a> {
            Named(&'a str),
            Operator(Operator),
        }

        let kind = match self.next(Expected::FunctionName)? {
            Token::Ident(name) => ProtoKind::Named(name),
            Token::Unary => {
                let op = self.expect_op(Expected::UnaryOperator)?;
                ProtoKind::Operator(Operator::Unary(op))
            }
            Token::Binary => {
                let op = self.expect_op(Expected::BinaryOperator)?;
                let precedence = self.parse_precedence()?;
                ProtoKind::Operator(Operator::Binary { op, precedence })
            }
            actual => {
                return Err(ParseError::UnexpectedToken {
                    expected: Expected::FunctionName,
                    actual,
                });
            }
        };

        let args = self.parse_prototype_params()?;

        match kind {
            ProtoKind::Named(name) => Ok(Prototype::new(name, args)),
            ProtoKind::Operator(op) if args.len() == op.arity() => {
                Ok(Prototype::new_operator(op, args))
            }
            ProtoKind::Operator(_) => Err(ParseError::WrongOperandCount),
        }
    }

    fn parse_prototype_params(&mut self) -> Result<Vec<&'a str>, ParseError<'a>> {
        self.expect(Token::LParen, Expected::PrototypeLParen)?;

        let mut args = Vec::new();
        while let Some(&Token::Ident(arg)) = self.tokens.peek() {
            self.advance();
            args.push(arg);
        }

        self.expect(Token::RParen, Expected::PrototypeRParen)?;
        Ok(args)
    }

    /// A precedence is a number literal in `1..=100`. It is truncated to a
    /// whole number: `5.9` is `5`.
    ///
    /// The optional precedence in `def binary| 5 (a b)`.
    fn parse_precedence(&mut self) -> Result<u8, ParseError<'a>> {
        let Some(&Token::Number(raw)) = self.tokens.peek() else {
            return Ok(DEFAULT_BINARY_PRECEDENCE);
        };

        self.advance();

        raw.parse()
            .ok()
            .filter(|value| (f64::from(MIN_PRECEDENCE)..=f64::from(MAX_PRECEDENCE)).contains(value))
            .and_then(|_| raw.split('.').next()?.parse().ok())
            .ok_or(ParseError::InvalidPrecedence)
    }

    /// expression ::= unary binoprhs
    fn parse_expr(&mut self, min_prec: u8) -> Result<Expr<'a>, ParseError<'a>> {
        let depth = self.depth;
        let result = self.parse_expr_inner(min_prec);
        self.depth = depth;
        result
    }

    /// expression ::= unary (binop unary)*
    fn parse_expr_inner(&mut self, min_prec: u8) -> Result<Expr<'a>, ParseError<'a>> {
        self.deepen()?;
        let lhs = self.parse_unary()?;
        self.parse_binop_rhs(min_prec, lhs)
    }

    /// unary ::= primary | operator unary
    fn parse_unary(&mut self) -> Result<Expr<'a>, ParseError<'a>> {
        let Some(&Token::Char(op)) = self.tokens.peek() else {
            return self.parse_primary_expr();
        };
        self.advance();
        self.deepen()?;

        let operand = Box::new(self.parse_unary()?);
        Ok(Expr::Unary { op, operand })
    }

    /// binoprhs ::= (binop unary)*
    fn parse_binop_rhs(
        &mut self,
        min_prec: u8,
        mut lhs: Expr<'a>,
    ) -> Result<Expr<'a>, ParseError<'a>> {
        while let Some((op, prec)) = self.peek_binary_op()
            && prec > min_prec
        {
            self.advance(); // the operator
            self.deepen()?; // `lhs` is about to become a child of a new node

            let rhs = Box::new(self.parse_expr(prec)?);
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs };
        }
        Ok(lhs)
    }

    /// primary
    ///   ::= identifierexpr | numberexpr | parenexpr | ifexpr | forexpr |
    /// varexpr
    fn parse_primary_expr(&mut self) -> Result<Expr<'a>, ParseError<'a>> {
        match self.next(Expected::Expression)? {
            Token::Number(value) => Self::parse_number_expr(value),
            Token::Ident(name) => self.parse_identifier_expr(name),
            Token::LParen => self.parse_paren_expr(),
            Token::If => self.parse_if_expr(),
            Token::For => self.parse_for_expr(),
            Token::Var => self.parse_var_expr(),
            actual => Err(ParseError::UnexpectedToken { expected: Expected::Expression, actual }),
        }
    }

    /// parenexpr ::= '(' expression ')'
    fn parse_paren_expr(&mut self) -> Result<Expr<'a>, ParseError<'a>> {
        let inner = self.parse_expr(LOWEST_PRECEDENCE)?;
        self.expect(Token::RParen, Expected::RParen)?;
        Ok(inner)
    }

    /// Parses a numeric literal expression (`numberexpr ::= number`).
    fn parse_number_expr(source: &'a str) -> Result<Expr<'a>, ParseError<'a>> {
        source
            .parse::<f64>()
            .ok()
            .filter(|&value| value.is_finite())
            .map(Expr::Number)
            .ok_or(ParseError::InvalidNumber(source))
    }

    /// identifierexpr ::= id | id '(' (expression (',' expression)*)? ')'
    fn parse_identifier_expr(&mut self, name: &'a str) -> Result<Expr<'a>, ParseError<'a>> {
        if !self.eat(&Token::LParen) {
            return Ok(Expr::Variable(name));
        }

        Ok(Expr::Call { callee: name, args: self.parse_call_args()? })
    }

    /// (expression (',' expression)*)? ')', with the opening `(` already
    /// consumed.
    fn parse_call_args(&mut self) -> Result<Vec<Expr<'a>>, ParseError<'a>> {
        let mut args = Vec::new();
        if self.eat(&Token::RParen) {
            return Ok(args);
        }

        loop {
            args.push(self.parse_expr(LOWEST_PRECEDENCE)?);

            if !self.eat(&Token::Comma) {
                break;
            }
        }

        self.expect(Token::RParen, Expected::CallArgSeparatorOrRParen)?;
        Ok(args)
    }

    /// ifexpr ::= 'if' expression 'then' expression 'else' expression
    fn parse_if_expr(&mut self) -> Result<Expr<'a>, ParseError<'a>> {
        let condition = self.parse_expr_boxed()?;
        self.expect(Token::Then, Expected::Then)?;

        let consequence = self.parse_expr_boxed()?;
        self.expect(Token::Else, Expected::Else)?;

        let alternative = self.parse_expr_boxed()?;
        Ok(Expr::If { condition, consequence, alternative })
    }

    /// forexpr ::= 'for' id '=' expression ',' expression (',' expression)?
    /// 'in' expression
    fn parse_for_expr(&mut self) -> Result<Expr<'a>, ParseError<'a>> {
        let var = self.expect_ident(Expected::ForIdentifier)?;
        self.expect(Token::Char('='), Expected::ForEquals)?;

        let start = self.parse_expr_boxed()?;
        self.expect(Token::Comma, Expected::ForStartComma)?;

        let end = self.parse_expr_boxed()?;
        let step = self.eat(&Token::Comma).then(|| self.parse_expr_boxed()).transpose()?;

        self.expect(Token::In, Expected::ForIn)?;
        let body = self.parse_expr_boxed()?;

        Ok(Expr::For { var, start, end, step, body })
    }

    /// varexpr ::= 'var' id ('=' expression)? (',' id ('=' expression)?)* 'in'
    /// expression
    fn parse_var_expr(&mut self) -> Result<Expr<'a>, ParseError<'a>> {
        let mut vars = Vec::new();
        let mut expected = Expected::VarIdentifier;

        loop {
            let name = self.expect_ident(expected)?;
            expected = Expected::VarIdentifierList;

            let init = if self.eat(&Token::Char('=')) {
                self.parse_expr(LOWEST_PRECEDENCE)?
            } else {
                // Default initializer when omitted.
                Expr::Number(0.0)
            };
            vars.push((name, init));

            if !self.eat(&Token::Comma) {
                break;
            }
        }

        self.expect(Token::In, Expected::VarIn)?;

        Ok(Expr::Var { vars, body: self.parse_expr_boxed()? })
    }

    fn parse_expr_boxed(&mut self) -> Result<Box<Expr<'a>>, ParseError<'a>> {
        self.parse_expr(LOWEST_PRECEDENCE).map(Box::new)
    }

    /// The operator character coming up and its precedence, if it is a binary
    /// operator.
    fn peek_binary_op(&mut self) -> Option<(char, u8)> {
        let Some(&Token::Char(op)) = self.tokens.peek() else {
            return None;
        };
        Some((op, self.precedences.get(op)?))
    }

    const fn deepen(&mut self) -> Result<(), ParseError<'a>> {
        if self.depth >= MAX_SYNTAX_TREE_NESTING {
            return Err(ParseError::NestingTooDeep);
        }
        self.depth += 1;
        Ok(())
    }

    fn advance(&mut self) { let _ = self.tokens.next(); }

    /// Consume the next token if it equals expected.
    fn eat(&mut self, expected: &Token<'a>) -> bool { self.tokens.next_if_eq(expected).is_some() }

    fn next(&mut self, expected: Expected) -> Result<Token<'a>, ParseError<'a>> {
        self.tokens.next().ok_or(ParseError::UnexpectedEof { expected })
    }

    fn expect(&mut self, token: Token<'_>, expected: Expected) -> Result<(), ParseError<'a>> {
        match self.next(expected)? {
            actual if actual == token => Ok(()),
            actual => Err(ParseError::UnexpectedToken { expected, actual }),
        }
    }

    fn expect_ident(&mut self, expected: Expected) -> Result<&'a str, ParseError<'a>> {
        match self.next(expected)? {
            Token::Ident(name) => Ok(name),
            actual => Err(ParseError::UnexpectedToken { expected, actual }),
        }
    }

    /// The character being defined by `def unary` / `def binary`.
    fn expect_op(&mut self, expected: Expected) -> Result<char, ParseError<'a>> {
        match self.next(expected)? {
            Token::Char(op) => Ok(op),
            actual => Err(ParseError::UnexpectedToken { expected, actual }),
        }
    }

    /// Error recovery: drop the bad item, up to and including its own ;, or
    /// up to (not including) the next def/extern, since those can only ever
    /// start a new item and items don't need a ; between them.
    ///
    /// Always consumes at least the token the item started with, so the caller
    /// is guaranteed to make progress.
    fn skip_item(&mut self) {
        self.advance();
        while let Some(token) =
            self.tokens.next_if(|token| !matches!(token, Token::Def | Token::Extern))
        {
            if token == Token::Semicolon {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::{String, ToString};
    use alloc::{format, vec};
    use core::assert_matches;

    use super::*;

    fn parse(src: &str) -> Program<'_> {
        Parser::new(Lexer::new(src)).parse_program().expect("parse error")
    }

    fn sexpr(src: &str) -> String { parse(src).to_string() }

    /// The one top-level expression in src, unwrapped from its anonymous
    /// function.
    fn single_expr(src: &str) -> Expr<'_> {
        let Program(mut items) = parse(src);
        assert_eq!(items.len(), 1, "program should contain 1 item: {items:?}");

        let Function { proto, body } = items.remove(0);
        assert_eq!(proto, Prototype::new(ANON_EXPR, vec![]));
        body.expect("a top-level expression has a body")
    }

    fn expr_sexpr(src: &str) -> String { single_expr(src).to_string() }

    fn errors(src: &str) -> Vec<ParseError<'_>> {
        Parser::new(Lexer::new(src)).parse_program().expect_err("expected parse errors")
    }

    fn num<'a>(value: f64) -> Expr<'a> { Expr::Number(value) }

    fn var(name: &str) -> Expr<'_> { Expr::Variable(name) }

    fn binary<'a>(op: char, lhs: Expr<'a>, rhs: Expr<'a>) -> Expr<'a> {
        Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) }
    }

    fn unary(op: char, operand: Expr<'_>) -> Expr<'_> {
        Expr::Unary { op, operand: Box::new(operand) }
    }

    fn call<'a>(callee: &'a str, args: Vec<Expr<'a>>) -> Expr<'a> { Expr::Call { callee, args } }

    fn proto<'a>(name: &'a str, args: &[&'a str]) -> Prototype<'a> {
        Prototype::new(name, args.to_vec())
    }

    fn unexpected(expected: Expected, actual: Token<'_>) -> ParseError<'_> {
        ParseError::UnexpectedToken { expected, actual }
    }

    #[test]
    fn empty_programs() {
        for src in ["", "   \n\t", "# nothing but a comment", ";", ";;; ;"] {
            assert_eq!(parse(src), Program::default(), "input: {src:?}");
        }
    }

    #[test]
    #[expect(clippy::approx_constant)]
    fn number_literals() {
        let tests =
            [("0", 0.0), ("4", 4.0), ("1.5", 1.5), ("3.14159", 3.14159), (".5", 0.5), ("1.", 1.0)];
        for (input, want) in tests {
            assert_eq!(single_expr(input), num(want), "input: {input}");
        }
    }

    #[test]
    fn number_literal_out_of_range_errors() {
        let huge = "9".repeat(400);
        assert_eq!(errors(&huge), [ParseError::InvalidNumber(&huge)]);
    }

    #[test]
    fn variable_expression() {
        assert_eq!(single_expr("foobar;"), var("foobar"));
        assert_eq!(single_expr("x1"), var("x1"));
    }

    #[test]
    fn true_and_false_are_just_variables() {
        assert_eq!(single_expr("true"), var("true"));
        assert_eq!(single_expr("false"), var("false"));
        assert_eq!(sexpr("def true() 1"), "(def true () 1)");
        assert_eq!(sexpr("def f(false) false"), "(def f (false) false)");
    }

    #[test]
    fn parsing_unary_expressions() {
        let tests = [
            ("-15;", '-', num(15.0)),
            ("!5;", '!', num(5.0)),
            ("-foobar;", '-', var("foobar")),
            ("!foobar;", '!', var("foobar")),
            ("-1.5", '-', num(1.5)),
        ];
        for (input, op, operand) in tests {
            assert_eq!(single_expr(input), unary(op, operand), "input: {input}");
        }
    }

    #[test]
    fn any_operator_character_is_a_unary_operator_to_the_parser() {
        // Whether unary~ exists is for codegen to say.
        for op in ['~', '@', '$', '%', '^', '&', '|', '/', '>', '<', '=', '_', '"', '[', ':'] {
            let src = format!("{op}x");
            assert_eq!(single_expr(&src), unary(op, var("x")), "{op}");
        }
    }
    #[test]
    fn unary_operators_nest() {
        assert_eq!(single_expr("!!x"), unary('!', unary('!', var("x"))));
        assert_eq!(expr_sexpr("- ! ~ x"), "(- (! (~ x)))");
    }

    #[test]
    fn parsing_binary_expressions() {
        let tests = [
            ("5 + 5;", '+', num(5.0), num(5.0)),
            ("5 - 5;", '-', num(5.0), num(5.0)),
            ("5 * 5;", '*', num(5.0), num(5.0)),
            ("5 < 5;", '<', num(5.0), num(5.0)),
            ("x = 5;", '=', var("x"), num(5.0)),
            ("foobar + barfoo;", '+', var("foobar"), var("barfoo")),
            ("foobar - barfoo;", '-', var("foobar"), var("barfoo")),
            ("foobar * barfoo;", '*', var("foobar"), var("barfoo")),
            ("foobar < barfoo;", '<', var("foobar"), var("barfoo")),
            ("foobar = barfoo;", '=', var("foobar"), var("barfoo")),
        ];
        for (input, op, lhs, rhs) in tests {
            assert_eq!(single_expr(input), binary(op, lhs, rhs), "input: {input}");
        }
    }

    #[test]
    fn product_binds_tighter_than_sum() {
        assert_eq!(expr_sexpr("1 + 2 * 3"), "(+ 1 (* 2 3))");
    }

    #[test]
    fn unary_binds_tighter_than_every_binary_operator() {
        assert_eq!(expr_sexpr("-a * b"), "(* (- a) b)");
        assert_eq!(expr_sexpr("a * -b"), "(* a (- b))");
        assert_eq!(expr_sexpr("!a < !b"), "(< (! a) (! b))");
    }

    #[test]
    fn parsing_operator_precedence() {
        let tests = [
            ("-a * b", "(* (- a) b)"),
            ("!-a", "(! (- a))"),
            ("- -a", "(- (- a))"),
            ("1 - -2", "(- 1 (- 2))"),
            ("a + b + c", "(+ (+ a b) c)"),
            ("a + b - c", "(- (+ a b) c)"),
            ("a - b - c", "(- (- a b) c)"),
            ("a * b * c", "(* (* a b) c)"),
            ("a + b * c + d * e - f", "(- (+ (+ a (* b c)) (* d e)) f)"),
            ("a < b + c", "(< a (+ b c))"),
            ("a + b < c * d", "(< (+ a b) (* c d))"),
            ("a < b < c", "(< (< a b) c)"),
            ("x = y + 1", "(= x (+ y 1))"),
            ("x = a < b", "(= x (< a b))"),
            ("a < b = c", "(= (< a b) c)"),
            // Every operator is left-associative, `=` included: it is up to
            // codegen to reject `(x = y) = 1`.
            ("x = y = 1", "(= (= x y) 1)"),
            ("3 + 4 * 5 < 3 * 1 + 4 * 5", "(< (+ 3 (* 4 5)) (+ (* 3 1) (* 4 5)))"),
            ("1 + (2 + 3) + 4", "(+ (+ 1 (+ 2 3)) 4)"),
            ("(5 + 5) * 2", "(* (+ 5 5) 2)"),
            ("(5 + 5) * 2 * (5 + 5)", "(* (* (+ 5 5) 2) (+ 5 5))"),
            ("-(5 + 5)", "(- (+ 5 5))"),
            ("!(a < b)", "(! (< a b))"),
            ("((a))", "a"),
            ("a + foo(b * c) + d", "(+ (+ a (call foo (* b c))) d)"),
            ("-foo(x) * 2", "(* (- (call foo x)) 2)"),
        ];
        for (input, want) in tests {
            assert_eq!(expr_sexpr(input), want, "input: {input}");
        }
    }

    #[test]
    fn an_operator_nobody_defined_ends_the_expression() {
        // `/` has no precedence, so `a` is complete, and `/ b` is a new item:
        // the unary operator `/` applied to `b`.
        assert_eq!(sexpr("a / b"), "(def __anon_expr () a) (def __anon_expr () (/ b))");
        assert_eq!(sexpr("1 + 2 > 3"), "(def __anon_expr () (+ 1 2)) (def __anon_expr () (> 3))");
    }

    #[test]
    fn parsing_call_expressions() {
        assert_eq!(
            single_expr("foo(1, 2 * 3, 4 + 5);"),
            call("foo", vec![
                num(1.0),
                binary('*', num(2.0), num(3.0)),
                binary('+', num(4.0), num(5.0)),
            ])
        );
    }

    #[test]
    fn parsing_call_expression_arguments() {
        let tests: [(&str, &str, &[&str]); 4] = [
            ("add();", "add", &[]),
            ("add(1);", "add", &["1"]),
            ("add(1, 2 * 3, 4 + 5);", "add", &["1", "(* 2 3)", "(+ 4 5)"]),
            ("add(a, add(b, c), -d)", "add", &["a", "(call add b c)", "(- d)"]),
        ];
        for (input, expected_callee, expected_args) in tests {
            let Expr::Call { callee, args } = single_expr(input) else {
                panic!("expected call expression for {input}");
            };
            assert_eq!(callee, expected_callee, "input: {input}");

            let rendered: Vec<_> = args.iter().map(ToString::to_string).collect();
            assert_eq!(rendered, expected_args, "input: {input}");
        }
    }

    #[test]
    fn a_call_needs_a_name_not_an_expression() {
        // `(f)` is a complete item, and `(1)` is another: the second `(` does
        // not turn the first expression into a callee.
        assert_eq!(parse("(f)(1)").0.len(), 2);
        assert_eq!(parse("1(2)").0.len(), 2);
    }

    #[test]
    fn whitespace_before_the_arguments_still_makes_a_call() {
        assert_eq!(expr_sexpr("foo (1)"), "(call foo 1)");
    }

    #[test]
    fn call_argument_errors() {
        let tests = [
            ("foo(1 2)", Expected::CallArgSeparatorOrRParen, Token::Number("2")),
            ("foo(1, )", Expected::Expression, Token::RParen),
            ("foo(,)", Expected::Expression, Token::Comma),
        ];
        for (input, expected, actual) in tests {
            assert_eq!(errors(input)[0], unexpected(expected, actual), "{input}");
        }
    }

    #[test]
    fn unclosed_paren_is_an_error() {
        assert_eq!(errors("(1 + 2"), [ParseError::UnexpectedEof { expected: Expected::RParen }]);
        assert_eq!(errors("(1 + 2 3")[0], unexpected(Expected::RParen, Token::Number("3")));
    }

    #[test]
    fn parsing_if_expressions() {
        assert_eq!(single_expr("if x < y then x else y"), Expr::If {
            condition:   Box::new(binary('<', var("x"), var("y"))),
            consequence: Box::new(var("x")),
            alternative: Box::new(var("y")),
        });
    }

    #[test]
    fn if_branches_extend_as_far_as_they_can() {
        assert_eq!(expr_sexpr("if a then b + 1 else c * 2"), "(if a (+ b 1) (* c 2))");
        // The `else` branch swallows everything after it, as in the tutorial.
        assert_eq!(expr_sexpr("1 + if a then b else c + 2"), "(+ 1 (if a b (+ c 2)))");
    }

    #[test]
    fn if_expressions_nest() {
        assert_eq!(expr_sexpr("if a then if b then 1 else 2 else 3"), "(if a (if b 1 2) 3)");
        assert_eq!(expr_sexpr("if a then 1 else if b then 2 else 3"), "(if a 1 (if b 2 3))");
    }

    #[test]
    fn if_errors() {
        let tests = [
            ("if x 1 else 2", Expected::Then, Token::Number("1")),
            ("if x then 1 2", Expected::Else, Token::Number("2")),
            ("if then 1 else 2", Expected::Expression, Token::Then),
            ("if x then else 2", Expected::Expression, Token::Else),
        ];
        for (input, expected, actual) in tests {
            assert_eq!(errors(input)[0], unexpected(expected, actual), "{input}");
        }
    }
    #[test]
    fn else_is_required() {
        assert_eq!(errors("if x then 1"), [ParseError::UnexpectedEof { expected: Expected::Else }]);
    }

    #[test]
    fn parsing_for_expressions() {
        assert_eq!(single_expr("for i = 1, i < 10 in i"), Expr::For {
            var:   "i",
            start: Box::new(num(1.0)),
            end:   Box::new(binary('<', var("i"), num(10.0))),
            step:  None,
            body:  Box::new(var("i")),
        });
    }

    #[test]
    fn parsing_for_expressions_with_a_step() {
        assert_eq!(single_expr("for i = 1, i < 10, 2.5 in f(i)"), Expr::For {
            var:   "i",
            start: Box::new(num(1.0)),
            end:   Box::new(binary('<', var("i"), num(10.0))),
            step:  Some(Box::new(num(2.5))),
            body:  Box::new(call("f", vec![var("i")])),
        });
    }

    #[test]
    fn for_parts_may_be_arbitrary_expressions() {
        assert_eq!(
            expr_sexpr("for i = a + 1, i < b * 2, c - d in i * i"),
            "(for i (+ a 1) (< i (* b 2)) (- c d) (* i i))"
        );
    }

    #[test]
    fn for_expressions_nest_and_compose() {
        assert_eq!(
            expr_sexpr("for i = 0, i < 3 in for j = 0, j < 3 in i + j"),
            "(for i 0 (< i 3) (for j 0 (< j 3) (+ i j)))"
        );
        assert_eq!(expr_sexpr("1 + for i = 0, 1 in i"), "(+ 1 (for i 0 1 i))");
    }

    #[test]
    fn for_errors() {
        let tests = [
            ("for 1 = 1, 2 in 3", Expected::ForIdentifier, Token::Number("1")),
            ("for i 1, 2 in 3", Expected::ForEquals, Token::Number("1")),
            ("for i = 1 2 in 3", Expected::ForStartComma, Token::Number("2")),
            ("for i = 1, 2 3", Expected::ForIn, Token::Number("3")),
            ("for i = 1, 2, 3, 4 in 5", Expected::ForIn, Token::Comma),
        ];
        for (input, expected, actual) in tests {
            assert_eq!(errors(input)[0], unexpected(expected, actual), "{input}");
        }
        assert_eq!(errors("for i = 1, 2 in"), [ParseError::UnexpectedEof {
            expected: Expected::Expression,
        }]);
    }

    #[test]
    fn parsing_var_expressions() {
        assert_eq!(single_expr("var a = 1 in a"), Expr::Var {
            vars: vec![("a", num(1.0))],
            body: Box::new(var("a")),
        });
    }

    #[test]
    fn var_without_an_initializer_starts_at_zero() {
        assert_eq!(single_expr("var a in a"), Expr::Var {
            vars: vec![("a", num(0.0))],
            body: Box::new(var("a")),
        });
    }

    #[test]
    fn var_declares_several_variables() {
        assert_eq!(single_expr("var a = 1, b, c = 3 in a"), Expr::Var {
            vars: vec![("a", num(1.0)), ("b", num(0.0)), ("c", num(3.0))],
            body: Box::new(var("a")),
        });
    }

    #[test]
    fn var_initializers_and_body_are_full_expressions() {
        assert_eq!(
            expr_sexpr("var a = 1 + 2 * 3, b = f(a) in a + b"),
            "(var ((a (+ 1 (* 2 3))) (b (call f a))) (+ a b))"
        );
        assert_eq!(expr_sexpr("1 + var a = 2 in a"), "(+ 1 (var ((a 2)) a))");
        assert_eq!(
            expr_sexpr("var a = 1 in var b = 2 in a + b"),
            "(var ((a 1)) (var ((b 2)) (+ a b)))"
        );
    }

    #[test]
    fn var_errors() {
        let tests = [
            ("var in 1", Expected::VarIdentifier, Token::In),
            ("var 1 = 2 in 3", Expected::VarIdentifier, Token::Number("1")),
            ("var a = in 1", Expected::Expression, Token::In),
            ("var a, in 1", Expected::VarIdentifierList, Token::In),
            ("var a 1", Expected::VarIn, Token::Number("1")),
            ("var a = 1 2", Expected::VarIn, Token::Number("2")),
        ];
        for (input, expected, actual) in tests {
            assert_eq!(errors(input)[0], unexpected(expected, actual), "{input}");
        }
        assert_eq!(errors("var a = 1"), [ParseError::UnexpectedEof { expected: Expected::VarIn }]);
    }

    #[test]
    fn parsing_definitions() {
        assert_eq!(parse("def add(x y) x + y").0, [Function {
            proto: proto("add", &["x", "y"]),
            body:  Some(binary('+', var("x"), var("y"))),
        }]);
        assert_eq!(parse("def one() 1;").0, [Function {
            proto: proto("one", &[]),
            body:  Some(num(1.0)),
        }]);
    }

    #[test]
    fn prototype_parameters_are_separated_by_whitespace() {
        let tests: [(&str, &[&str]); 4] = [
            ("def f() 0", &[]),
            ("def f(x) 0", &["x"]),
            ("def f(x y z) 0", &["x", "y", "z"]),
            ("def f(\n  a\n  b # last\n) 0", &["a", "b"]),
        ];
        for (input, expected) in tests {
            let Program(items) = parse(input);
            assert_eq!(items[0].proto.args, expected, "input: {input}");
        }
    }
    #[test]
    fn commas_do_not_separate_prototype_parameters() {
        assert_eq!(errors("def f(a, b) a"), [unexpected(Expected::PrototypeRParen, Token::Comma)]);
    }

    #[test]
    fn definition_body_is_a_single_expression() {
        assert_eq!(sexpr("def f(x) x * 2"), "(def f (x) (* x 2))");
        assert_eq!(sexpr("def f(x) if x then 1 else 2"), "(def f (x) (if x 1 2))");
    }

    #[test]
    fn parsing_externs() {
        assert_eq!(parse("extern sin(x);").0, [Function {
            proto: proto("sin", &["x"]),
            body:  None,
        }]);
        assert_eq!(sexpr("extern rand()"), "(extern rand ())");
        assert_eq!(sexpr("extern atan2(y x)"), "(extern atan2 (y x))");
    }

    #[test]
    fn top_level_expressions_become_anonymous_functions() {
        assert_eq!(parse("4 + 5;").0, [Function {
            proto: proto(ANON_EXPR, &[]),
            body:  Some(binary('+', num(4.0), num(5.0))),
        }]);
        assert_eq!(sexpr("4 + 5"), "(def __anon_expr () (+ 4 5))");
    }

    #[test]
    fn items_may_be_separated_by_semicolons_or_nothing_at_all() {
        let want = "(def f (x) x) (def g (y) y) (def h (z) z) (extern sin (x)) (def __anon_expr \
                    () (+ 1 2)) (def __anon_expr () 3)";
        assert_eq!(sexpr("def f(x) x; def g(y) y def h(z) z\nextern sin(x) 1 + 2; 3"), want);
        assert_eq!(sexpr(";;def f(x) x;;;def g(y) y;;def h(z) z;extern sin(x);1 + 2;;3;"), want);
    }

    #[test]
    fn comments_may_appear_anywhere() {
        let src = "# a fibonacci function\ndef fib(x) # the argument\n  if x < 3 then 1 # base\n  \
                   else fib(x-1) + fib(x-2) # recurse\n";
        assert_eq!(
            sexpr(src),
            "(def fib (x) (if (< x 3) 1 (+ (call fib (- x 1)) (call fib (- x 2)))))"
        );
    }

    #[test]
    fn the_tutorial_chapter_2_to_5_examples_parse() {
        assert_eq!(sexpr("def foo(x y) x+foo(y, 4.0);"), "(def foo (x y) (+ x (call foo y 4)))");
        assert_eq!(sexpr("def foo(x y) x+y y;"), "(def foo (x y) (+ x y)) (def __anon_expr () y)");
        assert_eq!(sexpr("extern sin(a);"), "(extern sin (a))");
        assert_eq!(
            sexpr(
                "extern putchard(char);\ndef printstar(n)\n  for i = 1, i < n, 1.0 in\n    \
                 putchard(42);"
            ),
            "(extern putchard (char)) (def printstar (n) (for i 1 (< i n) 1 (call putchard 42)))"
        );
    }

    #[test]
    fn parsing_unary_operator_definitions() {
        assert_eq!(parse("def unary-(v) 0-v").0, [Function {
            proto: Prototype::new_operator(Operator::Unary('-'), vec!["v"]),
            body:  Some(binary('-', num(0.0), var("v"))),
        }]);
        assert_eq!(sexpr("def unary!(v) if v then 0 else 1"), "(def unary! (v) (if v 0 1))");
        assert_eq!(sexpr("def unary - (v) v"), "(def unary- (v) v)");
    }

    #[test]
    fn parsing_binary_operator_definitions() {
        let op = Operator::Binary { op: '|', precedence: 5 };
        assert_eq!(parse("def binary| 5 (a b) a").0, [Function {
            proto: Prototype::new_operator(op, vec!["a", "b"]),
            body:  Some(var("a")),
        }]);
        assert_eq!(sexpr("def binary| 5 (a b) a"), "(def binary| 5 (a b) a)");
        assert_eq!(sexpr("def binary | 5 (a b) a"), "(def binary| 5 (a b) a)");
    }

    #[test]
    fn binary_operators_default_to_precedence_30() {
        let Program(items) = parse("def binary% (a b) a");
        assert_eq!(items[0].proto.operator, Some(Operator::Binary { op: '%', precedence: 30 }));
        assert_eq!(items[0].to_string(), "(def binary% 30 (a b) a)");
    }

    #[test]
    fn precedence_is_truncated_to_a_whole_number() {
        let Program(items) = parse("def binary% 5.9 (a b) a");
        assert_eq!(items[0].proto.operator, Some(Operator::Binary { op: '%', precedence: 5 }));
    }

    #[test]
    fn precedence_must_be_between_1_and_100() {
        for (precedence, want) in [("1", 1), ("1.9", 1), ("2", 2), ("99", 99), ("100", 100)] {
            let src = format!("def binary% {precedence} (a b) a");
            let Program(items) = parse(&src);
            assert_eq!(
                items[0].proto.operator,
                Some(Operator::Binary { op: '%', precedence: want }),
                "{precedence}"
            );
        }
        // The range is checked before truncating, as in the tutorial, so
        // `100.9` is out.
        for precedence in ["0", "101", "100.9", "0.5", ".5", "1000", "0.0"] {
            let src = format!("def binary% {precedence} (a b) a");
            assert_eq!(errors(&src)[0], ParseError::InvalidPrecedence, "{precedence}");
        }
    }

    #[test]
    fn operator_definitions_check_the_number_of_parameters() {
        let tests = [
            "def unary-() 0", "def unary-(a b) a", "def binary+ () 0", "def binary+ (a) a",
            "def binary+ 5 (a b c) a",
        ];
        for input in tests {
            assert_eq!(errors(input), [ParseError::WrongOperandCount], "{input}");
        }
    }

    #[test]
    fn any_operator_character_can_be_defined() {
        for op in ['~', '@', '$', '%', '^', '&', '|', '/', '>', '<', '=', '_', '"', '[', ':', '!'] {
            let src = format!("def binary{op} 7 (a b) a; def unary{op}(v) v");
            let Program(items) = parse(&src);
            assert_eq!(items[0].proto.name, format!("binary{op}"));
            assert_eq!(items[1].proto.name, format!("unary{op}"));
        }
    }

    #[test]
    fn only_operator_characters_can_be_defined() {
        let tests = [
            ("def binary 5 (a b) a", Token::Number("5")),
            ("def binary a (a b) a", Token::Ident("a")),
            ("def unary (v) v", Token::LParen),
            ("def unary) (v) v", Token::RParen),
            ("def binary, 5 (a b) a", Token::Comma),
            ("def binary; 5 (a b) a", Token::Semicolon),
            ("def unary if (v) v", Token::If),
            ("def binary . 5 (a b) a", Token::Illegal('.')),
            ("def unary π (v) v", Token::Illegal('π')),
        ];
        let wanted = |input: &str| {
            if input.starts_with("def binary") {
                Expected::BinaryOperator
            } else {
                Expected::UnaryOperator
            }
        };
        for (input, got) in tests {
            assert_eq!(errors(input)[0], unexpected(wanted(input), got), "{input}");
        }
        for input in ["def unary", "def binary"] {
            assert_eq!(errors(input), [ParseError::UnexpectedEof { expected: wanted(input) }]);
        }
    }

    #[test]
    fn prototype_errors() {
        let tests = [
            ("def (x) x", Expected::FunctionName, Token::LParen),
            ("def 1(x) x", Expected::FunctionName, Token::Number("1")),
            ("def if(x) x", Expected::FunctionName, Token::If),
            ("def var(x) x", Expected::FunctionName, Token::Var),
            ("def f x", Expected::PrototypeLParen, Token::Ident("x")),
            ("def f(1) 1", Expected::PrototypeRParen, Token::Number("1")),
            ("def f(x 1) 1", Expected::PrototypeRParen, Token::Number("1")),
            ("extern f x", Expected::PrototypeLParen, Token::Ident("x")),
            ("extern 5", Expected::FunctionName, Token::Number("5")),
        ];
        for (input, expected, actual) in tests {
            assert_eq!(errors(input)[0], unexpected(expected, actual), "{input}");
        }
    }

    #[test]
    fn running_out_of_input_names_what_was_missing() {
        let tests = [
            ("def", Expected::FunctionName),
            ("def f", Expected::PrototypeLParen),
            ("def f(", Expected::PrototypeRParen),
            ("def f(x", Expected::PrototypeRParen),
            ("def f(x)", Expected::Expression),
            ("def unary", Expected::UnaryOperator),
            ("def unary-", Expected::PrototypeLParen),
            ("def binary", Expected::BinaryOperator),
            ("def binary|", Expected::PrototypeLParen),
            ("def binary| 5", Expected::PrototypeLParen),
            ("extern", Expected::FunctionName),
            ("extern f(", Expected::PrototypeRParen),
            ("1 +", Expected::Expression),
            ("-", Expected::Expression),
            ("!!", Expected::Expression),
            ("foo(", Expected::Expression),
            ("foo(1", Expected::CallArgSeparatorOrRParen),
            ("foo(1,", Expected::Expression),
            ("(1", Expected::RParen),
            ("if", Expected::Expression),
            ("if x", Expected::Then),
            ("for", Expected::ForIdentifier),
            ("for i", Expected::ForEquals),
            ("var", Expected::VarIdentifier),
            ("var a", Expected::VarIn),
        ];
        for (input, expected) in tests {
            assert_eq!(errors(input), [ParseError::UnexpectedEof { expected }], "{input}");
        }
    }

    #[test]
    fn operators_must_be_defined_before_they_are_used() {
        // `>` isn't an operator yet where `printdensity` uses it, so `d` is a
        // complete condition and the parser wants `then`.
        let src = "def f(d) if d > 8 then 1 else 0; def binary> 10 (a b) b < a";
        assert_eq!(errors(src), [unexpected(Expected::Then, Token::Char('>'))]);
    }
    #[test]
    fn operator_prototypes_can_be_extern() {
        assert_eq!(sexpr("extern binary| 5 (a b)"), "(extern binary| 5 (a b))");
        assert_eq!(sexpr("extern unary!(v)"), "(extern unary! (v))");
    }

    #[test]
    fn binary_operators_take_effect_for_the_input_after_their_definition() {
        let src = "def binary/ 40 (a b) a; 8 / 2 * 3";
        assert_eq!(sexpr(src), "(def binary/ 40 (a b) a) (def __anon_expr () (* (/ 8 2) 3))");
    }

    #[test]
    fn user_operators_slot_in_between_the_built_in_ones() {
        // `|` at 30 binds looser than `*` (40) but tighter than `+` (20).
        let src = "def binary| 30 (a b) a; a + b | c * d";
        assert_eq!(sexpr(src), "(def binary| 30 (a b) a) (def __anon_expr () (+ a (| b (* c d))))");
    }

    #[test]
    fn operators_are_unknown_until_defined() {
        assert_eq!(sexpr("a | b"), "(def __anon_expr () a) (def __anon_expr () (| b))");
        assert_eq!(
            sexpr("a | b; def binary| 5 (x y) x; a | b"),
            "(def __anon_expr () a) (def __anon_expr () (| b)) (def binary| 5 (x y) x) (def \
             __anon_expr () (| a b))"
        );
    }

    #[test]
    fn built_in_operators_can_be_given_a_new_precedence() {
        assert_eq!(expr_sexpr("1 + 2 * 3"), "(+ 1 (* 2 3))");
        assert_eq!(
            sexpr("def binary+ 50 (a b) a; 1 + 2 * 3"),
            "(def binary+ 50 (a b) a) (def __anon_expr () (* (+ 1 2) 3))"
        );
    }

    #[test]
    fn an_operator_is_not_yet_defined_inside_its_own_body() {
        // As in the tutorial, the precedence is only registered once the
        // whole definition has been read, so `| b` is a separate item.
        assert_eq!(
            sexpr("def binary| 5 (a b) a | b"),
            "(def binary| 5 (a b) a) (def __anon_expr () (| b))"
        );
    }

    #[test]
    fn a_failed_definition_does_not_define_the_operator() {
        let mut parser = Parser::new(Lexer::new("def binary| 5 (a b) +; 1"));
        assert!(parser.parse_program().is_err());
        assert_eq!(parser.precedences().get('|'), None);

        let mut parser = Parser::new(Lexer::new("def binary| 5 (a b) a"));
        assert!(parser.parse_program().is_ok());
        assert_eq!(parser.precedences().get('|'), Some(5));
    }

    #[test]
    fn extern_does_not_define_an_operator() {
        let mut parser = Parser::new(Lexer::new("extern binary| 5 (a b)"));
        assert!(parser.parse_program().is_ok());
        assert_eq!(parser.precedences().get('|'), None);
    }

    #[test]
    fn unary_definitions_do_not_touch_the_precedence_table() {
        let mut parser = Parser::new(Lexer::new("def unary! (v) v"));
        assert!(parser.parse_program().is_ok());
        assert_eq!(parser.precedences().get('!'), None);
    }

    #[test]
    fn precedences_default_to_the_tutorials_built_ins() {
        let table = BinopPrecedence::default();
        let known: Vec<_> = ['=', '<', '+', '-', '*'].iter().map(|&op| table.get(op)).collect();
        assert_eq!(known, [Some(2), Some(10), Some(20), Some(20), Some(40)]);
        for op in ['/', '>', '|', '&', '!', ':', '(', 'a'] {
            assert_eq!(table.get(op), None, "{op}");
        }
        assert_eq!(BinopPrecedence::empty().get('+'), None);
    }

    #[test]
    fn precedences_insert_returns_the_previous_value() {
        let mut table = BinopPrecedence::default();
        assert_eq!(table.insert('|', 5), None);
        assert_eq!(table.insert('|', 6), Some(5));
        assert_eq!(table.insert('+', 25), Some(20));
        assert_eq!(table.get('+'), Some(25));
    }

    #[test]
    fn a_parser_can_start_with_the_operators_of_an_earlier_one() {
        let mut first = Parser::new(Lexer::new("def binary: 1 (x y) y"));
        drop(first.parse_program().expect("parse error"));

        let table = first.precedences().clone();
        let mut second = Parser::with_precedences(Lexer::new("a : b : c"), table);
        assert_eq!(
            second.parse_program().expect("parse error").to_string(),
            "(def __anon_expr () (: (: a b) c))"
        );
    }

    #[test]
    fn a_parser_can_start_with_no_operators_at_all() {
        let mut parser = Parser::with_precedences(Lexer::new("1 + 2"), BinopPrecedence::empty());
        assert_eq!(
            parser.parse_program().expect("parse error").to_string(),
            "(def __anon_expr () 1) (def __anon_expr () (+ 2))"
        );
    }

    #[test]
    fn next_item_parses_one_item_at_a_time() {
        let mut parser = Parser::new(Lexer::new("def f(x) x; ;; 1 + 2"));
        let first = parser.next_item().expect("item").expect("parse error");
        assert_eq!(first.to_string(), "(def f (x) x)");
        let second = parser.next_item().expect("item").expect("parse error");
        assert_eq!(second.to_string(), "(def __anon_expr () (+ 1 2))");
        assert!(parser.next_item().is_none());
        assert!(parser.next_item().is_none(), "and stays exhausted");
    }

    #[test]
    fn next_item_recovers_from_errors_and_carries_on() {
        let mut parser = Parser::new(Lexer::new("1; def (; 2"));
        assert_matches!(parser.next_item(), Some(Ok(_)));
        assert_eq!(
            parser.next_item(),
            Some(Err(unexpected(Expected::FunctionName, Token::LParen)))
        );
        assert_matches!(parser.next_item(), Some(Ok(_)));
        assert!(parser.next_item().is_none());
    }

    #[test]
    fn a_definition_is_visible_to_the_next_item_as_soon_as_it_is_returned() {
        let mut parser = Parser::new(Lexer::new("def binary| 5 (a b) a  x | y"));
        assert_eq!(parser.precedences().get('|'), None);

        let def = parser.next_item().expect("item").expect("parse error");
        assert!(def.proto.is_binary_op());
        assert_eq!(parser.precedences().get('|'), Some(5));

        let expr = parser.next_item().expect("item").expect("parse error");
        assert_eq!(expr.to_string(), "(def __anon_expr () (| x y))");
    }

    /// Chapter 6's operators.
    const CHAPTER_6_OPERATORS: &str = "\
# Logical unary not.
def unary!(v)
  if v then
    0
  else
    1;

# Unary negate.
def unary-(v)
  0-v;

# Define > with the same precedence as <.
def binary> 10 (LHS RHS)
  RHS < LHS;

# Binary logical or, which does not short circuit.
def binary| 5 (LHS RHS)
  if LHS then
    1
  else if RHS then
    1
  else
    0;

# Binary logical and, which does not short circuit.
def binary& 6 (LHS RHS)
  if !LHS then
    0
  else
    !!RHS;

# Define = with slightly lower precedence than relationals.
def binary = 9 (LHS RHS)
  !(LHS < RHS | LHS > RHS);

# Define ':' for sequencing: as a low-precedence operator that ignores operands
# and just returns the RHS.
def binary : 1 (x y) y;
";

    #[test]
    fn the_tutorials_chapter_6_operators_parse() {
        let want = [
            "(def unary! (v) (if v 0 1))",
            "(def unary- (v) (- 0 v))",
            "(def binary> 10 (LHS RHS) (< RHS LHS))",
            "(def binary| 5 (LHS RHS) (if LHS 1 (if RHS 1 0)))",
            "(def binary& 6 (LHS RHS) (if (! LHS) 0 (! (! RHS))))",
            "(def binary= 9 (LHS RHS) (! (| (< LHS RHS) (> LHS RHS))))",
            "(def binary: 1 (x y) y)",
        ];
        let Program(items) = parse(CHAPTER_6_OPERATORS);
        let got: Vec<_> = items.iter().map(ToString::to_string).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn the_tutorials_operators_can_then_be_used() {
        let mut parser = Parser::new(Lexer::new(CHAPTER_6_OPERATORS));
        drop(parser.parse_program().expect("parse error"));
        let table = parser.precedences().clone();

        let tests = [
            ("4 > 3 | !0", "(| (> 4 3) (! 0))"),
            ("a & b | c", "(| (& a b) c)"),
            ("a | b & c", "(| a (& b c))"),
            ("a : b : c", "(: (: a b) c)"),
            ("a = b : c", "(: (= a b) c)"),
            ("-a + b", "(+ (- a) b)"),
            ("a < b & c > d", "(& (< a b) (> c d))"),
        ];
        for (input, want) in tests {
            let mut parser = Parser::with_precedences(Lexer::new(input), table.clone());
            let program = parser.parse_program().expect("parse error");
            assert_eq!(program.to_string(), format!("(def __anon_expr () {want})"), "{input}");
        }
    }

    #[test]
    fn the_tutorials_chapter_7_fibi_parses() {
        let src = "\
def binary : 1 (x y) y;

def fibi(x)
  var a = 1, b = 1, c in
  (for i = 3, i < x in
     c = a + b :
     a = b :
     b = c) :
  b;
";
        assert_eq!(
            sexpr(src),
            "(def binary: 1 (x y) y) (def fibi (x) (var ((a 1) (b 1) (c 0)) (: (for i 3 (< i x) \
             (: (: (= c (+ a b)) (= a b)) (= b c))) b)))"
        );
    }

    #[test]
    fn the_tutorials_chapter_6_mandelbrot_parses() {
        let src = "\
def binary : 1 (x y) y;
def binary > 10 (LHS RHS)
  RHS < LHS;
def binary| 5 (LHS RHS)
  if LHS then 1 else if RHS then 1 else 0;
extern putchard(char);
def printdensity(d)
  if d > 8 then
    putchard(32)  # ' '
  else if d > 4 then
    putchard(46)  # '.'
  else if d > 2 then
    putchard(43)  # '+'
  else
    putchard(42); # '*'
def mandelconverger(real imag iters creal cimag)
  if iters > 255 | (real*real + imag*imag > 4) then
    iters
  else
    mandelconverger(real*real - imag*imag + creal,
                    2*real*imag + cimag,
                    iters+1, creal, cimag);
def mandelhelp(xmin xmax xstep ymin ymax ystep)
  for y = ymin, y < ymax, ystep in (
    (for x = xmin, x < xmax, xstep in
       printdensity(mandelconverger(x,y)))
    : putchard(10)
  );
";
        let Program(items) = parse(src);
        assert_eq!(items.len(), 7, "{items:?}");
        assert_eq!(
            items[5].to_string(),
            "(def mandelconverger (real imag iters creal cimag) (if (| (> iters 255) (> (+ (* \
             real real) (* imag imag)) 4)) iters (call mandelconverger (+ (- (* real real) (* \
             imag imag)) creal) (+ (* (* 2 real) imag) cimag) (+ iters 1) creal cimag)))"
        );
    }

    #[test]
    fn the_new_keywords_cannot_be_used_as_names() {
        for input in ["def binary(x) x", "def f(unary) 1", "var = 1", "binary + 1", "unary"] {
            assert!(!errors(input).is_empty(), "{input}");
        }
    }

    #[test]
    fn tokens_that_start_no_expression_are_errors() {
        let tests = [
            (")", Token::RParen),
            (",", Token::Comma),
            ("then", Token::Then),
            ("else", Token::Else),
            ("in", Token::In),
            ("binary", Token::Binary),
            ("unary", Token::Unary),
            (".", Token::Illegal('.')),
            ("π", Token::Illegal('π')),
            ("\x01", Token::Illegal('\u{1}')),
        ];
        for (input, got) in tests {
            assert_eq!(errors(input), [unexpected(Expected::Expression, got)], "{input:?}");
        }
    }

    #[test]
    fn a_unary_operator_needs_an_operand() {
        assert_eq!(errors("*"), [ParseError::UnexpectedEof { expected: Expected::Expression }]);
        assert_eq!(errors("* )"), [unexpected(Expected::Expression, Token::RParen)]);
        assert_eq!(errors("1 + ;"), [unexpected(Expected::Expression, Token::Semicolon)]);
    }

    #[test]
    fn reports_all_errors() {
        assert_eq!(errors("def f( ; def g x; 7").len(), 2);
        assert_eq!(errors("def (x) 1; 2 + ; extern 5; 3").len(), 3);
    }

    #[test]
    fn recovery_resumes_at_the_next_semicolon() {
        // Only the first and third items are bad; `2 + 3` in between must
        // parse.
        let errs = errors("1 + ; 2 + 3; extern ; 4");
        assert_eq!(errs.len(), 2, "{errs:?}");
    }

    #[test]
    fn recovery_resumes_at_the_next_keyword_when_there_is_no_semicolon() {
        // Without a `;` the bad item can't be told apart from what follows
        // except by `def`/`extern`, so recovery must stop in front of them.
        let errs = errors("def a( def b( def c(");
        assert_eq!(errs.len(), 3, "{errs:?}");
        assert_matches!(errs[2], ParseError::UnexpectedEof { .. });

        let errs = errors("def f(x) x + def g(y) y extern h(");
        assert_eq!(errs.len(), 2, "{errs:?}");
    }

    #[test]
    fn an_unclosed_paren_does_not_swallow_the_rest_of_the_file() {
        let errs = errors("def f(x) (x + 1\ndef g(y) y\ndef h(z) (z\ndef i(w) w");
        assert_eq!(errs.len(), 2, "{errs:?}");
    }

    #[test]
    fn an_error_is_reported_once() {
        let errs = errors("def f(x) x + ) 2 + 3; 4");
        assert_eq!(errs, [unexpected(Expected::Expression, Token::RParen)]);
    }

    #[test]
    fn stray_closing_paren_is_one_error() {
        let errs = errors(") 1; 2");
        assert_eq!(errs.len(), 1, "{errs:?}");
    }

    #[test]
    fn recovery_always_makes_progress() {
        // Every one of these starts with a token that can't begin an item.
        // If recovery didn't consume it, these would loop forever.
        for input in [
            ")", ") ) )", ", , ,", "then", "in else", "= = =", "@ @ @", "def def def",
            "binary unary", ". . .",
        ] {
            assert!(!errors(input).is_empty(), "{input}");
        }
    }

    #[test]
    fn nesting_is_capped_instead_of_overflowing_the_stack() {
        let nested = |n: usize| format!("{}1{}", "(".repeat(n), ")".repeat(n));

        assert_eq!(single_expr(&nested(MAX_SYNTAX_TREE_NESTING - 1)), num(1.0));
        assert_eq!(errors(&nested(MAX_SYNTAX_TREE_NESTING)), [ParseError::NestingTooDeep]);

        for prefix in ["-", "!", "if 1 then ", "for i = 1, 2 in ", "var a in "] {
            assert_eq!(
                errors(&prefix.repeat(MAX_SYNTAX_TREE_NESTING + 1)),
                [ParseError::NestingTooDeep],
                "{prefix:?}"
            );
        }
    }

    #[test]
    fn stacked_unary_operators_are_capped() {
        let ops = |n: usize| format!("{}1", "-".repeat(n));

        assert_matches!(single_expr(&ops(MAX_SYNTAX_TREE_NESTING - 1)), Expr::Unary { .. });
        assert_eq!(errors(&ops(MAX_SYNTAX_TREE_NESTING)), [ParseError::NestingTooDeep]);
    }

    #[test]
    fn nested_calls_are_capped() {
        let calls = |n| format!("{}1{}", "f(".repeat(n), ")".repeat(n));

        assert_matches!(single_expr(&calls(MAX_SYNTAX_TREE_NESTING - 1)), Expr::Call { .. });
        assert_eq!(errors(&calls(MAX_SYNTAX_TREE_NESTING)), [ParseError::NestingTooDeep]);
    }

    #[test]
    fn long_operator_chains_are_capped() {
        let chain = |operators: usize| format!("1{}", " + 1".repeat(operators));

        assert!(matches!(single_expr(&chain(MAX_SYNTAX_TREE_NESTING - 2)), Expr::Binary { .. }));
        assert_eq!(errors(&chain(MAX_SYNTAX_TREE_NESTING - 1)), [ParseError::NestingTooDeep]);
    }

    #[test]
    fn parser_works_again_after_hitting_the_nesting_cap() {
        // The first item is too deep. The second is nearly as deep, so if
        // the depth counter leaked out of the failed item it would fail
        // too, and we'd see two errors instead of one.
        let deep = |n| format!("{}1{}", "(".repeat(n), ")".repeat(n));
        let src = format!(
            "{}; {}; 2 + 3",
            deep(MAX_SYNTAX_TREE_NESTING),
            deep(MAX_SYNTAX_TREE_NESTING - 1)
        );
        assert_eq!(errors(&src), [ParseError::NestingTooDeep]);
    }

    #[test]
    fn incomplete_input_is_detected() {
        for src in [
            "def", "def f(", "def f(x", "def f(x)", "def f(x) x +", "def unary", "def binary",
            "def binary| 5", "def binary| 5 (a", "extern", "extern sin(", "1 +", "-", "(1 + 2",
            "foo(", "foo(1,", "foo(1", "if x", "if x then 1", "if x then 1 else", "for i = 1, 2",
            "for i = 1, 2 in", "var", "var a", "var a = 1", "var a = 1 in",
            "def f(x) if x then 1 else (",
        ] {
            assert!(is_incomplete(src), "should be incomplete: {src:?}");
        }
    }

    #[test]
    fn complete_or_hopeless_input_is_not_incomplete() {
        for src in [
            "", "# just a comment", "1 + 2", "def f(x) x", "extern sin(x)", "if x then 1 else 2",
            "var a = 1 in a", "def (x) x", "def f(a, b) a", "def f x", "def unary-(a b) a",
            "def binary| 0 (a b) a", "def binary 5 (a b) a", "foo(1 2", "if x 1 else 2",
            "for i 1, 2 in 3", "var a 1", ")", "def f(x) x + ) 2", "def f(x) x + ) 2; 1 +", "π",
        ] {
            assert!(!is_incomplete(src), "should not be incomplete: {src:?}");
        }
    }
}
