use std::io::Write;
use std::process::{Command, Stdio};

fn session(input: &str) -> (String, String) {
    session_with_args(input, &[])
}

fn session_with_args(input: &str, args: &[&str]) -> (String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_justscript"))
        .arg("repl")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    (String::from_utf8(output.stdout).unwrap(), stderr)
}

#[test]
fn state_survives_an_exception_and_a_parse_error() {
    let (out, err) = session("let n = 40\nn + 2\nthrow 1\nn + 3\nlet x = ;\nn + 4");
    assert_eq!(out, "undefined\n42\n43\n44\n");
    assert!(err.contains("Uncaught 1"), "{err}");
    assert!(err.contains("<repl:3>:1:1"), "{err}");
    assert!(
        err.contains("<repl:5>") && err.contains("JS-PARSE"),
        "{err}"
    );
}

#[test]
fn multiline_submissions_execute_once_in_the_same_realm() {
    let (out, err) = session(
        r#"let count = 0
function inc() {
    return ++count
}
let obj = {
    value: inc(),
    text: "}"
}
try {
    throw obj.value
}
catch (n) { n + 41 }
count
"#,
    );
    assert_eq!(err, "");
    assert_eq!(out, "undefined\nundefined\nundefined\n42\n1\n");
}

#[test]
fn multiline_literals_and_comments_respect_lexical_boundaries() {
    let (out, err) = session(
        r#"/* {
   } */ 40 +
  2
`hi ${1}
there`
/}/.test("}")
"hello\
 world"
"#,
    );
    assert_eq!(err, "");
    assert_eq!(out, "42\n\"hi 1\\nthere\"\ntrue\n\"hello world\"\n");
}

#[test]
fn eof_reports_one_pending_error_and_exits_without_prompts() {
    assert_eq!(session("\n \n"), (String::new(), String::new()));
    let (out, err) = session("function f() {\n");
    assert!(out.is_empty());
    assert_eq!(err.matches("JS-PARSE").count(), 1, "{err}");
}

#[test]
fn non_interactive_modes_are_rejected_before_reading_input() {
    for mode in ["aot", "jit"] {
        if mode == "jit" && cfg!(feature = "jit") {
            continue;
        }
        let output = Command::new(env!("CARGO_BIN_EXE_justscript"))
            .args(["repl", "--mode", mode])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let err = String::from_utf8(output.stderr).unwrap();
        assert!(
            err.contains(&mode.to_uppercase()) && err.contains("interpret"),
            "{err}"
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn jit_repl_keeps_compiled_functions_between_inputs() {
    let (out, err) = session_with_args(
        "function add(a,b){return a+b}\nadd(40,2)\nadd('4',2)\n",
        &["--mode", "jit", "--jit-threshold", "1", "--jit-stats"],
    );
    assert_eq!(out, "undefined\n42\n\"42\"\n");
    assert!(
        err.contains("add calls=2 compile_attempts=1 native=2"),
        "{err}"
    );
}
