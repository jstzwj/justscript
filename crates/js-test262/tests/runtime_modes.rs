//! Verify the parent/worker protocol without requiring a Test262 checkout.
use std::fs;
use std::process::Command;

#[test]
fn runtime_reports_the_selected_backend_and_real_worker_counters() {
    let root = std::env::temp_dir().join(format!("justscript-runner-{}", std::process::id()));
    let tests = root.join("test/language");
    fs::create_dir_all(&tests).unwrap();
    fs::write(
        tests.join("native.js"),
        "/*---\nflags: [noStrict]\n---*/\nvar o={x:40}; for(let i=0;i<2;i++)o.x=o.x+1;",
    )
    .unwrap();
    fs::write(
        tests.join("regex.js"),
        "/*---\nflags: [noStrict]\n---*/\ntry {/x/} catch(e) {}",
    )
    .unwrap();
    fs::write(
        tests.join("sites.js"),
        "/*---\nflags: [noStrict]\n---*/\nfunction inc(x){return x+1}let n=0;for(let i=0;i<42;i++)n=inc(n);",
    )
    .unwrap();
    let path = root.join("report.json");
    for mode in ["interpret", "jit", "aot"] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_js-test262"));
        cmd.arg("execute").arg(&root).arg("--json").arg(&path);
        if mode != "interpret" {
            cmd.args(["--mode", mode]);
        }
        let output = cmd.output().unwrap();
        if mode == "aot" || (mode == "jit" && !cfg!(feature = "jit")) {
            assert_eq!(output.status.code(), Some(2));
            assert!(!path.exists());
            continue;
        }
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(report["backend"], mode);
        assert_eq!(report["stats"]["pass"], 3, "{report}");
        let rows = &report["results"];
        if mode == "jit" {
            assert_eq!(rows[0]["jit"]["native_entries"], 1);
            assert_eq!(rows[0]["jit"]["interpreted_calls"], 0);
            assert_eq!(rows[0]["jit"]["ic_load_hits"], 1);
            assert_eq!(rows[0]["jit"]["ic_store_hits"], 1);
            assert_eq!(rows[0]["jit"]["ic_misses"], 2);
            assert_eq!(rows[1]["jit"]["native_entries"], 1);
            assert_eq!(rows[1]["jit"]["interpreted_calls"], 0);
            let calls = &rows[2]["jit"];
            assert_eq!(calls["call_ic_fills"], 1);
            assert!(calls["call_ic_hits"].as_u64().unwrap() > 0);
            assert!(calls["call_ic_misses"].as_u64().unwrap() > 0);
            assert!(calls["leaf_calls"].as_u64().unwrap() > 0);
            assert!(calls["inlined_calls"].as_u64().unwrap() > 0);
            assert!(calls["integer_branches"].as_u64().unwrap() > 0);
        } else {
            assert!(rows[0].get("jit").is_none());
        }
    }
    fs::remove_dir_all(root).unwrap();
}
