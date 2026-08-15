//! 迭代器域数据类型：`IteratorData`/`IteratorSource`、`RegExpStringIteratorData`、
//! Iterator helpers（`IteratorHelperData`/`State`/`Kind`/`ZipMode`）与
//! `WrappedIteratorData`（Async-from-Sync 包装）。阶段 4 从原 object/mod.rs 机械搬出。

use super::*;
#[derive(Clone, Debug)]
pub enum IteratorSource {
    Indexed(Value),
    /// Immutable UTF-16 snapshot used by %StringIteratorPrototype%. Unlike an
    /// indexed array-like source, `next` advances by one Unicode code point
    /// (a valid surrogate pair together, a lone surrogate by itself).
    String(crate::value::JsString),
    Map(JsObject),
    Set(JsObject),
}

#[derive(Clone, Debug)]
pub struct IteratorData {
    pub source: Option<IteratorSource>,
    pub next_index: usize,
    pub kind: CollectionIteratorKind,
}

#[derive(Clone, Debug)]
pub struct RegExpStringIteratorData {
    pub regexp: Value,
    pub string: crate::value::JsString,
    pub global: bool,
    pub unicode: bool,
    pub done: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IteratorHelperState {
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IteratorZipMode {
    Shortest,
    Longest,
    Strict,
}

#[derive(Clone, Debug)]
pub enum IteratorHelperKind {
    Map {
        mapper: Value,
        counter: u64,
    },
    Filter {
        predicate: Value,
        counter: u64,
    },
    Take {
        remaining: f64,
    },
    Drop {
        remaining: f64,
    },
    FlatMap {
        mapper: Value,
        counter: u64,
        inner: Option<crate::value::IteratorRecord>,
    },
    Concat {
        iterables: Vec<(Value, Value)>,
        index: usize,
        inner: Option<crate::value::IteratorRecord>,
    },
    Zip {
        records: Vec<crate::value::IteratorRecord>,
        mode: IteratorZipMode,
        padding: Vec<Value>,
        /// `None` produces an Array; `Some(keys)` produces the
        /// null-prototype record required by `Iterator.zipKeyed`.
        keys: Option<Vec<PropertyKey>>,
    },
}

/// Non-reflectable state for an Iterator Helper object. The source Iterator
/// Record captures `next` exactly once at helper creation; `state` enforces the
/// generator-style reentrancy contract shared by all lazy helper kinds.
#[derive(Clone, Debug)]
pub struct IteratorHelperData {
    pub iterated: Option<crate::value::IteratorRecord>,
    pub state: IteratorHelperState,
    pub kind: IteratorHelperKind,
}

#[derive(Clone, Debug)]
pub struct WrappedIteratorData {
    pub iterator: Value,
    pub next_method: Value,
}
