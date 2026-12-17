//! Link this host with one trusted JustScript object. See docs/aot.md.

// Cargo also builds examples during workspace tests with no script linked.
#[cfg(not(justscript_linked))]
fn main() {
    eprintln!("Link a script with scripts/link-aot.sh script.o");
    std::process::exit(1);
}

#[cfg(justscript_linked)]
fn main() {
    use js_engine::Engine;
    unsafe extern "C" {
        fn justscript_entry(context: *mut std::ffi::c_void) -> u32;
    }

    let mut engine = Engine::default_interpreter();
    // SAFETY: the build links one trusted object made by the same compiler
    // for this host. The linker keeps its code and metadata live throughout.
    match unsafe { engine.run_linked(justscript_entry) } {
        Ok(value) => println!("{value:?}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
