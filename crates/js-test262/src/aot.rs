//! Linux host for isolated Test262 workers. Each test is compiled before
//! execution with the same object writer as the CLI, then linked as ELF.
//! Only freshly generated code is accepted. There is no user-supplied
//! object path, no shell and no fallback when linking or loading fails.
use crate::{AotCounts, Variant};
use js_engine::{aot::LinkedEntry, Engine, ExecutionOutcome, ModuleLoader};
use js_syntax::ProgramKind;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::process::Command;

fn image(bytes: &[u8]) -> io::Result<File> {
    // SAFETY: a static C string is provided. The returned descriptor is
    // uniquely owned and closed by File on every path.
    let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    let fd = unsafe { libc::memfd_create(c"justscript-test".as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful memfd_create returns a new owned descriptor.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(bytes)?;
    file.rewind()?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: F_ADD_SEALS takes one integer argument on an open memfd.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

struct Library(*mut libc::c_void);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: owned result of dlopen, after the VM dropped its entry table.
        unsafe { libc::dlclose(self.0) };
    }
}

fn linker_error() -> String {
    // SAFETY: consume the thread-local error before another loader call.
    unsafe {
        let error = libc::dlerror();
        if error.is_null() {
            return "no error detail".into();
        }
        CStr::from_ptr(error).to_string_lossy().into_owned()
    }
}

pub(crate) fn execute(
    engine: &mut Engine,
    loader: &dyn ModuleLoader,
    path: &Path,
    src: &str,
    variant: Variant,
) -> Result<(ExecutionOutcome, AotCounts), String> {
    let name = path.display().to_string();
    let (name, kind) = if variant == Variant::Module {
        (loader.resolve(None, &name)?, ProgramKind::Module)
    } else {
        (name, ProgramKind::Script)
    };
    let module = engine
        .compile_named(name, &variant.source(src), kind)
        .map_err(|e| format!("AOT frontend: {e}"))?;
    let object = engine
        .emit_object(&module)
        .map_err(|e| format!("AOT compilation: {e}"))?;
    let compiled_bodies = 1 + module.bytecode.functions.len();
    let input = image(&object).map_err(|e| format!("AOT input: {e}"))?;
    let linked = Command::new("ld.lld")
        .args(["--threads=1", "-shared", "-o", "-", "/proc/self/fd/0"])
        .stdin(input)
        .output()
        .map_err(|e| format!("cannot run ld.lld: {e}"))?;
    if !linked.status.success() {
        return Err(format!(
            "ld.lld: {}",
            String::from_utf8_lossy(&linked.stderr)
        ));
    }
    let elf = image(&linked.stdout).map_err(|e| format!("AOT image: {e}"))?;
    let name = CString::new(format!("/proc/self/fd/{}", elf.as_raw_fd())).unwrap();
    // Keep the ABI entry in the executable's dynamic symbol table.
    std::hint::black_box(js_engine::aot::justscript_runtime_v10 as *const ());
    // SAFETY: the path names only the sealed ELF just linked by the host.
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format!("dlopen: {}", linker_error()));
    }
    let lib = Library(handle);
    // SAFETY: the handle is live and this symbol is emitted by AotCompiler.
    let symbol = unsafe { libc::dlsym(lib.0, c"justscript_entry".as_ptr()) };
    if symbol.is_null() {
        return Err(format!("dlsym: {}", linker_error()));
    }
    // SAFETY: the object writer and host agree on the C ABI. The entry never
    // escapes the synchronous invocation and the library outlives its VM.
    let entry: LinkedEntry = unsafe { std::mem::transmute(symbol) };
    let (result, stats) = unsafe { engine.run_linked_with_loader(entry, loader) };
    if stats.entries.len() != compiled_bodies {
        return Err(format!("AOT entry table mismatch: {result:?}"));
    }
    let counts = AotCounts {
        object_bytes: object.len(),
        compiled_bodies,
        root_entries: stats.entries[0],
        native_entries: stats.entries.iter().sum(),
    };
    if result.is_ok() && counts.root_entries == 0 {
        return Err("AOT completed without entering the root body".into());
    }
    Ok((
        match result {
            Ok(value) => ExecutionOutcome::Completed(value),
            Err(error) => ExecutionOutcome::Failed(error),
        },
        counts,
    ))
}
