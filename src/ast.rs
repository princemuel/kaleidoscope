//! The Kaleidoscope Abstract Syntax Tree

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::string::ToString as _;
use alloc::vec::{self, Vec};
use core::{fmt, slice};

/// The name given to the function wrapping a top-level expression such as
/// `4 + 5;`, so it can be compiled and run like any other function. No user
/// function can share it: identifiers can't contain `_`.
pub const ANON_EXPR: &str = "__anon_expr";

// Binary operators have precedences in `MIN_PRECEDENCE..=MAX_PRECEDENCE`...
/// The loosest precedence: every binary operator binds tighter than this.
pub const LOWEST_PRECEDENCE: u8 = 0;
pub const MIN_PRECEDENCE: u8 = 1;
pub const MAX_PRECEDENCE: u8 = 100;
// ...and get this one if `def binary` doesn't say.
pub const DEFAULT_BINARY_PRECEDENCE: u8 = 30;

/// How deep the syntax tree may get.
pub const MAX_SYNTAX_TREE_NESTING: usize = 256;

/// A parsed source file: every top-level `def`, `extern` and expression, in
/// order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Program<'a>(pub Vec<Function<'a>>);

impl fmt::Display for Program<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut iter = self.0.iter();
        if let Some(first) = iter.next() {
            write!(f, "{first}")?;
            iter.try_for_each(|item| write!(f, " {item}"))?;
        }
        Ok(())
    }
}

impl<'a> Program<'a> {
    pub fn iter(&self) -> slice::Iter<'_, Function<'a>> { self.0.iter() }
}

impl<'a> IntoIterator for Program<'a> {
    type IntoIter = vec::IntoIter<Function<'a>>;
    type Item = Function<'a>;

    fn into_iter(self) -> Self::IntoIter { self.0.into_iter() }
}

impl<'p, 'a> IntoIterator for &'p Program<'a> {
    type IntoIter = slice::Iter<'p, Function<'a>>;
    type Item = &'p Function<'a>;

    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr<'a> {
    /// `NumberExprAST` - Expression class for numeric literals like `1.0`
    Number(f64),
    /// `VariableExprAST` - Expression class for referencing a variable, like
    /// `a`.
    Variable(&'a str),
    /// `UnaryExprAST` - Expression class for a unary operator. Any character
    /// can be one: whether it means anything is for codegen to decide, by
    /// looking for a `unary<op>` function.
    Unary { op: char, operand: Box<Self> },
    /// `BinaryExprAST` - Expression class for a binary operator. This includes
    /// `=`.
    ///
    /// The codegen treats it as an assignment and requires `lhs` to be a
    /// [`Expr::Variable`].
    Binary { op: char, lhs: Box<Self>, rhs: Box<Self> },
    /// `CallExprAST` - Expression class for function calls.
    Call { callee: &'a str, args: Vec<Self> },
    /// `IfExprAST` - Expression class for `if/then/else`.
    If { condition: Box<Self>, consequence: Box<Self>, alternative: Box<Self> },
    /// `ForExprAST` - Expression class for `for/in`. `step` defaults to `1.0`
    /// when omitted; it is left as `None` here so codegen picks the default.
    For {
        var:   &'a str,
        start: Box<Self>,
        end:   Box<Self>,
        step:  Option<Box<Self>>,
        body:  Box<Self>,
    },
    /// `VarExprAST` - Expression class for `var/in`. A variable with no
    /// initializer is initialized to `0.0` by the parser, as in the tutorial.
    Var { vars: Vec<(&'a str, Self)>, body: Box<Self> },
}

impl fmt::Display for Expr<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(val) => write!(f, "{val}"),
            Self::Variable(name) => f.write_str(name),
            Self::Unary { op, operand } => write!(f, "({op} {operand})"),
            Self::Binary { op, lhs, rhs } => write!(f, "({op} {lhs} {rhs})"),
            Self::Call { callee, args } => {
                write!(f, "(call {callee}")?;
                args.iter().try_for_each(|arg| write!(f, " {arg}"))?;
                f.write_str(")")
            }
            Self::If { condition, consequence, alternative } => {
                write!(f, "(if {condition} {consequence} {alternative})")
            }
            Self::For { var, start, end, step: None, body } => {
                write!(f, "(for {var} {start} {end} {body})")
            }
            Self::For { var, start, end, step: Some(step), body } => {
                write!(f, "(for {var} {start} {end} {step} {body})")
            }
            Self::Var { vars, body } => {
                f.write_str("(var (")?;
                for (idx, (name, init)) in vars.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "({name} {init})")?;
                }
                write!(f, ") {body})")
            }
        }
    }
}

/// What `def unary<op>` / `def binary<op>` defines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Unary(char),
    Binary { op: char, precedence: u8 },
}

impl Operator {
    #[must_use]
    pub const fn is_unary(self) -> bool { matches!(self, Self::Unary(_)) }

    #[must_use]
    pub const fn is_binary(self) -> bool { matches!(self, Self::Binary { .. }) }

    /// The number of parameters a function defining this operator must take.
    #[must_use]
    pub const fn arity(self) -> usize {
        match self {
            Self::Unary(_) => 1,
            Self::Binary { .. } => 2,
        }
    }

    /// The character being defined.
    #[must_use]
    pub const fn symbol(self) -> char {
        match self {
            Self::Unary(op) | Self::Binary { op, .. } => op,
        }
    }
}

impl fmt::Display for Operator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unary(op) => write!(f, "unary{op}"),
            Self::Binary { op, .. } => write!(f, "binary{op}"),
        }
    }
}

/// `PrototypeAST`
///
/// This represents the "prototype" for a function,
/// which captures its name, and its argument names (thus implicitly the number
/// of arguments the function takes). For an operator it also captures which
/// operator it defines and, for a binary one, its precedence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prototype<'a> {
    /// The function's name. the name the codegen defines and looks up.
    pub name:     Cow<'a, str>,
    pub args:     Vec<&'a str>,
    pub operator: Option<Operator>,
}

impl<'a> Prototype<'a> {
    /// An ordinary function.
    #[must_use]
    pub const fn new(name: &'a str, args: Vec<&'a str>) -> Self {
        Self { name: Cow::Borrowed(name), args, operator: None }
    }

    /// A function defining `operator`, named accordingly. It does not check
    /// that `args` has the right length: the parser does, see
    /// [`Operator::arity`].
    #[must_use]
    pub fn new_operator(operator: Operator, args: impl Into<Vec<&'a str>>) -> Self {
        Self {
            name:     Cow::Owned(operator.to_string()),
            args:     args.into(),
            operator: Some(operator),
        }
    }

    #[must_use]
    pub const fn is_unary_op(&self) -> bool { matches!(self.operator, Some(op) if op.is_unary()) }

    #[must_use]
    pub const fn is_binary_op(&self) -> bool { matches!(self.operator, Some(op) if op.is_binary()) }
}

impl fmt::Display for Prototype<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        if let Some(Operator::Binary { precedence, .. }) = self.operator {
            write!(f, " {precedence}")?;
        }

        f.write_str(" (")?;
        for (idx, arg) in self.args.iter().enumerate() {
            if idx > 0 {
                f.write_str(" ")?;
            }
            f.write_str(arg)?;
        }

        f.write_str(")")
    }
}

/// `FunctionAST` - This class represents a function definition itself.
///
/// A function can be either a definition (with body) or an extern
/// (without).
#[derive(Clone, Debug, PartialEq)]
pub struct Function<'a> {
    pub proto: Prototype<'a>,
    pub body:  Option<Expr<'a>>,
}

impl fmt::Display for Function<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(body) = &self.body {
            write!(f, "(def {} {body})", self.proto)
        } else {
            write!(f, "(extern {})", self.proto)
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn num<'a>(value: f64) -> Expr<'a> { Expr::Number(value) }

    fn var(name: &str) -> Expr<'_> { Expr::Variable(name) }

    fn boxed(expr: Expr<'_>) -> Box<Expr<'_>> { Box::new(expr) }

    fn binary<'a>(op: char, lhs: Expr<'a>, rhs: Expr<'a>) -> Expr<'a> {
        Expr::Binary { op, lhs: boxed(lhs), rhs: boxed(rhs) }
    }

    fn proto<'a>(name: &'a str, args: &[&'a str]) -> Prototype<'a> {
        Prototype::new(name, args.to_vec())
    }

    #[test]
    fn leaf_display() {
        assert_eq!(num(4.0).to_string(), "4");
        assert_eq!(num(1.5).to_string(), "1.5");
        assert_eq!(num(0.1).to_string(), "0.1");
        assert_eq!(var("x").to_string(), "x");
    }

    #[test]
    fn unary_and_binary_display() {
        let neg = Expr::Unary { op: '-', operand: boxed(var("a")) };
        assert_eq!(neg.to_string(), "(- a)");

        let not = Expr::Unary { op: '!', operand: boxed(neg) };
        assert_eq!(not.to_string(), "(! (- a))");

        let sum = binary('+', num(1.0), binary('*', var("b"), num(2.0)));
        assert_eq!(sum.to_string(), "(+ 1 (* b 2))");
    }

    #[test]
    fn any_character_can_be_an_operator() {
        assert_eq!(binary('|', var("a"), var("b")).to_string(), "(| a b)");
        assert_eq!(binary(':', var("a"), var("b")).to_string(), "(: a b)");
        assert_eq!(binary('=', var("a"), num(1.0)).to_string(), "(= a 1)");
        assert_eq!(Expr::Unary { op: '@', operand: boxed(num(1.0)) }.to_string(), "(@ 1)");
    }

    #[test]
    fn call_display() {
        let no_args = Expr::Call { callee: "f", args: vec![] };
        assert_eq!(no_args.to_string(), "(call f)");

        let nested = Expr::Call {
            callee: "f",
            args:   vec![num(1.0), Expr::Call { callee: "g", args: vec![var("x")] }],
        };
        assert_eq!(nested.to_string(), "(call f 1 (call g x))");
    }

    #[test]
    fn if_display() {
        let expr = Expr::If {
            condition:   boxed(binary('<', var("x"), num(3.0))),
            consequence: boxed(num(1.0)),
            alternative: boxed(num(2.0)),
        };
        assert_eq!(expr.to_string(), "(if (< x 3) 1 2)");
    }

    #[test]
    fn for_display_shows_the_step_only_when_present() {
        let end = binary('<', var("i"), num(10.0));
        let without = Expr::For {
            var:   "i",
            start: boxed(num(1.0)),
            end:   boxed(end.clone()),
            step:  None,
            body:  boxed(var("i")),
        };
        assert_eq!(without.to_string(), "(for i 1 (< i 10) i)");

        let with = Expr::For {
            var:   "i",
            start: boxed(num(1.0)),
            end:   boxed(end),
            step:  Some(boxed(num(2.0))),
            body:  boxed(var("i")),
        };
        assert_eq!(with.to_string(), "(for i 1 (< i 10) 2 i)");
    }

    #[test]
    fn var_display() {
        let one = Expr::Var { vars: vec![("a", num(1.0))], body: boxed(var("a")) };
        assert_eq!(one.to_string(), "(var ((a 1)) a)");

        let many = Expr::Var {
            vars: vec![("a", num(1.0)), ("b", num(0.0)), ("c", binary('+', num(1.0), num(2.0)))],
            body: boxed(binary('+', var("a"), var("b"))),
        };
        assert_eq!(many.to_string(), "(var ((a 1) (b 0) (c (+ 1 2))) (+ a b))");
    }

    #[test]
    fn operator_arity_and_symbol() {
        let unary = Operator::Unary('!');
        let binary = Operator::Binary { op: '|', precedence: 5 };
        assert_eq!((unary.arity(), unary.symbol()), (1, '!'));
        assert_eq!((binary.arity(), binary.symbol()), (2, '|'));
    }

    #[test]
    fn plain_prototypes_are_not_operators() {
        let p = proto("add", &["x", "y"]);
        assert_eq!(p.name, "add");
        assert_eq!(p.operator, None);
        assert!(!p.is_unary_op() && !p.is_binary_op());
    }

    #[test]
    fn operator_prototypes_are_named_after_their_operator() {
        let unary = Prototype::new_operator(Operator::Unary('-'), vec!["v"]);
        assert_eq!(unary.name, "unary-");
        assert!(unary.is_unary_op() && !unary.is_binary_op());

        let op = Operator::Binary { op: '|', precedence: 5 };
        let binary = Prototype::new_operator(op, vec!["a", "b"]);
        assert_eq!(binary.name, "binary|");
        assert_eq!(binary.operator, Some(op));
        assert!(binary.is_binary_op() && !binary.is_unary_op());
    }

    #[test]
    fn prototype_and_function_display() {
        assert_eq!(proto("add", &["x", "y"]).to_string(), "add (x y)");
        assert_eq!(proto("one", &[]).to_string(), "one ()");

        let unary = Prototype::new_operator(Operator::Unary('!'), vec!["v"]);
        assert_eq!(unary.to_string(), "unary! (v)");

        let op = Operator::Binary { op: '|', precedence: 5 };
        assert_eq!(Prototype::new_operator(op, vec!["a", "b"]).to_string(), "binary| 5 (a b)");

        let def = Function {
            proto: proto("add", &["x", "y"]),
            body:  Some(binary('+', var("x"), var("y"))),
        };
        assert_eq!(def.to_string(), "(def add (x y) (+ x y))");

        let ext = Function { proto: proto("sin", &["x"]), body: None };
        assert_eq!(ext.to_string(), "(extern sin (x))");
    }

    #[test]
    fn program_display_separates_items_with_a_space() {
        assert_eq!(Program::default().to_string(), "");

        let program =
            Program(vec![Function { proto: proto("sin", &["x"]), body: None }, Function {
                proto: proto(ANON_EXPR, &[]),
                body:  Some(num(1.0)),
            }]);
        assert_eq!(program.to_string(), "(extern sin (x)) (def __anon_expr () 1)");
    }

    #[test]
    fn precedence_constants_match_the_tutorials_range() {
        assert_eq!((MIN_PRECEDENCE, MAX_PRECEDENCE, DEFAULT_BINARY_PRECEDENCE), (1, 100, 30));
        assert!((MIN_PRECEDENCE..=MAX_PRECEDENCE).contains(&DEFAULT_BINARY_PRECEDENCE));
    }
}
