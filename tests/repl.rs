use std::io::Write as _;
use std::process::{Command, Stdio};

/// Feed `input` to `klang` and return everything it wrote to stderr.
fn run(input: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_klang"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start klang");

    child
        .stdin
        .take() // dropped after writing, which sends EOF
        .expect("stdin was piped")
        .write_all(input.as_bytes())
        .expect("failed to write input");

    let output = child.wait_with_output().expect("failed to wait for klang");
    let stderr = String::from_utf8(output.stderr).expect("stderr was not UTF-8");

    assert!(output.status.success(), "klang failed:\n{stderr}");
    assert!(output.stdout.is_empty(), "unexpected output on stdout");
    stderr
}

/// One whole session, compared byte for byte.
#[test]
fn it_prints_ir_for_each_item_and_dumps_the_module() {
    let input = "\
4+5;
def foo(a b) a*a + 2*a*b + b*b;
def bar(a) foo(a, 4.0) + bar(31337);
extern cos(x);
cos(1.234);
";

    // Raw strings keep the IR's indentation, which a `\` continuation strips.
    let expected = concat!(
        r#"ready> Read top-level expression:
define double @__anon_expr() {
entry:
  ret double 9.000000e+00
}

ready> Read function definition:
define double @foo(double %a, double %b) {
entry:
  %multmp = fmul double %a, %a
  %multmp1 = fmul double 2.000000e+00, %a
  %multmp2 = fmul double %multmp1, %b
  %addtmp = fadd double %multmp, %multmp2
  %multmp3 = fmul double %b, %b
  %addtmp4 = fadd double %addtmp, %multmp3
  ret double %addtmp4
}

ready> Read function definition:
define double @bar(double %a) {
entry:
  %calltmp = call double @foo(double %a, double 4.000000e+00)
  %calltmp1 = call double @bar(double 3.133700e+04)
  %addtmp = fadd double %calltmp, %calltmp1
  ret double %addtmp
}

ready> Read extern:
declare double @cos(double)

ready> Read top-level expression:
define double @__anon_expr() {
entry:
  %calltmp = call double @cos(double 1.234000e+00)
  ret double %calltmp
}

"#,
        "ready> \n", // the prompt that receives EOF
        r#"; ModuleID = 'klang'
source_filename = "klang"

define double @foo(double %a, double %b) {
entry:
  %multmp = fmul double %a, %a
  %multmp1 = fmul double 2.000000e+00, %a
  %multmp2 = fmul double %multmp1, %b
  %addtmp = fadd double %multmp, %multmp2
  %multmp3 = fmul double %b, %b
  %addtmp4 = fadd double %addtmp, %multmp3
  ret double %addtmp4
}

define double @bar(double %a) {
entry:
  %calltmp = call double @foo(double %a, double 4.000000e+00)
  %calltmp1 = call double @bar(double 3.133700e+04)
  %addtmp = fadd double %calltmp, %calltmp1
  ret double %addtmp
}

declare double @cos(double)
"#,
    );

    assert_eq!(run(input), expected);
}

/// Each mistake is reported and the session carries on.
#[test]
fn it_reports_errors_and_recovers() {
    let stderr = run("\
def foo(x y) x+foo(y, 4.0);
def foo(x y) x+y y;
def foo(x y) x+y );
extern sin(a);
");

    let reports: Vec<&str> = stderr
        .lines()
        .take_while(|line| !line.contains("ModuleID"))
        .filter(|line| line.contains("Read ") || line.contains("Error: "))
        .map(|line| line.trim_start_matches("ready> "))
        .collect();

    assert_eq!(reports, [
        "Read function definition:",
        "Error: function `foo` cannot be redefined",
        "Error: unknown variable name `y`",
        "Error: function `foo` cannot be redefined",
        "Error: unknown token when expecting an expression",
        "Read extern:",
    ]);
}

#[test]
fn a_failed_definition_can_be_retried() {
    let stderr = run("def f(x) nope;\ndef f(x) x;\n");

    assert!(stderr.contains("unknown variable name `nope`"), "{stderr}");
    assert!(stderr.contains("Read function definition:\ndefine double @f("), "{stderr}");
}

#[test]
fn an_item_can_span_lines() {
    let stderr = run("def f(x)\n  x + 1;\n");

    assert!(stderr.starts_with("ready> ...    Read function definition:"), "{stderr}");
}
