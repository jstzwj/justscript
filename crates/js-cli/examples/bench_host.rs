//! Static benchmark host. Link the archive with one trusted object from
//! the matching compiler. See scripts/bench-modes.py.
#![cfg(not(test))]

use js_engine::{Engine, EngineConfig};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

unsafe extern "C" {
    fn justscript_entry(context: *mut std::ffi::c_void) -> u32;
}

// Use a separate exported symbol so the benchmark runner can also link
// the archive into an ordinary C main without compiling the engine again.
#[unsafe(no_mangle)]
pub extern "C" fn justscript_benchmark(max_steps: u64) -> i32 {
    let mut engine = Engine::new(EngineConfig {
        max_steps,
        ..Default::default()
    });
    // SAFETY: the driver emits and links a single same-version, native
    // object into this process. Its entry table is live until exit.
    let (result, stats) = unsafe { engine.run_linked_profiled(justscript_entry) };
    match result {
        Ok(value) if stats.entries.first() == Some(&1) => {
            println!("{value:?}");
            if std::env::var_os("JUSTSCRIPT_BENCH_STATS").is_some() {
                eprintln!("aot entries={:?}", stats.entries);
                for (slot, opt) in stats.optimizations.iter().enumerate() {
                    if opt.trace_entries > 0 {
                        eprintln!("aot function {slot} trace_entries={} trace_iterations={} trace_stores={} trace_exits={}",
                            opt.trace_entries, opt.trace_iterations, opt.trace_stores, opt.trace_exits);
                    }
                }
            }
            0
        }
        Ok(_) => {
            eprintln!("linked script did not enter native code exactly once");
            1
        }
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}
