use std::io::{self, BufRead as _, Write as _};

use inkwell::context::Context;
use klang::ast::ANON_EXPR;
use klang::codegen::Codegen;
use klang::lexer::Lexer;
use klang::parser::{BinopPrecedence, Parser, is_incomplete};

fn main() -> io::Result<()> {
    let mut stdin = io::stdin().lock();
    let mut stderr = io::stderr().lock();
    // Holds lines until they form complete items.
    let mut source = String::new();

    let ctx = Context::create();
    let mut codegen = Codegen::new(&ctx);
    let mut precedences = BinopPrecedence::default();

    loop {
        let prompt = if source.is_empty() { "ready> " } else { "...    " };
        write!(stderr, "{prompt}")?;
        stderr.flush()?;

        let is_eof = match stdin.read_line(&mut source) {
            Ok(0) => {
                // EOF (Ctrl-D / Ctrl-Z)
                writeln!(stderr)?;
                true
            }
            Ok(_) => false,
            // A stray non-UTF-8 byte shouldn't end the session.
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                writeln!(stderr, "Error: {err}")?;
                continue;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };

        if !is_eof && is_incomplete(&source) {
            continue;
        }

        let mut parser = Parser::with_precedences(Lexer::new(&source), precedences);

        while let Some(result) = parser.next_item() {
            match result {
                Ok(func) => {
                    let kind = if func.body.is_none() {
                        "extern"
                    } else if func.proto.name == ANON_EXPR {
                        "top-level expression"
                    } else {
                        "function definition"
                    };
                    match codegen.codegen_function(&func) {
                        Ok(ir) => writeln!(stderr, "Read {kind}:\n{ir}")?,
                        Err(err) => writeln!(stderr, "Error: {err}")?,
                    }
                }
                Err(err) => writeln!(stderr, "Error: {err}")?,
            }
        }

        precedences = parser.into_precedences();
        source.clear();

        if is_eof {
            break;
        }
    }

    write!(stderr, "{}", codegen.print_module())
}
