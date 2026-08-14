//! 稳态吞吐微基准:young 分配 + 周期 minor GC(模拟引擎的 4MB 水位触发),
//! 另附 major 全堆耗时与 mutator 开销估算。
use js_runtime::gc::heap::{gc, gc_minor, GcHeap};
use js_runtime::object::ObjectData;
use std::time::Instant;

fn main() {
    // 少量持久根(模拟 globals),其余全为垃圾。
    let mut keep = Vec::new();
    for _ in 0..50 {
        let obj = ObjectData::new_handle();
        js_runtime::gc::heap::GcHeap::allocation_count(); // no-op touch
        keep.push(obj);
    }
    let n = 500_000;
    let mut minor_time = std::time::Duration::ZERO;
    let start = Instant::now();
    for i in 0..n {
        let _obj = ObjectData::new_handle();
        if i % 100_000 == 99_999 {
            let t = Instant::now();
            gc_minor();
            minor_time += t.elapsed();
        }
    }
    let elapsed = start.elapsed();
    let minors = GcHeap::minor_gc_count();
    println!(
        "steady-state: {n} allocs + {minors} minors in {elapsed:?} => {:.0} objs/ms total, minor time {minor_time:?} ({:.1}% mutator overhead)",
        n as f64 / elapsed.as_millis() as f64,
        minor_time.as_secs_f64() / elapsed.as_secs_f64() * 100.0
    );
    drop(keep);
    let t = Instant::now();
    gc();
    println!("major full-heap: {:?}", t.elapsed());
}
