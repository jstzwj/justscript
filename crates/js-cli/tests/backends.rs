use std::process::Command;

#[test]
fn unavailable_backends_fail_without_running_the_script() {
    for (mode, enabled) in [
        ("jit", cfg!(feature = "jit")),
        ("aot", cfg!(feature = "aot")),
    ] {
        if enabled {
            continue;
        }
        let output = Command::new(env!("CARGO_BIN_EXE_justscript"))
            .args(["--mode", mode, "eval", "console.log(42)"])
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(output.stdout.is_empty());
        assert!(stderr.contains("engine fault"), "{stderr}");
        assert!(stderr.contains("<eval>:1:1"), "{stderr}");
        assert!(stderr.contains(&mode.to_uppercase()), "{stderr}");
        assert!(stderr.contains("not enabled"), "{stderr}");
    }
}

#[test]
fn info_separates_build_features_from_execution_support() {
    let output = Command::new(env!("CARGO_BIN_EXE_justscript"))
        .arg("info")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains(env!("CARGO_PKG_VERSION")));
    let available = text
        .lines()
        .find(|line| line.starts_with("available backends: interpret (default)"))
        .unwrap();
    for (mode, enabled) in [
        ("jit", cfg!(feature = "jit")),
        ("aot", cfg!(feature = "aot")),
    ] {
        assert_eq!(available.contains(mode), enabled, "{text}");
        let state = match (mode, enabled) {
            ("jit", true) => "enabled, native execution available",
            (_, true) => "enabled, object emission available",
            (_, false) => "disabled",
        };
        assert!(text.contains(&format!("{mode}: feature {state}")));
    }
}

#[test]
fn explicit_interpret_mode_and_default_eval_agree() {
    for args in [
        vec!["eval", "40 + 2"],
        vec!["--mode", "interpret", "eval", "40 + 2"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_justscript"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"Integer(42)\n");
    }
}

#[cfg(feature = "jit")]
#[test]
fn jit_counts_caller_and_callee_invocations_without_counting_resumes() {
    let output = Command::new(env!("CARGO_BIN_EXE_justscript"))
        .args([
            "--mode",
            "jit",
            "--jit-threshold",
            "1",
            "--jit-stats",
            "eval",
            "function add(a,b){return a+b} add('4',2); add(40,2)",
        ])
        .output()
        .unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{log}");
    assert_eq!(output.stdout, b"Integer(42)\n");
    assert!(
        log.contains("<main> calls=1 compile_attempts=1 native=1 interpreted=0"),
        "{log}"
    );
    assert!(!log.contains("Unsupported"), "{log}");
    assert!(
        log.contains("add calls=2 compile_attempts=1 native=2 interpreted=0 numeric_slow_paths=1"),
        "{log}"
    );
}
