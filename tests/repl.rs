use std::io::Write as _;
use std::process::{Command, Stdio};

#[test]
fn reports_each_kind_of_item() {
    let input = "\
def foo(x y) x+foo(y, 4.0);
def foo(x y) x+y y;
def foo(x y) x+y );
extern sin(a);
";

    let expected = "\
ready> Parsed a function definition.
ready> Parsed a function definition.
Parsed a top-level expr
ready> Parsed a function definition.
Error: unknown token when expecting an expression
ready> Parsed an extern
ready> \n";

    let mut child = Command::new(env!("CARGO_BIN_EXE_klang"))
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .take() // dropped after writing, which sends EOF
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();

    let output = child.wait_with_output().unwrap();

    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
}
