//! GC 根:线程局部根栈与 RAII 临时根。
//!
//! Phase 1b 起,跨 `Gc::new`(可能在分配点触发回收)持有的 Rust 栈局部
//! `Value` / `JsObject` / `Cell` 必须显式注册为临时根,否则 GC 无法从根集
//! 到达它们,会被误回收。本模块提供线程局部根栈 [`ROOT_STACK`] 与配套的
//! push/pop;`root!` 宏在 Phase 1b 随回收器一起落地。
//!
//! 持久根(Interpreter 的 frames/jobs/suspended_*/realm/persistent)不走
//! 这个栈 —— 它们由 Interpreter 注册的 root provider 直接遍历(Phase 1b)。

use crate::value::Value;
use std::cell::RefCell;

thread_local! {
    pub(crate) static ROOT_STACK: RefCell<Vec<Value>> = RefCell::new(Vec::new());
}

/// 压入一个临时根。
pub(crate) fn push_root(v: Value) {
    ROOT_STACK.with(|s| s.borrow_mut().push(v));
}

/// 弹出一个临时根。
pub(crate) fn pop_root() {
    ROOT_STACK.with(|s| s.borrow_mut().pop());
}

/// 用当前根栈内容调用 `f`(GC mark 阶段使用)。
pub(crate) fn with_roots<R>(f: impl FnOnce(&[Value]) -> R) -> R {
    ROOT_STACK.with(|s| f(&s.borrow()))
}

/// RAII 临时根 guard:`root!` 宏压栈后创建,drop 时弹栈。
pub struct ScopedRoot {
    _private: (),
}

impl ScopedRoot {
    pub(crate) fn new() -> ScopedRoot {
        ScopedRoot { _private: () }
    }
}

impl Drop for ScopedRoot {
    fn drop(&mut self) {
        pop_root();
    }
}
