//! Link this host with one trusted JustScript object. See docs/aot.md.

// Cargo also builds examples during workspace tests with no script linked.
#[cfg(not(justscript_linked))]
fn main() {
    eprintln!("Link a script with scripts/link-aot.sh script.o");
    std::process::exit(1);
}

#[cfg(justscript_linked)]
fn main() {
    use js_engine::{Engine, EngineConfig};
    unsafe extern "C" {
        fn justscript_entry(context: *mut std::ffi::c_void) -> u32;
    }

    let mut config = EngineConfig::default();
    let mut stats = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--stats" => stats = true,
            "--max-steps" => {
                let Some(limit) = args
                    .next()
                    .and_then(|n| n.parse::<u64>().ok())
                    .filter(|n| *n > 0)
                else {
                    eprintln!("expected a positive --max-steps value");
                    std::process::exit(2);
                };
                config.max_steps = limit;
            }
            _ => {
                eprintln!("usage: aot-host [--max-steps N] [--stats]");
                std::process::exit(2);
            }
        }
    }
    let mut engine = Engine::new(config);
    // SAFETY: the build links one trusted object made by the same compiler
    // for this host. The linker keeps its code and metadata live throughout.
    let (result, counts) = unsafe { engine.run_linked_profiled(justscript_entry) };
    if stats {
        eprintln!("aot native entries: {:?}", counts.entries);
        for (i, opt) in counts.optimizations.iter().enumerate() {
            if *opt != Default::default() {
                eprintln!("aot function {i} inlined_calls={} initializer_inlines={} loop_iterations={} integer_branches={} field_updates={} element_adds={} field_adds={} elided_allocations={} trace_entries={} trace_iterations={} trace_stores={} trace_exits={} fold_iterations={}",
                    opt.inlined_calls, opt.initializer_inlines, opt.loop_iterations, opt.integer_branches, opt.field_updates, opt.element_adds, opt.field_adds, opt.elided_allocations,
                    opt.trace_entries, opt.trace_iterations, opt.trace_stores, opt.trace_exits, opt.fold_iterations);
            }
        }
        for (i, ic) in counts.call_ic.iter().enumerate() {
            if *ic != Default::default() {
                eprintln!("aot function {i} call_ic_hits={} call_ic_misses={} call_ic_fills={} leaf_calls={} compact_methods={}",
                    ic.hits, ic.misses, ic.fills, ic.leaf_calls, ic.compact_methods);
            }
        }
        for (i, ic) in counts.property_ic.iter().enumerate() {
            if *ic != Default::default() {
                eprintln!("aot function {i} ic_load_hits={} ic_store_hits={} ic_dense_hits={} ic_misses={} ic_fills={}",
                ic.load_hits, ic.store_hits, ic.dense_hits, ic.misses, ic.fills);
            }
        }
    }
    match result {
        Ok(value) => println!("{value:?}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
