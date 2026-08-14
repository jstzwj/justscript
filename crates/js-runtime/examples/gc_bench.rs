//! GC 五指标 benchmark harness(Phase 3)。
//!
//! 指标(每场景输出):
//! 1. allocation throughput —— objs/ms 与 MB/s(bump 快路径 + minor 循环)
//! 2. minor pause          —— p50 / p95 / max(每轮 `GcPassStats::pause`)
//! 3. bytes traced / allocated byte —— `marked_bytes / allocated`(分代收益:
//!    该值 << 1 表示绝大多数分配根本不用扫描活对象图)
//! 4. promotion rate       —— `promoted / marked_objects`(晋升压力)
//! 5. mutator overhead     —— `total_gc_time / wall clock`
//!
//! 场景:
//! - churn5:   95% 垃圾 + 5% 存活(典型请求式负载)
//! - all-dead: 100% 垃圾(分配吞吐上限)
//! - survival: 100% 存活(晋升/整页晋升压力)
//! - crossgen: old 容器反复装 young(写屏障 + remembered 扫描压力)
//!
//! 运行:`cargo run --release --example gc_bench -p js-runtime`
//! `JUSTSCRIPT_GC_TRACE=1` 另见每轮 trace 行。

use js_runtime::gc::heap::{add_extra_root_tracer, gc, gc_minor, GcHeap};
use js_runtime::gc::Visitor;
use js_runtime::object::ObjectData;
use js_runtime::value::Value;
use std::cell::RefCell;
use std::time::Instant;

thread_local! {
    /// 场景存活集(经 extra root tracer 精确保活,对 GC 可见)。
    static KEEP: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

fn keep(obj: &js_runtime::object::JsObject) {
    KEEP.with(|k| k.borrow_mut().push(Value::object(obj.clone())));
}

fn install_tracer() {
    thread_local! {
        static ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if ONCE.with(|o| o.replace(true)) {
        return;
    }
    add_extra_root_tracer(|v: &mut dyn Visitor| {
        KEEP.with(|k| {
            for value in k.borrow().iter() {
                v.visit_value(value);
            }
        });
    });
}

struct Report {
    name: &'static str,
    objects: usize,
    wall: std::time::Duration,
    pauses: Vec<f64>,
    allocated: usize,
    marked_bytes: usize,
    marked_objects: usize,
    promoted: usize,
    gc_time: std::time::Duration,
}

impl Report {
    fn print(&self) {
        let mut p = self.pauses.clone();
        p.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pick = |q: f64| -> f64 {
            if p.is_empty() {
                return 0.0;
            }
            let idx = ((p.len() as f64 - 1.0) * q).round() as usize;
            p[idx.min(p.len() - 1)]
        };
        let mb = self.allocated as f64 / (1024.0 * 1024.0);
        println!(
            "{:<10} objs={:<8} wall={:>8.1}ms | alloc {:>7.0} objs/ms {:#6.1} MB/s | \
             minor p50/p95/max {:#6.2}/{:#6.2}/{:#6.2}ms n={:<3} | \
             traced/alloc {:#6.3} | promo {:#5.1}% | overhead {:#5.2}%",
            self.name,
            self.objects,
            self.wall.as_secs_f64() * 1e3,
            self.objects as f64 / self.wall.as_secs_f64() / 1e3,
            mb / self.wall.as_secs_f64(),
            pick(0.5),
            pick(0.95),
            pick(1.0),
            p.len(),
            self.marked_bytes as f64 / self.allocated.max(1) as f64,
            self.promoted as f64 / self.marked_objects.max(1) as f64 * 100.0,
            self.gc_time.as_secs_f64() / self.wall.as_secs_f64() * 100.0,
        );
    }
}

/// 跑一个场景:`batch` 轮,每轮分配 `per_batch` 个对象,`keep_fn` 决定
/// 哪些进存活集;每轮之间手动 minor(与引擎 4MB 水位同语义)。
fn run_scenario(
    name: &'static str,
    batches: usize,
    per_batch: usize,
    keep_one_of: usize, // 每 N 个保留 1 个;usize::MAX = 全垃圾,1 = 全存活
    crossgen: bool,
) -> Report {
    install_tracer();
    // 场景隔离:清掉上一场景的存活集(thread-local 根,跨场景会污染
    // traced/promo 统计)。
    KEEP.with(|k| k.borrow_mut().clear());
    // 交叉代场景:先晋升一批 old 容器。
    let mut old_holders: Vec<js_runtime::object::JsObject> = Vec::new();
    if crossgen {
        for _ in 0..2000 {
            let holder = ObjectData::new_handle();
            keep(&holder);
            old_holders.push(holder);
        }
        gc_minor();
        gc_minor(); // holder 们晋升 old。
    }
    let wall_start = Instant::now();
    let gc_before = GcHeap::total_gc_time();
    let mut pauses = Vec::new();
    let mut allocated = 0usize;
    let mut marked_bytes = 0usize;
    let mut marked_objects = 0usize;
    let mut promoted = 0usize;
    let mut objects = 0usize;
    for b in 0..batches {
        for i in 0..per_batch {
            let obj = ObjectData::new_handle();
            if keep_one_of != usize::MAX && (b * per_batch + i) % keep_one_of == 0 {
                keep(&obj);
            } else if crossgen {
                // 写屏障压力:old 容器轮转装 young 引用。
                let idx = (b * per_batch + i) % old_holders.len();
                let mut holder = old_holders[idx].clone();
                holder.borrow_mut().slots.push(Value::object(obj));
                // 定期排空,防止 slot 无限增长把内存耗尽。
                if holder.borrow().slots.len() > 64 {
                    holder.borrow_mut().slots.clear();
                }
            }
            objects += 1;
        }
        gc_minor();
        if let Some(s) = GcHeap::last_minor_stats() {
            pauses.push(s.pause.as_secs_f64() * 1e3);
            allocated += s.allocated;
            marked_bytes += s.marked_bytes;
            marked_objects += s.marked_objects;
            promoted += s.promoted;
        }
    }
    Report {
        name,
        objects,
        wall: wall_start.elapsed(),
        pauses,
        allocated,
        marked_bytes,
        marked_objects,
        promoted,
        gc_time: GcHeap::total_gc_time() - gc_before,
    }
}

fn main() {
    println!(
        "{:<10} {:<48} {:<38} {:<16} {:<9} {:<10}",
        "scenario", "", "1.allocation throughput", "2.minor pause ms", "3.traced/alloc", "4.promo%  5.overhead%"
    );
    // 每场景 12 万对象,与 4MB 水位(约 2000 个 2KB 页分配)对齐轮次。
    run_scenario("churn5", 12, 10_000, 20, false).print();
    run_scenario("all-dead", 12, 10_000, usize::MAX, false).print();
    run_scenario("survival", 12, 10_000, 1, false).print();
    run_scenario("crossgen", 12, 10_000, usize::MAX, true).print();
    // 收尾:一次 major(全堆),观察 major pause。
    let t = Instant::now();
    gc();
    println!("final major pause: {:.3}ms", t.elapsed().as_secs_f64() * 1e3);
}
