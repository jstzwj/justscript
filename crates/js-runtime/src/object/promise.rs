//! Promise 域数据类型：`PromiseData`/`PromiseState`/`PromiseReaction`/`PromiseCapability`、
//! 组合器共享状态（all/allSettled/allKeyed/any 的 element+state 对）、
//! `Array.fromAsync` 的 `FromAsyncElement`/`FromAsyncState`。阶段 4 从原
//! object/mod.rs 机械搬出。

use super::*;
#[derive(Clone, Debug)]
pub enum PromiseState {
    Pending,
    Fulfilled(Value),
    Rejected(Value),
}

/// A PromiseCapability Record (27.5.1.1): the promise plus its
/// user-callable settle functions. Present on a reaction when it was created
/// by `Promise.prototype.then` — the reaction job settles through these
/// (observable `Call`s) instead of the engine's internal fast path, so a
/// custom species constructor's resolve/reject behave exactly as specified.
#[derive(Clone, Debug)]
pub struct PromiseCapability {
    pub promise: JsObject,
    pub resolve: Value,
    pub reject: Value,
}

/// A VM-owned continuation. Its lifetime follows the awaited Promise and
/// then the queued job, including when the host starts another script.
pub trait AwaitContinuation: crate::gc::Trace + std::fmt::Debug {
    fn as_any(&self) -> &dyn std::any::Any;
}

#[derive(Clone, Debug)]
pub struct PromiseReaction {
    pub on_fulfilled: Option<Value>,
    pub on_rejected: Option<Value>,
    pub result: JsObject,
    /// When set, the reaction job settles this capability via observable
    /// `Call`s (spec NewPromiseReactionJob steps 8–9) rather than the
    /// internal settle used by VM-internal reactions.
    pub capability: Option<PromiseCapability>,
    /// VM continuation resumed by this reaction instead of invoking a JS
    /// handler. `None` for ordinary `.then` reactions.
    pub continuation: Option<Rc<dyn AwaitContinuation>>,
    /// Internal PerformPromiseAll resolve-element continuation. Unlike a JS
    /// handler this updates the shared indexed values list directly; the
    /// reaction job still provides the required asynchronous turn.
    pub promise_all: Option<PromiseAllElement>,
    /// Internal PerformPromiseAllSettled resolve/reject-element continuation.
    pub promise_all_settled: Option<PromiseAllSettledElement>,
    /// Internal PerformPromiseAny reject-element continuation.
    pub promise_any: Option<PromiseAnyElement>,
}

#[derive(Clone, Debug)]
pub struct PromiseAllElement {
    pub state: Rc<RefCell<PromiseAllState>>,
    pub index: usize,
}

#[derive(Debug)]
pub struct PromiseAllState {
    pub values: Vec<Value>,
    pub already_called: Vec<bool>,
    pub remaining: usize,
    pub result: JsObject,
}

#[derive(Clone, Debug)]
pub struct PromiseAllResolveElement {
    pub state: Rc<RefCell<PromiseAllResolveState>>,
    pub index: usize,
}

#[derive(Debug)]
pub struct PromiseAllResolveState {
    pub values: Vec<Value>,
    pub already_called: Vec<bool>,
    pub remaining: usize,
    pub resolve: Value,
}

/// Shared state for `Promise.allSettled` (spec: PerformPromiseAllSettled). Each
/// element writes a `{status, value|reason}` record; BOTH the resolve and the
/// reject element settle the shared values list (allSettled never rejects early
/// on an element rejection). `resolve` is the capability resolve that receives
/// the completed array once `remaining` hits zero.
#[derive(Clone, Debug)]
pub struct PromiseAllSettledElement {
    pub state: Rc<RefCell<PromiseAllSettledState>>,
    pub index: usize,
}

#[derive(Debug)]
pub struct PromiseAllSettledState {
    pub values: Vec<Value>,
    pub already_called: Vec<bool>,
    pub remaining: usize,
    pub resolve: Value,
}

/// Shared state for `Promise.allKeyed` / `Promise.allSettledKeyed` (spec:
/// PerformPromiseAllKeyed). Like PerformPromiseAll but keyed: the result is a
/// **null-prototype object** whose own keys (in `promises.[[OwnPropertyKeys]]`
/// order, enumerable ones only) map to the settled values. `settled_variant`
/// switches the `allSettledKeyed` per-element `{status, value|reason}`
/// records. `keys[i]` is the property key as a Value (String or Symbol).
#[derive(Clone, Debug)]
pub struct PromiseAllKeyedElement {
    pub state: Rc<RefCell<PromiseAllKeyedState>>,
    pub index: usize,
    /// `false` = the onFulfilled element, `true` = the onRejected element
    /// (only minted by the allSettled variant).
    pub rejected: bool,
}

#[derive(Debug)]
pub struct PromiseAllKeyedState {
    pub keys: Vec<Value>,
    pub values: Vec<Value>,
    pub already_called: Vec<bool>,
    pub remaining: usize,
    pub resolve: Value,
    pub settled_variant: bool,
}

/// Internal continuation state for `Array.fromAsync` (spec: ArrayFromAsync).
/// The native driver runs synchronously until it must await, then attaches
/// resume elements to `PromiseResolve(%Promise%, v).then(...)` — observably
/// identical to an async function's `await` (one microtask per await, the
/// same user-visible `resolve`/`then` Gets).
#[derive(Clone, Debug)]
pub struct FromAsyncElement {
    pub state: Rc<RefCell<FromAsyncState>>,
}

#[derive(Debug)]
pub struct FromAsyncState {
    /// `true`: async-iterator mode (`iterator` + `next_method`); `false`:
    /// array-like mode (`items` + `len`).
    pub async_iter: bool,
    /// Iterator mode came from @@asyncIterator (vs a SYNC @@iterator — whose
    /// values must still be awaited per the async-from-sync contract).
    pub native_async: bool,
    pub iterator: Value,
    pub next_method: Value,
    pub items: Value,
    pub len: usize,
    pub a: Value,
    pub k: usize,
    pub mapping: bool,
    pub mapper: Value,
    pub this_arg: Value,
    pub resolve: Value,
    pub reject: Value,
    /// 0 = resuming with an awaited `next()` IteratorResult; 1 = resuming
    /// with an awaited mapped value (define + advance); 2 = resuming with an
    /// awaited array-like kValue (map-or-define).
    pub step: u8,
}

/// Shared state for `Promise.any` (spec: PerformPromiseAny). Rejections
/// accumulate into `errors`; the FIRST fulfillment settles the result promise.
/// `reject` is the capability reject that receives the AggregateError once
/// `remaining` hits zero. `result` is the result promise itself (used by the
/// early-fulfillment fast path).
#[derive(Clone, Debug)]
pub struct PromiseAnyElement {
    pub state: Rc<RefCell<PromiseAnyState>>,
    pub index: usize,
}

#[derive(Debug)]
pub struct PromiseAnyState {
    pub errors: Vec<Value>,
    pub already_called: Vec<bool>,
    pub remaining: usize,
    pub reject: Value,
    pub resolve: Value,
    pub result: JsObject,
}

#[derive(Clone, Debug)]
pub struct PromiseData {
    pub state: PromiseState,
    pub reactions: Vec<PromiseReaction>,
}
