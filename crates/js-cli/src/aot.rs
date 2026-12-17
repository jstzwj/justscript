//! Compile before opening the output. A same-directory rename publishes
//! the complete object atomically, preserving an old file on failure.

use super::Cmd;
use js_engine::Engine;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub(super) fn emit(
    engine: &Engine,
    cmd: Cmd,
    output: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let output = output.ok_or("AOT requires an output path (-o script.o)")?;
    let (name, source) = match cmd {
        Cmd::Run { path } => {
            let src = fs::read_to_string(&path).map_err(|e| format!("cannot read {path}: {e}"))?;
            if let Ok(dest) = output.canonicalize() {
                if dest == fs::canonicalize(&path)? {
                    return Err("AOT output would overwrite the input script".into());
                }
            }
            (path, src)
        }
        Cmd::Eval { source } => ("<eval>".into(), source),
        _ => return Err("AOT requires run or eval".into()),
    };
    let bytes = engine.compile_aot(name, &source)?;
    write_object(output, &bytes)
        .map_err(|e| format!("cannot write AOT object {}: {e}", output.display()))?;
    eprintln!(
        "AOT {} -> {} ({} bytes)",
        engine.aot_target(),
        output.display(),
        bytes.len()
    );
    Ok(())
}

fn write_object(output: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::symlink_metadata(output) {
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::other("output must be a regular file"));
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let dir = output
        .parent()
        .ok_or_else(|| io::Error::other("missing file name"))?;
    for suffix in 0..64 {
        let temp = dir.join(format!(".justscript-{}-{suffix}.tmp", std::process::id()));
        let mut file = match OpenOptions::new().create_new(true).write(true).open(&temp) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            result => result?,
        };
        let result = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(error) = result.and_then(|_| fs::rename(&temp, output)) {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        return Ok(());
    }
    Err(io::Error::other("cannot allocate temporary object file"))
}
