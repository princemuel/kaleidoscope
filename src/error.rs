use core::fmt;

use crate::ast::{MAX_PRECEDENCE, MIN_PRECEDENCE};
use crate::token::Token;

/// A syntax error matching the LLVM Kaleidoscope tutorial's diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError<'a> {
    UnexpectedToken {
        expected: Expected,
        actual:   Token<'a>,
    },
    UnexpectedEof {
        expected: Expected,
    },
    /// A number literal that overflows `f64` to infinity.
    InvalidNumber(&'a str),
    /// A `def binary` precedence outside `1..=100`.
    InvalidPrecedence,
    /// `def unary` requires 1 parameter; `def binary` requires 2.
    WrongOperandCount,
    /// Guard against stack overflow on deeply nested input.
    NestingTooDeep,
}

impl ParseError<'_> {
    /// Whether additional input could complete the construct (used by the REPL
    /// to decide between printing an error and reading another line).
    #[must_use]
    pub const fn is_incomplete(&self) -> bool { matches!(self, Self::UnexpectedEof { .. }) }
}

impl fmt::Display for ParseError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedToken { expected, .. } | Self::UnexpectedEof { expected } => {
                fmt::Display::fmt(expected, f)
            }
            Self::InvalidNumber(raw) => write!(f, "number literal out of range: {raw}"),
            Self::InvalidPrecedence => {
                write!(f, "Invalid precedence: must be {MIN_PRECEDENCE}..{MAX_PRECEDENCE}")
            }
            Self::WrongOperandCount => f.write_str("Invalid number of operands for operator"),
            Self::NestingTooDeep => {
                f.write_str("expression too deeply nested (or too many chained operators)")
            }
        }
    }
}

impl core::error::Error for ParseError<'_> {}

/// What is expected when parsing fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expected {
    /// Primary expression (`ParsePrimary`).
    Expression,
    /// `)` closing a parenthesized expression (`ParseParenExpr`).
    RParen,
    /// `)` or `,` in a call argument list (`ParseIdentifierExpr`).
    CallArgSeparatorOrRParen,
    /// Function name, `unary`, or `binary` in a prototype (`ParsePrototype`).
    FunctionName,
    /// `(` opening a prototype parameter list (`ParsePrototype`).
    PrototypeLParen,
    /// `)` closing a prototype parameter list (`ParsePrototype`).
    PrototypeRParen,
    /// Operator character after `unary` (`ParsePrototype`).
    UnaryOperator,
    /// Operator character after `binary` (`ParsePrototype`).
    BinaryOperator,
    /// `then` keyword in an `if` expression (`ParseIfExpr`).
    Then,
    /// `else` keyword in an `if` expression (`ParseIfExpr`).
    Else,
    /// Loop variable identifier after `for` (`ParseForExpr`).
    ForIdentifier,
    /// `=` after loop variable in `for` (`ParseForExpr`).
    ForEquals,
    /// `,` after start expression in `for` (`ParseForExpr`).
    ForStartComma,
    /// `in` keyword in a `for` expression (`ParseForExpr`).
    ForIn,
    /// First variable identifier after `var` (`ParseVarExpr`).
    VarIdentifier,
    /// Variable identifier after `,` in `var` (`ParseVarExpr`).
    VarIdentifierList,
    /// `in` keyword in a `var` expression (`ParseVarExpr`).
    VarIn,
}

impl fmt::Display for Expected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Expression => "unknown token when expecting an expression",
            Self::RParen => "expected ')'",
            Self::CallArgSeparatorOrRParen => "Expected ')' or ',' in argument list",
            Self::FunctionName => "Expected function name in prototype",
            Self::PrototypeLParen => "Expected '(' in prototype",
            Self::PrototypeRParen => "Expected ')' in prototype",
            Self::UnaryOperator => "Expected unary operator",
            Self::BinaryOperator => "Expected binary operator",
            Self::Then => "expected then",
            Self::Else => "expected else",
            Self::ForIdentifier => "expected identifier after for",
            Self::ForEquals => "expected '=' after for",
            Self::ForStartComma => "expected ',' after for start value",
            Self::ForIn => "expected 'in' after for",
            Self::VarIdentifier => "expected identifier after var",
            Self::VarIdentifierList => "expected identifier list after var",
            Self::VarIn => "expected 'in' keyword after 'var'",
        })
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString as _;

    use super::*;

    #[test]
    fn every_message_matches_the_tutorial() {
        let tests = [
            (Expected::Expression, "unknown token when expecting an expression"),
            (Expected::RParen, "expected ')'"),
            (Expected::CallArgSeparatorOrRParen, "Expected ')' or ',' in argument list"),
            (Expected::FunctionName, "Expected function name in prototype"),
            (Expected::PrototypeLParen, "Expected '(' in prototype"),
            (Expected::PrototypeRParen, "Expected ')' in prototype"),
            (Expected::UnaryOperator, "Expected unary operator"),
            (Expected::BinaryOperator, "Expected binary operator"),
            (Expected::Then, "expected then"),
            (Expected::Else, "expected else"),
            (Expected::ForIdentifier, "expected identifier after for"),
            (Expected::ForEquals, "expected '=' after for"),
            (Expected::ForStartComma, "expected ',' after for start value"),
            (Expected::ForIn, "expected 'in' after for"),
            (Expected::VarIdentifier, "expected identifier after var"),
            (Expected::VarIdentifierList, "expected identifier list after var"),
            (Expected::VarIn, "expected 'in' keyword after 'var'"),
        ];
        for (expected, want) in tests {
            assert_eq!(expected.to_string(), want);
        }
    }

    #[test]
    fn a_missing_token_and_end_of_input_read_the_same() {
        let token =
            ParseError::UnexpectedToken { expected: Expected::Then, actual: Token::Number("1") };
        let eof = ParseError::UnexpectedEof { expected: Expected::Then };
        assert_eq!(token.to_string(), "expected then");
        assert_eq!(eof.to_string(), "expected then");
    }

    #[test]
    fn the_found_token_is_not_part_of_the_message() {
        let error =
            ParseError::UnexpectedToken { expected: Expected::RParen, actual: Token::Comma };
        assert_eq!(error.to_string(), "expected ')'");
    }

    #[test]
    fn other_errors_display() {
        let tests = [
            (ParseError::InvalidNumber("1e999"), "number literal out of range: 1e999"),
            (ParseError::InvalidPrecedence, "Invalid precedence: must be 1..100"),
            (ParseError::WrongOperandCount, "Invalid number of operands for operator"),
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
        let eof = ParseError::UnexpectedEof { expected: Expected::FunctionName };
        let bad =
            ParseError::UnexpectedToken { expected: Expected::Expression, actual: Token::Comma };

        assert!(eof.is_incomplete());
        assert!(!bad.is_incomplete());
        assert!(!ParseError::InvalidNumber("9").is_incomplete());
        assert!(!ParseError::InvalidPrecedence.is_incomplete());
        assert!(!ParseError::WrongOperandCount.is_incomplete());
        assert!(!ParseError::NestingTooDeep.is_incomplete());
    }
}
