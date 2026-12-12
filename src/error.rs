use core::error::Error as StdError;
use core::fmt;

use crate::token::Token;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError<'a> {
    UnexpectedToken {
        expected: Expected,
        actual: Token<'a>,
    },
    UnexpectedEof {
        expected: Expected,
    },
    /// A number literal that doesn't fit in an `f64` (it would round to
    /// infinity).
    InvalidNumber(&'a str),
    /// A `def binary` precedence outside `1..=100`.
    InvalidPrecedence(&'a str),
    /// `def unary` takes exactly one parameter and `def binary` exactly two.
    WrongOperandCount {
        expected: usize,
        actual: usize,
    },
    NestingTooDeep,
}

impl ParseError<'_> {
    /// Could more input turn this error into a successful parse? Used by the
    /// REPL to decide between "show the error" and "keep reading lines".
    #[must_use]
    pub const fn is_incomplete(&self) -> bool { matches!(self, Self::UnexpectedEof { .. }) }
}
impl fmt::Display for ParseError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedToken { expected, actual } => {
                write!(f, "expected {expected}, got {actual}")
            }
            Self::UnexpectedEof { expected } => {
                write!(f, "expected {expected}, got end of file")
            }
            Self::InvalidNumber(raw) => write!(f, "number literal out of range: {raw}"),
            Self::InvalidPrecedence(raw) => {
                write!(f, "invalid precedence {raw}: must be 1..100")
            }
            Self::WrongOperandCount { expected, actual } => {
                write!(
                    f,
                    "invalid number of operands for operator: expected {expected}, got {actual}"
                )
            }
            Self::NestingTooDeep => {
                f.write_str("expression too deeply nested (or too many chained operators)")
            }
        }
    }
}
impl StdError for ParseError<'_> {}

/// What the parser wanted at the point it failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expected {
    /// A fixed token, by its spelling.
    Token(&'static str),
    /// A specific [`Token::Char`], e.g. the `=` in `for i = 1, ...`.
    Char(char),
    /// A comma, or this closing delimiter.
    CommaOr(&'static str),
    Identifier,
    Expression,
    /// The character being defined by `def unary` / `def binary`.
    Operator,
}

impl Expected {
    pub(crate) fn of(token: &Token<'_>) -> Self {
        match token {
            Token::Char(ch) => Self::Char(*ch),
            token => Self::Token(token.lexeme().unwrap_or("?")),
        }
    }
}

impl fmt::Display for Expected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Token(lexeme) => write!(f, "'{lexeme}'"),
            Self::Char(ch) => write!(f, "'{ch}'"),
            Self::CommaOr(lexeme) => write!(f, "',' or '{lexeme}'"),
            Self::Identifier => f.write_str("identifier"),
            Self::Expression => f.write_str("expr"),
            Self::Operator => f.write_str("operator"),
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString as _;

    use super::*;

    #[test]
    fn expected_display() {
        assert_eq!(Expected::Token(")").to_string(), "')'");
        assert_eq!(Expected::Char('=').to_string(), "'='");
        assert_eq!(Expected::CommaOr(")").to_string(), "',' or ')'");
        assert_eq!(Expected::Identifier.to_string(), "identifier");
        assert_eq!(Expected::Expression.to_string(), "expr");
        assert_eq!(Expected::Operator.to_string(), "operator");
    }

    #[test]
    fn expected_of_uses_the_tokens_spelling() {
        assert_eq!(Expected::of(&Token::Then), Expected::Token("then"));
        assert_eq!(Expected::of(&Token::LParen), Expected::Token("("));
        assert_eq!(Expected::of(&Token::Char('=')), Expected::Char('='));
        assert_eq!(Expected::of(&Token::Ident("x")), Expected::Token("?"));
    }

    #[test]
    fn parse_error_display() {
        let tests = [
            (
                ParseError::UnexpectedToken {
                    expected: Expected::Token("("),
                    actual: Token::Number("1"),
                },
                "expected '(', got 1",
            ),
            (
                ParseError::UnexpectedEof { expected: Expected::Expression },
                "expected expr, got end of file",
            ),
            (ParseError::InvalidNumber("1e999"), "number literal out of range: 1e999"),
            (ParseError::InvalidPrecedence("101"), "invalid precedence 101: must be 1..100"),
            (
                ParseError::WrongOperandCount { expected: 2, actual: 1 },
                "invalid number of operands for operator: expected 2, got 1",
            ),
            (
                ParseError::NestingTooDeep,
                "expression too deeply nested (or too many chained operators)",
            ),
        ];
        for (error, want) in tests {
            assert_eq!(error.to_string(), want);
        }
    }

    #[test]
    fn only_running_out_of_input_is_incomplete() {
        let eof = ParseError::UnexpectedEof { expected: Expected::Identifier };
        let bad =
            ParseError::UnexpectedToken { expected: Expected::Expression, actual: Token::Comma };

        assert!(eof.is_incomplete());
        assert!(!bad.is_incomplete());
        assert!(!ParseError::InvalidNumber("9").is_incomplete());
        assert!(!ParseError::InvalidPrecedence("0").is_incomplete());
        assert!(!ParseError::WrongOperandCount { expected: 1, actual: 0 }.is_incomplete());
        assert!(!ParseError::NestingTooDeep.is_incomplete());
    }
}
