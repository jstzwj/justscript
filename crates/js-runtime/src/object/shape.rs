//! Hidden class（shape 树）核心（阶段 9a）。
//!
//! V8 风格：同一"属性名插入序列"的对象共享一条 shape 链。每个
//! [`ShapeRef`] 持有**完整** key 表（append-only：转移 = 父表拷贝+追加
//! 一个 key），对象侧（`Properties::PropInner::Shape`）只存值槽。属性
//! 查找退化为"key 在 entries 中的下标 → 槽位下标"；IC（阶段 9b）再把它
//! 退化为"shape 指针比较 + 槽位直读"。
//!
//! 内存管理：shape 是 `Gc<ShapeRef>` 且**永生**——thread-local 根单例 +
//! `Trace` 沿 transitions 树遍历（extra root 只需标记根，工作队列驱动
//! 的 trace 自动覆盖全树；与 INTERN 驻留表同构，注册必须每线程独立，
//! 理由见 `value/string.rs` 的 `INTERN_ROOTED` 注释）。永生的直接动机：
//! IC 以 [`Gc::addr`] 为键，non-moving + 永生 = 地址永不复用，IC 条目
//! 无需任何失效逻辑。
//!
//! [`SHAPE_CAP`] 封顶对抗病态程序（动态拼接的 key 序列造出无界 shape
//! 树）：满后 [`transition`] 返回 `None`，新对象停留在字典形态；已存在
//! 的 shape 不失效。

use std::cell::{Cell, RefCell};

use rustc_hash::FxHashMap;

use crate::gc::{Gc, GcObject, Trace, Visitor};
use crate::value::JsString;
use crate::value::intern_str;

/// 单个 shape 允许的最大属性数：超过即降级字典形态（V8 fast mode
/// ≈128；本实现的 entries 查找是线性扫描，取更小值）。
pub(crate) const SHAPE_MAX: usize = 32;

/// transitions 树的全局节点数上限。满后 [`transition`] 返回 `None`。
pub(crate) const SHAPE_CAP: usize = 8192;

/// 一个 hidden class：完整属性名表 + 转移边。构造后 `entries` 不变；
/// `transitions` 仅增长（canonical 共享靠"先查边、miss 才建节点"）。
pub(crate) struct ShapeRef {
    /// 完整 key 表（插入序）。约定：shape 形态下全部属性均为默认
    /// data 属性（T,T,T），attr 不在 shape 里表达。
    pub(crate) entries: Vec<JsString>,
    /// 转移边：key 的驻留指针地址 → 子 shape。key 用驻留
    /// [`JsString`] 的 `gc_addr` 索引（指针身份稳定，non-moving）。
    transitions: RefCell<FxHashMap<usize, Gc<ShapeRef>>>,
}

impl Trace for ShapeRef {
    fn trace(&self, v: &mut dyn Visitor) {
        for key in &self.entries {
            v.visit_js_string(key);
        }
        // transitions 树即全局 shape 注册表：从这里沿树遍历，
        // extra root 只需标记根节点。
        for child in self.transitions.borrow().values() {
            v.visit_gc(child.header_ptr());
        }
    }
}
impl GcObject for ShapeRef {}

thread_local! {
    static SHAPE_ROOT: RefCell<Option<Gc<ShapeRef>>> = const { RefCell::new(None) };
    static SHAPE_COUNT: Cell<usize> = const { Cell::new(0) };
    static SHAPE_ROOTED: Cell<bool> = const { Cell::new(false) };
}

fn ensure_shape_root() {
    if SHAPE_ROOTED.replace(true) {
        return;
    }
    crate::gc::heap::add_extra_root_tracer(|visitor| {
        // 只标记根：mark 工作队列驱动 `ShapeRef::trace`，transitions
        // 子节点（及其 entries 里的驻留 key）被递归覆盖。
        SHAPE_ROOT.with(|root| {
            if let Some(root) = root.borrow().as_ref() {
                visitor.visit_gc(root.header_ptr());
            }
        })
    });
}

/// 空 shape（树根）。首次访问时创建，之后共享。
pub(crate) fn root_shape() -> Gc<ShapeRef> {
    ensure_shape_root();
    SHAPE_ROOT.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.get_or_insert_with(|| {
            SHAPE_COUNT.with(|count| count.set(count.get() + 1));
            Gc::new(ShapeRef {
                entries: Vec::new(),
                transitions: RefCell::new(FxHashMap::default()),
            })
        })
        .clone()
    })
}

/// 沿 `key` 从 `parent` 转移：命中边则共享既有子 shape（canonical：
/// 相同插入序列的对象共享同一条链），miss 则拷贝 entries + 追加、挂边。
/// 返回 `None` = 树满（`SHAPE_CAP`）或链长到顶（`SHAPE_MAX`），调用方
/// 应降级字典形态。
pub(crate) fn transition(parent: &Gc<ShapeRef>, key: &str) -> Option<Gc<ShapeRef>> {
    ensure_shape_root();
    let interned = intern_str(key);
    let key_addr = interned.gc_addr();
    {
        let existing = {
            let parent_ref = parent.borrow();
            let hit = parent_ref
                .transitions
                .borrow()
                .get(&key_addr)
                .cloned();
            hit
        };
        if let Some(child) = existing {
            return Some(child);
        }
    }
    if SHAPE_COUNT.with(|count| count.get()) >= SHAPE_CAP {
        return None;
    }
    let child = {
        let parent_ref = parent.borrow();
        if parent_ref.entries.len() >= SHAPE_MAX {
            return None;
        }
        let mut entries = Vec::with_capacity(parent_ref.entries.len() + 1);
        entries.extend(parent_ref.entries.iter().cloned());
        entries.push(interned);
        Gc::new(ShapeRef {
            entries,
            transitions: RefCell::new(FxHashMap::default()),
        })
    };
    SHAPE_COUNT.with(|count| count.set(count.get() + 1));
    parent
        .borrow()
        .transitions
        .borrow_mut()
        .insert(key_addr, child.clone());
    Some(child)
}
