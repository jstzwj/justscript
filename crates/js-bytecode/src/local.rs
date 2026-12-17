//! Per-function local-variable slot allocation.

use std::collections::HashMap;

/// The declaration flavor of a frame slot, mirroring how the runtime must
/// instantiate its binding cell.
///
/// `Var` and `Parameter` slots are created already-initialized
/// (`Cell::mutable(...)`): `var` hoisting runs before the body and parameters
/// receive their argument at call time. `Let` and `Const` start in the
/// Temporal Dead Zone (`Cell::uninitialized(...)`); their initializers later
/// run through `InitializeBinding` (`InitLocal`/`InitUpvalue`).
///
/// `#[repr(u8)]` so a `let`/`const` declaration's flavor can travel inside a
/// `RenewLocal` instruction's immediate (the high two bits of its single
/// `u16` operand). The encoding is stable: [`Self::as_u8`] / [`Self::from_u8`]
/// are the only sanctioned conversions.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[repr(u8)]
#[cfg_attr(feature = "aot", derive(serde::Serialize, serde::Deserialize))]
pub enum BindingKind {
    /// `var` (function-scoped, hoisted, mutable). Also the default for
    /// synthesized scratch slots and the top-level `<main>` body.
    #[default]
    Var = 0,
    /// `let`: lexical, TDZ until its initializer runs, mutable afterwards.
    Let = 1,
    /// `const`: lexical, TDZ until its initializer runs, immutable afterwards.
    Const = 2,
    /// Formal parameter slot (mutable; bound to the supplied argument).
    Parameter = 3,
    /// The inner immutable name binding of a named function expression.
    /// Unlike `Const`, its Environment Record [[Strict]] bit is false: sloppy
    /// assignment silently does nothing while strict assignment throws.
    FunctionName = 4,
}

impl BindingKind {
    /// Stable u8 encoding for embedding inside bytecode immediates.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Inverse of [`Self::as_u8`]. Returns [`BindingKind::Var`] for any value
    /// outside the defined discriminants so a malformed immediate degrades to a
    /// mutable, already-defined cell rather than a TDZ or immutable one.
    pub const fn from_u8(byte: u8) -> BindingKind {
        match byte {
            1 => BindingKind::Let,
            2 => BindingKind::Const,
            3 => BindingKind::Parameter,
            4 => BindingKind::FunctionName,
            _ => BindingKind::Var,
        }
    }
}

/// Maps source-level names to local slot indices within one function.
#[derive(Debug, Default)]
pub struct LocalTable {
    by_name: HashMap<String, u16>,
    count: u16,
    /// Number of slots reserved for parameters at the front of the frame.
    pub param_count: u16,
    /// Source parameter names in positional order. The Arguments exotic object
    /// uses this to reconstruct which indices share a parameter binding: a
    /// duplicate name maps only its last occurrence (ECMA-262
    /// CreateMappedArgumentsObject walks the formals backwards and skips a name
    /// already in `mappedNames`).
    pub param_names: Vec<String>,
    /// Per-slot binding flavor (index = slot). Grows in lock-step with `count`.
    kinds: Vec<BindingKind>,
}

impl LocalTable {
    /// Restore the slot layout of a script without parameter or name metadata.
    #[cfg(feature = "aot")]
    pub fn from_script_kinds(kinds: Vec<BindingKind>) -> Option<Self> {
        Self::from_layout(kinds, Vec::new(), 0, Vec::new())
    }

    /// Restore the exact local and parameter layout stored in an AOT body.
    #[cfg(feature = "aot")]
    pub fn from_layout(
        kinds: Vec<BindingKind>,
        names: Vec<(String, u16)>,
        param_count: u16,
        param_names: Vec<String>,
    ) -> Option<Self> {
        let count = u16::try_from(kinds.len()).ok()?;
        if param_count > count
            || param_names.len() > usize::from(param_count)
            || names.iter().any(|(_, slot)| *slot >= count)
        {
            return None;
        }
        Some(Self {
            count,
            kinds,
            by_name: names.into_iter().collect(),
            param_count,
            param_names,
        })
    }

    pub fn new(param_count: u16) -> LocalTable {
        LocalTable {
            param_count,
            count: param_count,
            param_names: Vec::with_capacity(param_count as usize),
            kinds: vec![BindingKind::Parameter; param_count as usize],
            ..Default::default()
        }
    }

    /// Allocate (or reuse) a slot for `name`. Returns its index.
    ///
    /// New slots are `Var` by default; callers that lower a `let`/`const`
    /// declaration re-tag the slot via [`set_kind`](Self::set_kind). A reused
    /// slot keeps whatever kind a prior declaration installed so that, e.g., a
    /// `let` binding reached through hoisting stays lexical.
    pub fn intern(&mut self, name: impl Into<String>) -> u16 {
        let name = name.into();
        if let Some(&i) = self.by_name.get(&name) {
            return i;
        }
        let i = self.count;
        self.count += 1;
        self.kinds.push(BindingKind::Var);
        self.by_name.insert(name, i);
        i
    }

    /// Allocate a brand-new slot for `name` WITHOUT consulting the by-name map
    /// for reuse. This mints a fresh, distinct slot even when another binding of
    /// the same name already exists in this frame — used by the block-aware slot
    /// pre-allocation so a nested block's `let`/`const`/`using` shadowing
    /// declaration gets its own slot (the outer same-name binding keeps its slot
    /// and its already-captured closures keep pointing at it). The slot starts as
    /// `Var`; the declarator re-tags it. The most-recent mapping for `name`
    /// wins (the block's binding shadows the outer one while the block is live).
    pub fn alloc_fresh(&mut self, name: impl Into<String>) -> u16 {
        let name = name.into();
        let i = self.count;
        self.count += 1;
        self.kinds.push(BindingKind::Var);
        self.by_name.insert(name, i);
        i
    }

    /// Restore `name`'s prior mapping (the slot it had BEFORE a same-named
    /// `alloc_fresh` shadowed it), or forget the name entirely if there was no
    /// prior mapping. Used by [`CompilerCtx::leave_block`] when a block scope
    /// pops: the block's shadowing binding goes out of scope and the outer
    /// same-name binding (if any) becomes visible again at its original slot.
    /// The slot count is NOT shrunk — shadow slots are abandoned (their cells
    /// just go unreferenced once the block exits); this keeps slot indices
    /// stable for closures and the runtime frame.
    pub fn restore_prior(&mut self, name: &str, prior: Option<u16>) {
        match prior {
            Some(slot) => {
                self.by_name.insert(name.to_string(), slot);
            }
            None => {
                self.by_name.remove(name);
            }
        }
    }

    /// Associate a parameter binding with its positional frame slot.
    ///
    /// Parameter slots are reserved before local bindings are allocated. A
    /// duplicate parameter name deliberately replaces the earlier mapping:
    /// ordinary non-strict parameter instantiation exposes the last argument
    /// supplied for that name while retaining every positional argument slot.
    pub fn bind_parameter(&mut self, name: impl Into<String>, slot: u16) {
        debug_assert!(slot < self.param_count);
        let name = name.into();
        // Keep `param_names` index-aligned with positional slots: non-identifier
        // params never call this, so grow the vec (with gaps left as empty) up
        // to this slot before recording the name.
        if self.param_names.len() <= slot as usize {
            self.param_names.resize(slot as usize + 1, String::new());
        }
        self.param_names[slot as usize] = name.clone();
        self.by_name.insert(name, slot);
    }

    /// Look up an existing slot.
    pub fn get(&self, name: &str) -> Option<u16> {
        self.by_name.get(name).copied()
    }

    pub fn slot_count(&self) -> u16 {
        self.count
    }

    /// Re-tag an already-allocated slot with a declaration flavor. Used when a
    /// `let`/`const` declarator runs after the hoisting pre-pass interned the
    /// name as a plain `Var` slot. Idempotent for the same kind.
    pub fn set_kind(&mut self, slot: u16, kind: BindingKind) {
        let idx = slot as usize;
        if idx < self.kinds.len() {
            self.kinds[idx] = kind;
        }
    }

    /// Per-slot binding flavors, indexed by slot. The slice length equals
    /// [`slot_count`](Self::slot_count); the runtime walks it when building a
    /// frame to decide each cell's initial state (TDZ vs. `undefined` vs. the
    /// matching argument).
    pub fn kinds(&self) -> &[BindingKind] {
        &self.kinds
    }

    /// Source binding names and their stable frame slots.
    pub fn entries(&self) -> impl Iterator<Item = (&str, u16)> {
        self.by_name
            .iter()
            .map(|(name, slot)| (name.as_str(), *slot))
    }
}
