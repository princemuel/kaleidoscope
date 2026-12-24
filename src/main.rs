use std::io;
use std::io::Write as _;

use klang::ast::ANON_EXPR;
use klang::lexer::Lexer;
use klang::parser::{BinopPrecedence, Parser};

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let mut stderr = io::stderr();
    let mut precendences = BinopPrecedence::default();
    let mut line = String::new();

    loop {
        write!(stderr, "ready> ")?;

        line.clear();

        match stdin.read_line(&mut line) {
            Ok(0) => {
                // EOF (Ctrl-D / Ctrl-Z)
                writeln!(stderr)?;
                break;
            }
            Ok(_) => {}
            // A stray non-UTF-8 byte shouldn't end the session.
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                writeln!(stderr, "Error: {err}")?;
                continue;
            }
            Err(err) => return Err(err),
        }

        let mut parser = Parser::with_precedences(Lexer::new(&line), precendences);

        while let Some(result) = parser.next_item() {
            match result {
                Ok(func) => {
                    if func.body.is_none() {
                        writeln!(stderr, "Parsed an extern")?;
                    } else if func.proto.name == ANON_EXPR {
                        writeln!(stderr, "Parsed a top-level expr")?;
                    } else {
                        writeln!(stderr, "Parsed a function definition.")?;
                    }
                }
                Err(err) => {
                    writeln!(stderr, "Error: {err}")?;
                }
            }
        }

        precendences = parser.into_precedences();
    }

    Ok(())
}
