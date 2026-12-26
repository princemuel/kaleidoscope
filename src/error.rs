use alloc::boxed::Box;
use alloc::string::String;
use core::fmt;

use inkwell::builder::BuilderError;

use crate::ast::{MAX_PRECEDENCE, MIN_PRECEDENCE};
use crate::token::Token;

/// A syntax error.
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

/// Owns its strings, so it can outlive the source text.
#[derive(Debug)]
pub enum CodegenError {
    DuplicateParameter {
        function:  String,
        parameter: String,
    },
    SignatureMismatch(String),
    Redefinition(String),
    UnknownVariable(String),
    UnknownFunction(String),
    ArgumentCount {
        callee:   String,
        expected: usize,
        actual:   usize,
    },
    InvalidOperator(char),
    Unsupported(&'static str),
    Builder(BuilderError),
    /// A broken invariant in the compiler, not a mistake in the source.
    Internal(&'static str),
    /// Says which function the error happened in.
    InFunction {
        function: String,
        error:    Box<Self>,
    },
}

impl fmt::Display for CodegenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateParameter { function, parameter } => {
                write!(f, "duplicate parameter `{parameter}` in `{function}`")
            }
            Self::SignatureMismatch(name) => {
                write!(f, "`{name}` redeclared with a different number of parameters")
            }
            Self::Redefinition(name) => write!(f, "function `{name}` cannot be redefined"),
            Self::UnknownVariable(name) => write!(f, "unknown variable name `{name}`"),
            Self::UnknownFunction(name) => write!(f, "unknown function `{name}` referenced"),
            Self::ArgumentCount { callee, expected, actual } => {
                let plural = if *expected == 1 { "" } else { "s" };
                write!(f, "`{callee}` takes {expected} argument{plural}, got {actual}")
            }
            Self::InvalidOperator(op) => write!(f, "invalid binary operator `{op}`"),
            Self::Unsupported(what) => f.write_str(what),
            Self::Builder(error) => write!(f, "LLVM builder: {error}"),
            Self::Internal(what) => write!(f, "internal compiler error: {what}"),
            Self::InFunction { function, error } => write!(f, "in function `{function}`: {error}"),
        }
    }
}

impl core::error::Error for CodegenError {}

impl From<BuilderError> for CodegenError {
    fn from(error: BuilderError) -> Self { Self::Builder(error) }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString as _;

    use super::*;

    mod expected {
        use super::*;

        #[test]
        fn display_writes_the_diagnostic_for_each_variant() {
            let cases = [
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

            for (expected, message) in cases {
                assert_eq!(expected.to_string(), message, "{expected:?}");
            }
        }
    }

    mod parse_error {
        use super::*;

        #[test]
        fn display_unexpected_token_omits_the_token() {
            let error =
                ParseError::UnexpectedToken { expected: Expected::RParen, actual: Token::Comma };

            assert_eq!(error.to_string(), "expected ')'");
        }

        #[test]
        fn display_unexpected_eof_writes_what_was_expected() {
            let error = ParseError::UnexpectedEof { expected: Expected::Then };

            assert_eq!(error.to_string(), "expected then");
        }

        #[test]
        fn display_writes_the_message_for_other_variants() {
            let cases = [
                (ParseError::InvalidNumber("1e999"), "number literal out of range: 1e999"),
                (ParseError::InvalidPrecedence, "Invalid precedence: must be 1..100"),
                (ParseError::WrongOperandCount, "Invalid number of operands for operator"),
                (
                    ParseError::NestingTooDeep,
                    "expression too deeply nested (or too many chained operators)",
                ),
            ];

            for (error, message) in cases {
                assert_eq!(error.to_string(), message, "{error:?}");
            }
        }

        #[test]
        fn is_incomplete_returns_true_for_unexpected_eof() {
            let error = ParseError::UnexpectedEof { expected: Expected::FunctionName };

            assert!(error.is_incomplete());
        }

        #[test]
        fn is_incomplete_returns_false_for_other_variants() {
            let errors = [
                ParseError::UnexpectedToken {
                    expected: Expected::Expression,
                    actual:   Token::Comma,
                },
                ParseError::InvalidNumber("1e999"),
                ParseError::InvalidPrecedence,
                ParseError::WrongOperandCount,
                ParseError::NestingTooDeep,
            ];

            for error in errors {
                assert!(!error.is_incomplete(), "{error:?}");
            }
        }
    }

    mod codegen_error {
        use super::*;

        fn argument_count(expected: usize, actual: usize) -> CodegenError {
            CodegenError::ArgumentCount { callee: "f".into(), expected, actual }
        }

        #[test]
        fn display_writes_the_message_for_each_variant() {
            let cases = [
                (
                    CodegenError::DuplicateParameter {
                        function:  "f".into(),
                        parameter: "x".into(),
                    },
                    "duplicate parameter `x` in `f`",
                ),
                (
                    CodegenError::SignatureMismatch("f".into()),
                    "`f` redeclared with a different number of parameters",
                ),
                (CodegenError::Redefinition("f".into()), "function `f` cannot be redefined"),
                (CodegenError::UnknownVariable("x".into()), "unknown variable name `x`"),
                (CodegenError::UnknownFunction("g".into()), "unknown function `g` referenced"),
                (CodegenError::InvalidOperator('='), "invalid binary operator `=`"),
                (CodegenError::Unsupported("not supported yet"), "not supported yet"),
                (CodegenError::Internal("oops"), "internal compiler error: oops"),
            ];

            for (error, message) in cases {
                assert_eq!(error.to_string(), message, "{error:?}");
            }
        }

        #[test]
        fn display_argument_count_uses_singular_for_one() {
            assert_eq!(argument_count(1, 2).to_string(), "`f` takes 1 argument, got 2");
        }

        #[test]
        fn display_argument_count_uses_plural_for_zero_and_many() {
            assert_eq!(argument_count(0, 1).to_string(), "`f` takes 0 arguments, got 1");
            assert_eq!(argument_count(2, 1).to_string(), "`f` takes 2 arguments, got 1");
        }

        #[test]
        fn display_in_function_prefixes_the_inner_error() {
            let error = CodegenError::InFunction {
                function: "f".into(),
                error:    Box::new(CodegenError::UnknownVariable("x".into())),
            };

            assert_eq!(error.to_string(), "in function `f`: unknown variable name `x`");
        }

        #[test]
        fn display_builder_includes_the_inner_message() {
            let inner = BuilderError::UnsetPosition;
            let message = alloc::format!("LLVM builder: {inner}");

            assert_eq!(CodegenError::Builder(inner).to_string(), message);
        }

        #[test]
        fn from_builder_error_wraps_it_in_builder() {
            let error = CodegenError::from(BuilderError::UnsetPosition);

            assert!(matches!(error, CodegenError::Builder(BuilderError::UnsetPosition)));
        }
    }
}
