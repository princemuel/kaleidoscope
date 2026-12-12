use core::iter::FusedIterator;

use crate::token::Token;

#[derive(Clone, Debug)]
pub struct Lexer<'a> {
    rest: &'a str,
}

impl<'a> Lexer<'a> {
    #[must_use]
    pub const fn new(input: &'a str) -> Self { Self { rest: input } }

    /// gettok - Return the next token from the input.
    pub fn gettok(&mut self) -> Token<'a> {
        // Skip any whitespace and comments.
        self.skip_trivia();

        let Some(ch) = self.peek() else {
            return Token::Eof;
        };

        // identifier: [a-zA-Z][a-zA-Z0-9]*
        if ch.is_ascii_alphabetic() {
            return lookup_ident(self.consume_while(|ch| ch.is_ascii_alphanumeric()));
        }
        // number: [0-9]+(\.[0-9]*)? | \.[0-9]+
        if self.at_number() {
            return Token::Number(self.read_number());
        }

        self.advance();

        // Otherwise, just return the character as its own token.
        match ch {
            ',' => Token::Comma,
            ';' => Token::Semicolon,
            '(' => Token::LParen,
            ')' => Token::RParen,
            _ if is_operator_char(ch) => Token::Char(ch),
            _ => Token::Illegal(ch),
        }
    }

    /// Next char, without consuming it.
    fn peek(&self) -> Option<char> { self.rest.chars().next() }

    /// Consume the next char, if any.
    fn advance(&mut self) {
        let mut chars = self.rest.chars();
        let _ = chars.next();
        self.rest = chars.as_str();
    }

    /// Skip whitespace and comments
    fn skip_trivia(&mut self) {
        loop {
            self.rest =
                self.rest.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '\x0B');
            let Some(comment) = self.rest.strip_prefix('#') else { return };
            self.rest = comment.split_once('\n').map_or("", |(_, tail)| tail);
        }
    }

    /// Split off the longest prefix whose chars all satisfy `predicate`.
    fn consume_while(&mut self, predicate: impl Fn(char) -> bool) -> &'a str {
        let rest = self.rest;
        let end = rest.find(|ch: char| !predicate(ch)).unwrap_or(rest.len());
        let (head, tail) = rest.split_at(end);
        self.rest = tail;
        head
    }

    /// Does a number start here? A digit does, and so does a `.` that is
    /// followed by one (`.5`); a lone `.` is not a number.
    fn at_number(&self) -> bool {
        let mut chars = self.rest.chars();
        if let Some(ch) = chars.next() {
            ch.is_ascii_digit() || (ch == '.' && chars.next().is_some_and(|c| c.is_ascii_digit()))
        } else {
            false
        }
    }

    /// Split off a number: digits, then an optional `.` and more digits. At
    /// most one `.`, so `1.2.3` lexes as `1.2` followed by `.3`.
    fn read_number(&mut self) -> &'a str {
        let rest = self.rest;
        let int_len = ascii_digits(rest);
        let (_, after_int) = rest.split_at(int_len);
        let frac_len = after_int.strip_prefix('.').map_or(0, |frac| 1 + ascii_digits(frac));

        let (number, tail) = rest.split_at(int_len + frac_len);
        self.rest = tail;
        number
    }
}

impl<'a> Iterator for Lexer<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let token = self.gettok();
        if token == Token::Eof { None } else { Some(token) }
    }
}

impl FusedIterator for Lexer<'_> {}

/// Length in bytes of the run of ASCII digits at the start of `s`.
fn ascii_digits(s: &str) -> usize { s.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(s.len()) }

/// Can this character be an operator? Any ASCII punctuation can, except the
/// structural `(` `)` `,` `;`, `#` (which starts a comment), and `.` (which
/// is part of a number, and nothing else).
const fn is_operator_char(ch: char) -> bool {
    ch.is_ascii_punctuation() && !matches!(ch, '(' | ')' | ',' | ';' | '#' | '.')
}

#[must_use]
pub const fn lookup_ident(ident: &str) -> Token<'_> {
    match ident {
        "def" => Token::Def,
        "extern" => Token::Extern,
        "if" => Token::If,
        "then" => Token::Then,
        "else" => Token::Else,
        "for" => Token::For,
        "in" => Token::In,
        "binary" => Token::Binary,
        "unary" => Token::Unary,
        "var" => Token::Var,
        _ => Token::Ident(ident),
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString as _;
    use alloc::vec::Vec;

    use super::*;
    use crate::token::Token::*;

    /// Every token up to (not including) `Eof`.
    fn lex(input: &str) -> Vec<Token<'_>> { Lexer::new(input).collect() }

    #[test]
    fn scenario_empty_source_yields_eof() {
        let mut lexer = Lexer::new("");
        assert_eq!(Eof, lexer.gettok());
        assert_eq!(Eof, lexer.gettok(), "Eof is sticky");
    }

    #[test]
    fn scenario_only_whitespace_yields_eof() {
        let mut lexer = Lexer::new("   \t\n\r\n   ");
        assert_eq!(Eof, lexer.gettok());
    }

    #[test]
    fn scenario_only_comment_yields_eof() {
        let mut lexer = Lexer::new("# this is a comment");
        assert_eq!(Eof, lexer.gettok());
    }

    #[test]
    fn scenario_comment_is_skipped_before_token() {
        let mut lexer = Lexer::new("# comment\ndef");
        assert_eq!(Def, lexer.gettok());
        assert_eq!(Eof, lexer.gettok());
    }

    #[test]
    fn scenario_comment_is_skipped_after_token() {
        let mut lexer = Lexer::new("def # comment");
        assert_eq!(Def, lexer.gettok());
        assert_eq!(Eof, lexer.gettok());
    }

    #[test]
    fn scenario_comment_does_not_swallow_the_next_line() {
        let mut lexer = Lexer::new("# line one\ndef foo");
        assert_eq!(Def, lexer.gettok());
        assert_eq!(Ident("foo"), lexer.gettok());
        assert_eq!(Eof, lexer.gettok());
    }

    #[test]
    fn scenario_comments_are_all_skipped() {
        let mut lexer = Lexer::new("# one\n# two\n# three\nextern");
        assert_eq!(Extern, lexer.gettok());
        assert_eq!(Eof, lexer.gettok());
    }

    #[test]
    fn scenario_comment_handles_windows_line_endings() {
        assert_eq!(lex("# one\r\n1 # two\r\n2"), [Number("1"), Number("2")]);
    }

    #[test]
    fn scenario_hash_inside_code_starts_a_comment_not_an_operator() {
        assert_eq!(lex("1 +#2\n3"), [Number("1"), Char('+'), Number("3")]);
    }

    #[test]
    fn scan_delimiters() {
        assert_eq!(lex("(),;"), [LParen, RParen, Comma, Semicolon]);
    }

    #[test]
    fn scan_the_built_in_operators() {
        assert_eq!(lex("= + - * < >"), [
            Char('='),
            Char('+'),
            Char('-'),
            Char('*'),
            Char('<'),
            Char('>'),
        ]);
    }

    #[test]
    fn operators_are_always_single_characters() {
        // There is no `==`, `!=` or `<=`: those are two operators in a row,
        // which a program can define the meaning of.
        assert_eq!(lex("=="), [Char('='), Char('=')]);
        assert_eq!(lex("!="), [Char('!'), Char('=')]);
        assert_eq!(lex("<="), [Char('<'), Char('=')]);
        assert_eq!(lex("!!x"), [Char('!'), Char('!'), Ident("x")]);
        assert_eq!(lex("a&&b"), [Ident("a"), Char('&'), Char('&'), Ident("b")]);
    }

    #[test]
    fn every_ascii_punctuation_character_is_a_char_token_except_the_structural_ones() {
        for ch in (0_u8..128).map(char::from) {
            let text = ch.to_string();
            let lexed = lex(&text);
            match ch {
                '(' => assert_eq!(lexed, [LParen]),
                ')' => assert_eq!(lexed, [RParen]),
                ',' => assert_eq!(lexed, [Comma]),
                ';' => assert_eq!(lexed, [Semicolon]),
                '.' => assert_eq!(lexed, [Illegal('.')]),
                '#' | ' ' | '\t' | '\n' | '\r' | '\x0C' | '\x0B' => assert_eq!(lexed, []),
                _ if ch.is_ascii_punctuation() => assert_eq!(lexed, [Char(ch)], "{ch:?}"),
                _ if ch.is_ascii_alphabetic() => assert_eq!(lexed, [Ident(&text)]),
                _ if ch.is_ascii_digit() => assert_eq!(lexed, [Number(&text)]),
                _ => assert_eq!(lexed, [Illegal(ch)], "{ch:?}"),
            }
        }
    }

    #[test]
    fn scan_keywords() {
        let input = "def extern if then else for in binary unary var";
        assert_eq!(lex(input), [Def, Extern, If, Then, Else, For, In, Binary, Unary, Var]);
    }

    #[test]
    fn every_keyword_round_trips_through_its_lexeme() {
        for keyword in [Def, Extern, If, Then, Else, For, In, Binary, Unary, Var] {
            let spelling = keyword.lexeme().expect("keywords have a spelling");
            assert_eq!(lookup_ident(spelling), keyword);
            assert_eq!(lex(spelling), [keyword]);
        }
    }

    #[test]
    fn true_and_false_are_ordinary_identifiers() {
        assert_eq!(lex("true false"), [Ident("true"), Ident("false")]);
    }

    #[test]
    fn keywords_are_recognised_and_longer_words_are_not() {
        let list = [
            Def,
            Ident("define"),
            Ident("def1"),
            Extern,
            Ident("external"),
            If,
            Ident("iff"),
            In,
            Ident("input"),
            For,
            Ident("fork"),
            Then,
            Ident("thenx"),
            Else,
            Ident("elsewhere"),
            Binary,
            Ident("binary2"),
            Unary,
            Ident("unaryx"),
            Var,
            Ident("variable"),
        ];
        let input = "def define def1 extern external if iff in input for fork then thenx else \
                     elsewhere binary binary2 unary unaryx var variable";
        assert_eq!(lex(input), list);
    }

    #[test]
    fn keywords_are_case_sensitive() {
        assert_eq!(lex("Def DEF eLsE Var"), [
            Ident("Def"),
            Ident("DEF"),
            Ident("eLsE"),
            Ident("Var")
        ]);
    }

    #[test]
    fn operator_characters_end_a_keyword_or_identifier() {
        assert_eq!(lex("binary|"), [Binary, Char('|')]);
        assert_eq!(lex("unary-(v)"), [Unary, Char('-'), LParen, Ident("v"), RParen]);
        assert_eq!(lex("unary!"), [Unary, Char('!')]);
        assert_eq!(lex("x=y"), [Ident("x"), Char('='), Ident("y")]);
    }

    #[test]
    fn identifiers_are_letters_then_letters_or_digits() {
        let list = [Ident("add2"), Ident("x1"), Number("2"), Ident("x")];
        assert_eq!(lex("add2 x1 2x"), list);
    }

    #[test]
    fn underscore_is_an_operator_character_not_an_identifier_character() {
        assert_eq!(lex("a_b"), [Ident("a"), Char('_'), Ident("b")]);
        assert_eq!(lex("_x"), [Char('_'), Ident("x")]);
        assert_eq!(lex("__anon_expr"), [
            Char('_'),
            Char('_'),
            Ident("anon"),
            Char('_'),
            Ident("expr"),
        ]);
    }

    #[test]
    fn scan_numbers() {
        let tests = [
            ("0", "0"),
            ("42", "42"),
            ("1.0", "1.0"),
            ("3.14159", "3.14159"),
            (".5", ".5"),
            ("1.", "1."),
            ("007", "007"),
        ];
        for (input, want) in tests {
            let mut lexer = Lexer::new(input);
            assert_eq!(lexer.gettok(), Number(want), "input: {input}");
            assert_eq!(lexer.gettok(), Eof, "input: {input}");
        }
    }

    #[test]
    fn a_number_has_at_most_one_decimal_point() {
        assert_eq!(lex("1.2.3"), [Number("1.2"), Number(".3")]);
        assert_eq!(lex("1..2"), [Number("1."), Number(".2")]);
    }

    #[test]
    fn a_lone_dot_is_illegal() {
        assert_eq!(lex("."), [Illegal('.')]);
        assert_eq!(lex(". 5"), [Illegal('.'), Number("5")]);
        assert_eq!(lex("x.y"), [Ident("x"), Illegal('.'), Ident("y")]);
    }

    #[test]
    fn a_number_stops_at_the_first_non_digit() {
        assert_eq!(lex("1+2"), [Number("1"), Char('+'), Number("2")]);
        assert_eq!(lex("1.5.x"), [Number("1.5"), Illegal('.'), Ident("x")]);
        assert_eq!(lex("2x"), [Number("2"), Ident("x")]);
    }

    #[test]
    fn minus_is_always_its_own_token() {
        assert_eq!(lex("-1"), [Char('-'), Number("1")]);
        assert_eq!(lex("1-1"), [Number("1"), Char('-'), Number("1")]);
    }

    #[test]
    fn non_ascii_input_is_illegal_one_character_at_a_time() {
        assert_eq!(lex("π é"), [Illegal('π'), Illegal('é')]);
        assert_eq!(lex("xπ"), [Ident("x"), Illegal('π')]);
    }

    #[test]
    fn control_characters_are_illegal() {
        assert_eq!(lex("\x01"), [Illegal('\u{1}')]);
        assert_eq!(lex("a\x7Fb"), [Ident("a"), Illegal('\u{7f}'), Ident("b")]);
    }

    #[test]
    fn quotes_and_brackets_are_just_operator_characters() {
        assert_eq!(lex("\" [ ] { } : \\ ' `"), [
            Char('"'),
            Char('['),
            Char(']'),
            Char('{'),
            Char('}'),
            Char(':'),
            Char('\\'),
            Char('\''),
            Char('`'),
        ]);
    }

    #[test]
    fn lexer_is_an_iterator_that_stops_at_eof() {
        let tokens: Vec<_> = Lexer::new("1 + 2").collect();
        assert_eq!(tokens, [Number("1"), Char('+'), Number("2")]);

        let mut lexer = Lexer::new("1");
        assert_eq!(lexer.next(), Some(Number("1")));
        assert_eq!(lexer.next(), None);
        assert_eq!(lexer.next(), None, "FusedIterator keeps returning None");
    }

    #[test]
    fn scan_a_function_definition() {
        let input = "def fib(x)\n  if x < 3 then\n    1\n  else\n    fib(x-1)+fib(x-2)\n";
        #[rustfmt::skip]
        let expected = [
            Def, Ident("fib"), LParen, Ident("x"), RParen,
            If, Ident("x"), Char('<'), Number("3"), Then,
            Number("1"),
            Else,
            Ident("fib"), LParen, Ident("x"), Char('-'), Number("1"), RParen, Char('+'),
            Ident("fib"), LParen, Ident("x"), Char('-'), Number("2"), RParen,
        ];
        assert_eq!(lex(input), expected);
    }

    #[test]
    fn scan_extern_and_for_loop() {
        let input = "extern putchard(char);\ndef printstar(n)\n  for i = 1, i < n, 1.0 in\n    \
                     putchard(42);  # ascii 42 = '*'\n";
        #[rustfmt::skip]
        let expected = [
            Extern, Ident("putchard"), LParen, Ident("char"), RParen, Semicolon,
            Def, Ident("printstar"), LParen, Ident("n"), RParen,
            For, Ident("i"), Char('='), Number("1"), Comma, Ident("i"), Char('<'), Ident("n"),
            Comma, Number("1.0"), In,
            Ident("putchard"), LParen, Number("42"), RParen, Semicolon,
        ];
        assert_eq!(lex(input), expected);
    }

    #[test]
    fn scan_operator_definitions() {
        #[rustfmt::skip]
        let expected = [
            Def, Binary, Char('|'), Number("5"), LParen, Ident("LHS"), Ident("RHS"), RParen,
            Def, Unary, Char('!'), LParen, Ident("v"), RParen,
            Def, Binary, Char('='), Number("9"), LParen, Ident("a"), Ident("b"), RParen,
        ];
        assert_eq!(lex("def binary| 5 (LHS RHS) def unary!(v) def binary = 9 (a b)"), expected);
    }

    #[test]
    fn scan_a_var_expression() {
        #[rustfmt::skip]
        let expected = [
            Var, Ident("a"), Char('='), Number("1"), Comma, Ident("b"), In,
            Ident("a"), Char(':'), Ident("b"),
        ];
        assert_eq!(lex("var a = 1, b in a : b"), expected);
    }

    #[test]
    fn scan_with_every_kind_of_whitespace() {
        assert_eq!(lex("a\tb\nc\r\nd\x0Ce\x0Bf g"), [
            Ident("a"),
            Ident("b"),
            Ident("c"),
            Ident("d"),
            Ident("e"),
            Ident("f"),
            Ident("g"),
        ]);
    }
}
