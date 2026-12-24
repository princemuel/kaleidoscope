use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    /// A character that can start no token: non-ASCII, an ASCII control
    /// character, or a `.` that isn't part of a number.
    Illegal(char),
    Eof,

    // commands
    Def,
    Extern,

    // primary
    Ident(&'a str),
    Number(&'a str),

    // control
    If,
    Then,
    Else,
    For,
    In,

    // Structural delimiters: these are never operators.
    Comma,
    Semicolon,
    LParen,
    RParen,

    /// Any other ASCII punctuation character.
    Char(char),

    // operators
    Binary,
    Unary,

    // var definition
    Var,
}

impl Token<'_> {
    /// The fixed spelling of delimiters and keywords.
    #[must_use]
    #[rustfmt::skip]
    pub(crate) const fn lexeme(&self) -> Option<&'static str> {
        Some(match self {
            Self::Comma => ",", Self::Semicolon => ";", Self::LParen => "(", Self::RParen => ")",
            Self::Def => "def", Self::Extern => "extern",
            Self::If => "if", Self::Then => "then", Self::Else => "else",
            Self::For => "for", Self::In => "in",
            Self::Binary => "binary", Self::Unary => "unary", Self::Var => "var",
            Self::Illegal(_) | Self::Eof | Self::Ident(_) | Self::Number(_) | Self::Char(_) => return None,
        })
    }
}

impl fmt::Display for Token<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Illegal(ch) => write!(f, "ILLEGAL({ch})"),
            Self::Eof => f.write_str("EOF"),
            Self::Ident(s) | Self::Number(s) => f.write_str(s),
            Self::Char(ch) => write!(f, "{ch}"),
            _ => f.write_str(self.lexeme().unwrap_or_default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString as _;

    use super::*;
    #[test]
    fn delimiters_and_keywords_display_as_their_spelling() {
        #[rustfmt::skip]
        let tests = [
            (Token::Comma, ","), (Token::Semicolon, ";"), (Token::LParen, "("), (Token::RParen, ")"),
            (Token::Def, "def"), (Token::Extern, "extern"), (Token::If, "if"),
            (Token::Then, "then"), (Token::Else, "else"), (Token::For, "for"), (Token::In, "in"),
            (Token::Binary, "binary"), (Token::Unary, "unary"), (Token::Var, "var"),
        ];
        for (token, spelling) in tests {
            assert_eq!(token.lexeme(), Some(spelling));
            assert_eq!(token.to_string(), spelling);
        }
    }

    #[test]
    fn tokens_that_carry_text_have_no_fixed_lexeme() {
        for token in [
            Token::Illegal('?'),
            Token::Eof,
            Token::Ident("x"),
            Token::Number("1.5"),
            Token::Char('+'),
        ] {
            assert_eq!(token.lexeme(), None, "{token:?}");
        }
    }

    #[test]
    fn display_of_tokens_that_carry_text() {
        assert_eq!(Token::Ident("foo").to_string(), "foo");
        assert_eq!(Token::Number("1.5").to_string(), "1.5");
        assert_eq!(Token::Char('+').to_string(), "+");
        assert_eq!(Token::Char('=').to_string(), "=");
        assert_eq!(Token::Illegal('$').to_string(), "ILLEGAL($)");
        assert_eq!(Token::Eof.to_string(), "EOF");
    }
}
