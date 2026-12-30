//! Hidden class（shape 树）核心（阶段 9a；9b 重构 key 存储）。
//!
//! V8 风格：同一"属性名插入序列"的对象共享一条 shape 链。每个
//! [`ShapeRef`] 持有**完整** key 表（append-only：转移 = 父表拷贝+追加
//! 一个 key），对象侧（`Properties::PropInner::Shape`）只存值槽。属性
//! 查找退化为"key 在 entries 中的下标 → 槽位下标"；IC（阶段 9b）再把它
//! 退化为"shape 指针比较 + 槽位直读"。
//!
//! **key 存储不驻留**（9b 教训）：转移边键用 key 的 hash 指纹（`u64`），
//! 命中后以 `entries.last()` 内容校验兜底——指纹碰撞时保守放弃转移
//! （调用方降级字典），绝不错误共享。早期版本对每个转移 key 调
//! `intern_str` 驻留，被动态 key（数值串字典对象）灌爆全局驻留表
//! （`intern_units` + malloc + GC root 遍历一度占 Splay 画像 ~25%）。
//!
//! 内存管理：shape 是 `Gc<ShapeRef>` 且**永生**——thread-local 根单例 +
//! `Trace` 沿 transitions 树遍历（extra root 只需标记根，工作队列驱动
//! 的 trace 自动覆盖全树；与 INTERN 驻留表同构，注册必须每线程独立，
//! 理由见 `value/string.rs` 的 `INTERN_ROOTED` 注释）。永生的直接动机：
//! IC 以 [`Gc::addr`] 为键，non-moving + 永生 = 地址永不复用，IC 条目
//! 无需任何失效逻辑。`entries` 是裸 `String`（无 GC 边，trace 只剩
//! transitions）。
//!
//! [`SHAPE_CAP`]（全局节点数）与 [`TRANSITION_FANOUT_MAX`]（单节点出度）
//! 封顶对抗病态程序（动态拼接的 key 序列）：满后 [`transition`] 返回
//! `None`，新对象停留在字典形态；已存在的 shape 不失效。

use std::cell::{Cell, RefCell};

use rustc_hash::FxHashMap;

use crate::gc::{Gc, GcObject, Trace, Visitor};

/// 单个 shape 允许的最大属性数：超过即降级字典形态（V8 fast mode
/// ≈128；本实现的 entries 查找是线性扫描，取更小值）。
pub(crate) const SHAPE_MAX: usize = 32;

/// transitions 树的全局节点数上限。满后 [`transition`] 返回 `None`。
pub(crate) const SHAPE_CAP: usize = 8192;

/// 单个 shape 的转移**出度**上限：同一前缀下出现过这么多不同后继
/// key，说明这是字典用法（动态/数值 key，如 `ht[key]`、`conf_set[i]`），
/// 不是 hidden class 场景。此后该前缀拒绝新的转移（调用方降级字典），
/// 已有边继续命中。V8 的对应机制是 map deprecation/字典模式启发。
pub(crate) const TRANSITION_FANOUT_MAX: usize = 16;

/// 一个 hidden class：完整属性名表 + 转移边。构造后 `entries` 不变；
/// `transitions` 仅增长（canonical 共享靠"先查边、miss 才建节点"）。
pub struct ShapeRef {
    /// 完整 key 表（插入序）。约定：shape 形态下全部属性均为默认
    /// data 属性（T,T,T），attr 不在 shape 里表达。
    pub entries: Vec<String>,
    /// `entries` 的平行指纹表（`key_fingerprint`，构造时填充）：
    /// 属性查找从"n 次 String memcmp"退化为"1 次 hash + n 次 u64
    /// 比较 + 命中处一次内容校验"（碰撞极少且被校验兜底）。共享
    /// shape 全体对象摊销这份内存。
    entry_prints: Vec<u64>,
    /// 转移边：key 的 64 位 hash 指纹 → 子 shape。指纹碰撞由
    /// `entries.last()` 内容校验兜底（见 [`transition`]）。
    transitions: RefCell<FxHashMap<u64, Gc<ShapeRef>>>,
}

impl ShapeRef {
    /// `key` 在 `entries` 中的下标。指纹先行：u64 数组线性扫（SIMD
    /// 友好、无堆访问），命中处一次 String 比较校验防指纹碰撞；
    /// 指纹确定性保证 entries 命中 ⇒ 指纹必命中，无漏报。
    pub(crate) fn position(&self, key: &str) -> Option<usize> {
        let fp = key_fingerprint(key);
        self.entry_prints
            .iter()
            .enumerate()
            .find(|&(i, &p)| p == fp && self.entries[i] == key)
            .map(|(i, _)| i)
    }
}

impl Trace for ShapeRef {
    fn trace(&self, v: &mut dyn Visitor) {
        // entries 是裸 String（无 GC 边）；transitions 树即全局 shape
        // 注册表：从这里沿树遍历，extra root 只需标记根节点。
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
        // 子节点被递归覆盖。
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
                entry_prints: Vec::new(),
                transitions: RefCell::new(FxHashMap::default()),
            })
        })
        .clone()
    })
}

/// key 的 64 位指纹（FxHash）。碰撞由 [`transition`] 的内容校验兜底。
fn key_fingerprint(key: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    key.hash(&mut hasher);
    hasher.finish()
}

/// 沿 `key` 从 `parent` 转移：命中边则共享既有子 shape（canonical：
/// 相同插入序列的对象共享同一条链），miss 则拷贝 entries + 追加、挂边。
/// 返回 `None` = 树满（`SHAPE_CAP`）/ 链长到顶（`SHAPE_MAX`）/ 出度饱和
/// （`TRANSITION_FANOUT_MAX`，字典用法启发）/ 指纹碰撞（保守放弃），
/// 调用方应降级字典形态。
pub(crate) fn transition(parent: &Gc<ShapeRef>, key: &str) -> Option<Gc<ShapeRef>> {
    // 数值串 key（`"0"`、`"15"`…）是字典用法的强信号（`ht[i]`、
    // `conf_set[i+5]`）：一律不建/不查转移边，对象保持字典形态。
    if super::canonical_array_index(key).is_some() {
        return None;
    }
    ensure_shape_root();
    let fingerprint = key_fingerprint(key);
    {
        let existing = {
            let parent_ref = parent.borrow();
            let hit = parent_ref.transitions.borrow().get(&fingerprint).cloned();
            hit
        };
        if let Some(child) = existing {
            // 指纹命中后内容校验：碰撞（不同 key 同指纹）保守放弃，
            // 宁可降级字典也不错误共享。
            let genuine = child
                .borrow()
                .entries
                .last()
                .is_some_and(|last| last == key);
            return if genuine { Some(child) } else { None };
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
        // 出度饱和 = 字典用法（动态 key）：拒绝新转移，已 shape 化的
        // 对象在此降级，后来的对象直接保持字典形态。
        if parent_ref.transitions.borrow().len() >= TRANSITION_FANOUT_MAX {
            return None;
        }
        let mut entries = Vec::with_capacity(parent_ref.entries.len() + 1);
        entries.extend(parent_ref.entries.iter().cloned());
        entries.push(key.to_string());
        let mut entry_prints = Vec::with_capacity(entries.len());
        entry_prints.extend(parent_ref.entry_prints.iter().copied());
        entry_prints.push(fingerprint);
        Gc::new(ShapeRef {
            entries,
            entry_prints,
            transitions: RefCell::new(FxHashMap::default()),
        })
    };
    SHAPE_COUNT.with(|count| count.set(count.get() + 1));
    parent
        .borrow()
        .transitions
        .borrow_mut()
        .insert(fingerprint, child.clone());
    // old→young 转移边必须过写屏障：parent 已晋升而 child 在 nursery 时，
    // minor 只经 remembered set 穿透发现 young 引用——裸 insert 的边对
    // minor 不可见，child 被误回收（copyWithin 大数组样本 shape::transition
    // 的 String eq SEGV 根因）。parent 是 young 则屏障无操作（minor 全扫）。
    crate::gc::heap::write_barrier(parent.header_ptr());
    Some(child)
}

/// 只查不建：`parent` 沿 `key` 的既有转移边（StoreIC transition 命中
/// 用——命中时调用方直接 `slots.push` + 换 shape，跳过完整插入路径）。
/// 数值串 key 与指纹碰撞同样保守拒绝。
pub(crate) fn transition_child(parent: &Gc<ShapeRef>, key: &str) -> Option<Gc<ShapeRef>> {
    if super::canonical_array_index(key).is_some() {
        return None;
    }
    let fingerprint = key_fingerprint(key);
    let child = parent.borrow().transitions.borrow().get(&fingerprint).cloned();
    let child = child?;
    let genuine = child
        .borrow()
        .entries
        .last()
        .is_some_and(|last| last == key);
    if genuine { Some(child) } else { None }
}

pub(crate) fn clear_root() {
    SHAPE_ROOT.with(|slot| *slot.borrow_mut() = None);
    SHAPE_COUNT.set(0);
}
