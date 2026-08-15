//! 绑定域：`Cell` / `BindingCell`（闭包/模块导入共享绑定单元，GC 管理）、
//! `DynamicEnvironment`（sloppy direct eval 的声明式环境）、`BindingReference`、
//! `BindingError`。阶段 4 从原 value.rs 机械搬出。

use super::*;
/// A shared ECMAScript binding cell, captured by closures and module imports.
///
/// An indirect cell is a read-only view of another binding. This models module
/// import bindings without making the exporting binding itself immutable.
///
/// GC-managed (`Gc<BindingCell>`): cells are the mechanism by which closure
/// cycles form — a cell's value may reference a function whose upvalues
/// include the very same cell — so they must live on the tracing heap.
#[derive(Clone)]
pub struct Cell(Gc<BindingCell>);

/// A declarative Environment Record whose bindings may be introduced at
/// runtime by sloppy direct eval. The record is shared by frames and closures
/// so bindings created after a closure is instantiated are still visible.
#[derive(Clone, Debug)]
pub struct DynamicBinding {
    pub cell: Cell,
    pub deletable: bool,
}

/// GC-managed: a dynamic environment is shared by frames and closures, and
/// its bindings participate in closure reference cycles.
pub type DynamicEnvironment = Gc<HashMap<String, DynamicBinding>>;

pub fn new_dynamic_environment() -> DynamicEnvironment {
    Gc::new(HashMap::new())
}

/// An ECMAScript identifier Reference retained across evaluation of its RHS.
///
/// This is VM-internal state, not a JavaScript value. Compound assignments,
/// updates and destructuring must perform PutValue using the Environment Record
/// selected when the left-hand side was evaluated, even if a getter or direct
/// eval mutates the environment chain before the write occurs.
#[derive(Clone, Debug)]
pub enum BindingReference {
    Declarative {
        cell: Cell,
        strict: bool,
    },
    Object {
        base: Value,
        name: String,
        strict: bool,
    },
    Unresolvable {
        name: String,
        strict: bool,
    },
}

enum BindingCell {
    Direct(RefCell<BindingState>),
    Indirect(Cell),
}

// GC 堆对象:Phase 1a 为空 trace(GC 关闭);Phase 1b 覆盖
// Direct(BindingState.value) 与 Indirect(target)。
impl crate::gc::Trace for BindingCell {
    fn trace(&self, visitor: &mut dyn crate::gc::Visitor) {
        // 完备性契约:Direct 遍历 BindingState.value,Indirect 穿透目标
        // cell —— 遗漏这里等于切断所有局部变量/闭包捕获的可达性(实锤
        // 过的 UAF:存在 local 里的对象被整片误回收)。
        match self {
            BindingCell::Direct(state) => {
                if let Some(value) = &state.borrow().value {
                    visitor.visit_value(value);
                }
            }
            BindingCell::Indirect(target) => visitor.visit_cell(target),
        }
    }
}
impl crate::gc::GcObject for BindingCell {}

struct BindingState {
    value: Option<Value>,
    mutable: bool,
    /// Declarative Environment Record binding [[Strict]]. This is distinct
    /// from the strictness of the Reference performing a write. `const`
    /// bindings set it, while a named function expression's inner immutable
    /// name binding deliberately does not.
    strict: bool,
}

#[derive(Clone, Debug)]
pub enum BindingError {
    Uninitialized,
    Immutable,
    /// Throw an arbitrary completion value (e.g. the TypeError produced by the
    /// strict-mode `arguments.callee` / `arguments.caller` thrower accessor).
    Throw(Value),
}

impl Cell {
    pub fn initialized(value: Value, mutable: bool) -> Self {
        Self(Gc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: Some(value),
            mutable,
            strict: !mutable,
        }))))
    }

    /// Create an initialized immutable binding with an explicit [[Strict]]
    /// bit. Named function-expression bindings use `strict = false`; ordinary
    /// lexical constants and imports use the default strict immutable helper.
    pub fn initialized_immutable(value: Value, strict: bool) -> Self {
        Self(Gc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: Some(value),
            mutable: false,
            strict,
        }))))
    }

    pub fn mutable(value: Value) -> Self {
        Self::initialized(value, true)
    }

    pub fn uninitialized(mutable: bool) -> Self {
        Self(Gc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: None,
            mutable,
            strict: !mutable,
        }))))
    }

    pub fn uninitialized_immutable(strict: bool) -> Self {
        Self(Gc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: None,
            mutable: false,
            strict,
        }))))
    }

    pub fn immutable_import(target: Cell) -> Self {
        Self(Gc::new(BindingCell::Indirect(target)))
    }

    /// 该 cell 的 GC header 指针(标记用)。
    pub(crate) fn header_ptr(&self) -> std::ptr::NonNull<crate::gc::GcHeader> {
        self.0.header_ptr()
    }

    pub fn get(&self) -> Result<Value, BindingError> {
        let guard = self.0.borrow();
        match &*guard {
            BindingCell::Direct(state) => state
                .borrow()
                .value
                .clone()
                .ok_or(BindingError::Uninitialized),
            BindingCell::Indirect(target) => target.get(),
        }
    }

    /// InitializeBinding semantics: write the *first* value into a freshly
    /// created binding — the path that finalizes a `let`/`const` initializer,
    /// a destructuring binding pattern, a parameter, or an import.
    ///
    /// This is **one-shot**: once the binding holds a value, a second
    /// `initialize` is rejected (`Immutable`) rather than silently overwriting.
    /// Reaching an already-initialized cell here would mean the bytecode layer
    /// reused one slot across block scopes or loop iterations instead of
    /// minting a fresh cell for each binding — each `let`/`const` in a nested
    /// block and each `for`/`for-in`/`for-of` iteration must get its own cell,
    /// so a second initialize is a bug to surface, not paper over. `const`
    /// single-assignment is still independently enforced by `set_mutable`
    /// rejecting assignment writes to an immutable cell. Indirect import
    /// bindings are always immutable.
    pub fn initialize(&self, value: Value) -> Result<(), BindingError> {
        let guard = self.0.borrow();
        match &*guard {
            BindingCell::Direct(state) => {
                let mut state = state.borrow_mut();
                if state.value.is_some() {
                    return Err(BindingError::Immutable);
                }
                state.value = Some(value);
                // 写屏障:内层 RefCell 的写入绕过 `Gc::borrow_mut` —— old
                // cell 写入 young 值必须进 remembered set,否则下轮 minor
                // 丢失 old→young 边(local 槽里的迭代器/对象被误回收,
                // 2026-08 for-of 大数组实锤 SEGV 的根因)。
                crate::gc::heap::write_barrier(self.0.header_ptr());
                Ok(())
            }
            BindingCell::Indirect(_) => Err(BindingError::Immutable),
        }
    }

    /// SetMutableBinding semantics: assign to an already-initialized mutable
    /// binding. Uninitialized (TDZ) bindings reject with `Uninitialized`;
    /// immutable bindings (a finalized `const`) reject with `Immutable`.
    pub fn set_mutable(&self, value: Value) -> Result<(), BindingError> {
        self.set_mutable_with_strict(value, false)
    }

    /// SetMutableBinding with the strictness carried by the Reference. An
    /// immutable binding rejects when either the binding's own [[Strict]] bit
    /// or the Reference's strict flag is true; otherwise the assignment is a
    /// silent no-op. This distinction is observable for named function
    /// expression bindings (`function f(){ f = 1 }`), whose [[Strict]] is false.
    pub fn set_mutable_with_strict(
        &self,
        value: Value,
        reference_strict: bool,
    ) -> Result<(), BindingError> {
        let guard = self.0.borrow();
        match &*guard {
            BindingCell::Direct(state) => {
                let mut state = state.borrow_mut();
                if state.value.is_none() {
                    return Err(BindingError::Uninitialized);
                }
                if !state.mutable {
                    return if state.strict || reference_strict {
                        Err(BindingError::Immutable)
                    } else {
                        Ok(())
                    };
                }
                state.value = Some(value);
                // 写屏障:同 initialize —— 内层 RefCell 绕过 Gc::borrow_mut,
                // old cell 的 old→young 边必须显式进 remembered set。
                crate::gc::heap::write_barrier(self.0.header_ptr());
                Ok(())
            }
            BindingCell::Indirect(_) => Err(BindingError::Immutable),
        }
    }

    /// Backwards-compatible alias: callers previously routed both
    /// InitializeBinding and SetMutableBinding through `set`. New code should
    /// call [`initialize`](Self::initialize) or [`set_mutable`](Self::set_mutable)
    /// explicitly so the binding semantics are unambiguous. This resolves to
    /// SetMutableBinding (the assignment path), matching the historical
    /// behavior for the still-migrated call sites.
    pub fn set(&self, value: Value) -> Result<(), BindingError> {
        self.set_mutable(value)
    }

    pub fn is_initialized(&self) -> bool {
        let guard = self.0.borrow();
        match &*guard {
            BindingCell::Direct(state) => state.borrow().value.is_some(),
            BindingCell::Indirect(target) => target.is_initialized(),
        }
    }

    pub fn ptr_eq(left: &Cell, right: &Cell) -> bool {
        let lg = left.0.borrow();
        let rg = right.0.borrow();
        match (&*lg, &*rg) {
            (BindingCell::Indirect(left), _) => Cell::ptr_eq(left, right),
            (_, BindingCell::Indirect(right)) => Cell::ptr_eq(left, right),
            _ => Gc::ptr_eq(&left.0, &right.0),
        }
    }
}

impl fmt::Debug for Cell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.get() {
            Ok(value) => f.debug_tuple("Cell").field(&value).finish(),
            Err(BindingError::Uninitialized) => f.write_str("Cell(<uninitialized>)"),
            // `Cell::get` never produces Immutable/Throw — those originate only
            // in argument-exotic accessor paths, not from reading a binding cell.
            Err(BindingError::Immutable) | Err(BindingError::Throw(_)) => unreachable!(),
        }
    }
}
