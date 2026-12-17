#![cfg(feature = "aot")]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("justscript-aot-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_justscript"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn aot_run_and_eval_only_emit_objects() {
    let dir = TestDir::new("success");
    let source = "var counter=40; counter+=2; counter";
    fs::write(dir.0.join("input.js"), source).unwrap();
    let target = js_engine::Engine::default_interpreter().aot_target();
    for args in [
        vec!["--mode", "aot", "run", "input.js", "-o", "script.o"],
        vec![
            "eval", source, "--mode", "aot", "--output", "script.o", "--target", &target,
        ],
    ] {
        let out = dir.run(&args);
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{log}");
        assert!(out.stdout.is_empty());
        assert!(log.contains(&target) && log.contains("script.o"), "{log}");
        assert!(fs::metadata(dir.0.join("script.o")).unwrap().len() > 0);
    }
}

#[cfg(unix)]
#[test]
fn refuses_to_replace_a_symlink() {
    let dir = TestDir::new("symlink");
    let link = dir.0.join("result.o");
    std::os::unix::fs::symlink("missing.o", &link).unwrap();
    let out = dir.run(&["--mode", "aot", "eval", "42", "-o", "result.o"]);
    assert!(!out.status.success());
    assert!(link.is_symlink());
    assert!(!dir.0.join("missing.o").exists());
}

#[test]
fn failed_aot_never_replaces_input_or_leaves_partial_output() {
    let dir = TestDir::new("failure");
    fs::write(dir.0.join("old.o"), b"existing").unwrap();
    fs::write(dir.0.join("script.js"), b"42").unwrap();
    fs::create_dir(dir.0.join("directory")).unwrap();
    for (args, diagnostic) in [
        (vec!["--mode", "aot", "eval", "42"], "output path"),
        (
            vec![
                "--mode",
                "aot",
                "eval",
                "42",
                "--target",
                "bad-target",
                "-o",
                "bad.o",
            ],
            "target triple",
        ),
        (
            vec![
                "--mode",
                "aot",
                "eval",
                "1;\nconsole.log(42)",
                "-o",
                "old.o",
            ],
            "GetNamedProp",
        ),
        (
            vec!["--mode", "aot", "eval", "function (", "-o", "bad.o"],
            "<eval>",
        ),
        (
            vec!["--mode", "aot", "run", "script.js", "-o", "./script.js"],
            "overwrite",
        ),
        (
            vec!["--mode", "aot", "eval", "42", "-o", "missing/path.o"],
            "cannot write",
        ),
        (
            vec!["--mode", "aot", "eval", "42", "-o", "directory"],
            "cannot write",
        ),
        (
            vec!["eval", "console.log(42)", "-o", "bad.o"],
            "require --mode aot",
        ),
    ] {
        let out = dir.run(&args);
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success(), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(
            log.contains(diagnostic) && !log.contains("panicked"),
            "{args:?} {log}"
        );
        assert_eq!(fs::read(dir.0.join("old.o")).unwrap(), b"existing");
        assert_eq!(fs::read(dir.0.join("script.js")).unwrap(), b"42");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 3, "{args:?}");
    }
}
