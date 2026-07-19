//! Error types.
//!
//! `CodegenError` and `ParseError` are plain leaf error enums: they carry
//! structured data so callers (and tests, via `assert_matches!`) can match
//! on specific variants. They implement `std::error::Error` by hand instead
//! of via `thiserror`, since that derive was the only thing pulling that
//! crate in and hand-writing `Display` for a dozen variants is a few lines.
//!
//! `Error` is the whole-application error type used by `main`. Rather than
//! a bespoke enum, it's a type alias for `anyhow::Error`: `main` doesn't
//! need to match on variants, it just needs to propagate `?` from I/O,
//! codegen, and our LLVM wrapper, and print a message on the way out.
//! `anyhow::Error` can wrap any `std::error::Error`, so `CodegenError` and
//! `ParseError` convert into it for free via `?`.

use core::fmt;

/// The whole-application error type. See module docs.
pub type Error = anyhow::Error;

#[derive(Debug)]
pub enum CodegenError {
    UnknownVariable(String),
    UnknownFunction(String),
    InvalidBinaryOp(char),
    ArgCountMismatch { expected: usize, got: usize },
    FunctionRedefinition(String),
    VerificationFailed(String),
    /// An error surfaced by our LLVM wrapper (`crate::llvm`) — e.g. a
    /// failure to create a target machine, or an LLVM-side error string
    /// returned from the C API.
    Llvm(String),
}

impl fmt::Display for CodegenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownVariable(name) => write!(f, "unknown variable: '{name}'"),
            Self::UnknownFunction(name) => write!(f, "unknown function referenced: '{name}'"),
            Self::InvalidBinaryOp(op) => write!(f, "invalid binary operator: '{op}'"),
            Self::ArgCountMismatch { expected, got } => {
                write!(f, "argument count mismatch: expected {expected}, got {got}")
            }
            Self::FunctionRedefinition(name) => write!(f, "function '{name}' cannot be redefined"),
            Self::VerificationFailed(name) => write!(f, "function verification failed: '{name}'"),
            Self::Llvm(msg) => write!(f, "{msg}"),
        }
    }
}

impl core::error::Error for CodegenError {}

impl From<crate::llvm::LlvmError> for CodegenError {
    fn from(err: crate::llvm::LlvmError) -> Self { Self::Llvm(err.to_string()) }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    UnexpectedEof,
    ExpectedNumber(String),
    ExpectedIdent(String),
    ExpectedLParen(String),
    ExpectedRParen(String),
    ExpectedCommaOrRParen(String),
    ExpectedOperator(String),
    ExpectedPrototypeName(String),
    ExpectedExpr(String),
    InvalidOperator(String),
    InvalidPrecedence(f64),
    TrailingTokens(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of input"),
            Self::ExpectedNumber(t) => write!(f, "expected number literal, got '{t}'"),
            Self::ExpectedIdent(t) => write!(f, "expected identifier, got '{t}'"),
            Self::ExpectedLParen(t) => write!(f, "expected '(' got '{t}'"),
            Self::ExpectedRParen(t) => write!(f, "expected ')' got '{t}'"),
            Self::ExpectedCommaOrRParen(t) => {
                write!(f, "expected ',' or ')' in argument list, got '{t}'")
            }
            Self::ExpectedOperator(t) => {
                write!(f, "expected operator in custom operator declaration, got '{t}'")
            }
            Self::ExpectedPrototypeName(t) => {
                write!(f, "expected function name in prototype, got '{t}'")
            }
            Self::ExpectedExpr(t) => write!(f, "unknown token {t} when expecting an expression"),
            Self::InvalidOperator(t) => write!(f, "invalid binary operator: '{t}'"),
            Self::InvalidPrecedence(p) => write!(f, "invalid operator precedence: {p}"),
            Self::TrailingTokens(t) => {
                write!(f, "unexpected tokens after parsed expression, starting at '{t}'")
            }
        }
    }
}

impl core::error::Error for ParseError {}
