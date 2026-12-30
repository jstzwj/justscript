//! Native entry and helper ABI. Register and frame-local pointers are valid
//! only until the next callback. Shared bindings and heap objects stay opaque.

use js_runtime::value::{Cell, Value, ValueData};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

pub use js_bytecode::region::{LoopInputs, RegionInputs};

/// Avoid clearing the scalar snapshot on ordinary calls. Each
/// successful BeginRegion initializes the entire array before any CLIF load.
#[repr(transparent)]
#[derive(Debug)]
pub(crate) struct RegionValues(std::mem::MaybeUninit<[f64; crate::region::MAX_INPUTS]>);

impl Default for RegionValues {
    fn default() -> Self {
        Self(std::mem::MaybeUninit::uninit())
    }
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct Scratch {
    pub remaining: u64,
    /// Number guards that delegated just this operation to the VM.
    pub numeric_slow_paths: u64,
    /// Enter at zero or at a verified continuation. On exit this names the
    /// last completed or failing instruction (or the fallthrough PC).
    pub pc: u32,
    pub predicate: u32,
    /// Register containing the return value, or UNDEFINED on fallthrough.
    pub result: u32,
    pub(crate) register_count: u32,
    pub(crate) registers: *mut Value,
    pub(crate) inputs: LoopInputs,
    pub loop_iterations: u64,
    pub integer_branches: u64,
    pub field_updates: u64,
    pub element_adds: u64,
    pub field_adds: u64,
    pub elided_allocations: u64,
    // The snapshot is shared with v9 linked objects.
    pub(crate) region_values: RegionValues,
    /// A lossy hint only. The host checks the live target at this exact PC.
    pub hot_calls: u32,
    /// Successful transfers from a combined receiver, lookup and call.
    pub method_calls: u64,
    // Keep the v7-v9 prefix intact. Compact call hosts can provide zero slots.
    pub(crate) locals: *mut Cell,
    pub(crate) local_count: u32,
}

pub const UNDEFINED: u32 = u32::MAX;

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Ok = 0,
    Throw = 1,
    Fault = 2,
    Budget = 3,
    /// A fused local update missed. Run the individual instructions.
    NonNumeric = 4,
    /// The caller has charged a Call and published its PC. Dispatch the
    /// callee on the VM stack and re-enter this body at the following PC.
    Call = 5,
    /// A completed allocation requests an outer dispatch GC safe point.
    Poll = 6,
    /// Dispatch a charged FinallyEnd or AbruptJump outside machine code.
    Control = 7,
    /// Leave machine code before the VM moves or detaches the charged frame.
    Suspend = 8,
    /// A speculative numeric operation has not executed yet.
    Deopt = 9,
}

#[repr(u32)]
#[derive(Clone, Copy)]
pub(crate) enum Request {
    Execute,
    NumericSlow,
    Truthy,
    Property,
    Literal,
    LoadLocal,
    StoreLocal,
    Move,
    LoadPair,
    UpdateLocal,
    LocalBranch,
    FieldUpdate,
    ElementAdd,
    BeginLoop,
    EndLoop,
    InlineCall,
    InlineImport,
    FieldAdd,
    Projection,
    LoopStep,
    IndexedAdd,
    BeginRegion,
    EndRegion,
    LoadNamed,
    Trace,
    PrepareCall,
    HotCall,
    Indexed,
    InlinePair,
    BindPair,
    Method,
}

pub type Helper = unsafe extern "C" fn(*mut c_void, *mut Scratch, u32, u32, u32) -> u32;
pub type Entry = unsafe extern "C" fn(*mut c_void, *mut Scratch, Helper) -> u32;

/// An active VM frame. Implementations keep thrown values and fault details
/// rooted on the host until the entry returns.
pub trait Host {
    /// Complete an already charged call without leaving the caller's
    /// machine code. A miss must leave both the frame and budget intact.
    fn try_hot_call(&mut self, _pc: u32, _remaining: &mut u64) -> Status {
        Status::Call
    }

    /// The JIT supplies the verified operands so a hit does not need to
    /// decode the original bytecode or load a constant pool entry.
    fn try_receiver(&mut self, kind: u32, dst: usize, slot: usize) -> bool {
        kind == 1 && self.try_load_local(dst, slot)
    }
    fn try_named(&mut self, pc: u32, _src: usize, _dst: usize) -> bool {
        self.try_property(pc)
    }
    fn try_indexed(
        &mut self,
        pc: u32,
        _base: usize,
        _index: usize,
        _reg: usize,
        _store: bool,
    ) -> bool {
        self.try_property(pc)
    }

    fn prepare_call(&mut self, _pc: u32, _len: u32) -> bool {
        false
    }

    /// Run zero or more complete trips, leaving the header PC charged.
    fn trace(&mut self, _pc: u32, _remaining: &mut u64) -> Status {
        Status::Ok
    }

    fn numeric_miss(&mut self, _pc: u32) -> bool {
        false
    }

    /// Return the entire initialized register file, exclusively accessible
    /// until the next host callback. Callbacks may move the backing storage.
    fn registers(&mut self) -> &mut [Value];

    /// An optional view of the current activation. Generated code may copy
    /// live values only between disjoint registers and private inline cells.
    fn frame_slots(&mut self) -> (&mut [Value], &mut [Cell]) {
        (self.registers(), &mut [])
    }

    /// Only initialized, inline bindings may bypass ordinary dispatch.
    /// A refused access must leave registers and bindings untouched.
    fn try_load_local(&mut self, _dst: usize, _slot: usize) -> bool {
        false
    }

    fn try_store_local(&mut self, _slot: usize, _src: usize) -> bool {
        false
    }

    /// Update an initialized mutable i32 local and write the result to dst.
    /// A miss must have no effects, so the original sequence can run.
    fn try_update_local(&mut self, _dst: usize, _slot: usize, _increment: bool) -> bool {
        false
    }

    /// Execute two loads, an integer comparison or bitwise test and a branch. None leaves
    /// the frame untouched. A successful result says whether to jump.
    fn try_integer_branch(&mut self, _pc: u32) -> Option<bool> {
        None
    }

    /// Combine an integer update, a back edge and the next local comparison.
    /// None leaves the original update uncommitted.
    fn try_loop_step(&mut self, _pc: u32, _head: u32) -> Option<bool> {
        None
    }

    /// The ordinary step is already reserved. A guarded batch can debit
    /// additional complete iterations before entering the next body.
    fn loop_step_with_budget(&mut self, pc: u32, head: u32, _remaining: &mut u64) -> Option<bool> {
        self.try_loop_step(pc, head)
    }

    /// Optional batch after a successful integer header with a separate update.
    fn fold_header(&mut self, _back: u32, _head: u32, _remaining: &mut u64) {}

    /// A non-empty, side-effect-free reduction ending at the charged Jump.
    fn loop_inputs(&mut self, _pc: u32) -> Option<LoopInputs> {
        None
    }

    /// Install results into the previously guarded, mutable, unshared locals.
    fn finish_loop(&mut self, _pc: u32, _stop: i32, _value: f64) -> bool {
        false
    }

    /// Reserve a side-effect-free run, charging the complete trips including
    /// any inlined calls. Declining must leave both budget and VM untouched.
    fn begin_region(&mut self, _id: u32, _pc: u32, _remaining: &mut u64) -> Option<RegionInputs> {
        None
    }

    fn end_region(&mut self, _id: u32, _stop: i32, _value: f64) -> bool {
        false
    }

    /// Select the live target once for two inlined numeric bodies.
    /// The first flag selects the second arm. The second requests a GC
    /// poll after native code publishes the return value.
    fn try_inline_pair(&mut self, _pc: u32, _arms: [(u32, u32); 2]) -> Option<(bool, bool)> {
        None
    }

    /// Guard the live callable against the body inlined by the compiler.
    /// The generated code has already checked numeric inputs and arity.
    fn try_import(&mut self, _pc: u32, _slot: u32) -> bool {
        false
    }

    fn try_inline(&mut self, _pc: u32, _index: u32, _steps: u32) -> bool {
        false
    }

    /// Attempt a guarded load or store. A miss must have no JS side effects.
    fn try_property(&mut self, _pc: u32) -> bool {
        false
    }

    /// Attempt a guarded four-op property update without effects on refusal.
    fn try_update_field(&mut self, _pc: u32) -> bool {
        false
    }

    fn project(&mut self, _pc: u32) -> bool {
        false
    }

    fn try_element_add(&mut self, _pc: u32) -> bool {
        false
    }

    /// A bitwise index calculation followed by the same guarded addition.
    fn try_indexed_add(&mut self, _pc: u32) -> bool {
        false
    }

    /// Check for a GC safe point once a newly allocated value is rooted.
    fn poll_after_allocation(&mut self, _count: u32) -> bool {
        false
    }

    /// Execute one non-control-flow instruction. The budget already includes
    /// this instruction. Synchronize any nested JS calls through `remaining`.
    fn execute(&mut self, pc: u32, remaining: &mut u64) -> Status;
}

/// Invoke code generated for this exact module, function, and host target.
///
/// # Safety
/// `entry` must be live and obey this ABI. The host must own the corresponding
/// initialized, rooted VM frame for the entire call. No unwinding across C.
pub unsafe fn invoke<H: Host>(entry: Entry, host: &mut H, scratch: &mut Scratch) -> Status {
    // Derive the slice from the same pointer used for subsequent callbacks,
    // even for a host with inline register storage. The native entry checks
    // its length against the verified function before any register access.
    let context = std::ptr::from_mut(host);
    // SAFETY: context is the live, exclusively borrowed host.
    let (regs, locals) = unsafe { (*context).frame_slots() };
    scratch.locals = locals.as_mut_ptr();
    scratch.local_count = u32::try_from(locals.len()).unwrap_or(u32::MAX);
    scratch.register_count = u32::try_from(regs.len()).unwrap_or(u32::MAX);
    scratch.registers = regs.as_mut_ptr();
    // SAFETY: the caller guarantees a matching native entry. The two distinct
    // borrows stay live for the call, including synchronous helper calls.
    let status = unsafe { entry(context.cast(), scratch, helper::<H>) };
    scratch.registers = std::ptr::null_mut();
    scratch.register_count = 0;
    scratch.locals = std::ptr::null_mut();
    scratch.local_count = 0;
    match status {
        0 => Status::Ok,
        1 => Status::Throw,
        3 => Status::Budget,
        5 => Status::Call,
        6 => Status::Poll,
        7 => Status::Control,
        8 => Status::Suspend,
        9 => Status::Deopt,
        _ => Status::Fault,
    }
}

pub(crate) fn number(v: &Value) -> Option<f64> {
    match v.data() {
        ValueData::Integer(i) => Some(f64::from(*i)),
        ValueData::Number(n) => Some(*n),
        _ => None,
    }
}

unsafe extern "C" fn helper<H: Host>(
    context: *mut c_void,
    scratch: *mut Scratch,
    request: u32,
    a: u32,
    b: u32,
) -> u32 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: invoke retains the two exclusive borrows and generated IR
        // never holds a reference into the VM across a callback.
        let (host, s) = unsafe { (&mut *context.cast::<H>(), &mut *scratch) };
        let status = dispatch(host, s, request, a, b);
        if matches!(status, Status::Ok | Status::NonNumeric) {
            // Reentry may have relocated the frame or replaced its storage.
            // Never reuse a pointer derived before the host borrow.
            let (regs, locals) = host.frame_slots();
            s.locals = locals.as_mut_ptr();
            s.local_count = u32::try_from(locals.len()).unwrap_or(u32::MAX);
            if regs.len() < s.register_count as usize {
                return Status::Fault;
            }
            s.registers = regs.as_mut_ptr();
        }
        status
    }));
    result.unwrap_or(Status::Fault) as u32
}

// The receiver load has been charged by the native block. Advance once
// per following bytecode, including the call on a cold or missed target.
#[inline]
fn advance(s: &mut Scratch) -> bool {
    s.pc += 1;
    if s.remaining == 0 {
        return false;
    }
    s.remaining -= 1;
    true
}

// The low two bits select this/local/upvalue. The high half contains
// the argument slot when present.
pub(crate) const THROUGH_FIELD: u32 = 4;
pub(crate) const LOCAL_ARG: u32 = 8;

/// Load a receiver, optionally follow one field, then load the method
/// before its argument. No borrow spans a getter or a call.
fn method<H: Host>(host: &mut H, s: &mut Scratch, a: u32, b: u32) -> Status {
    let base = (a & 0xffff) as usize;
    if !host.try_receiver(b & 3, base, (a >> 16) as usize) {
        let status = host.execute(s.pc, &mut s.remaining);
        if status != Status::Ok {
            return status;
        }
    }
    let first = if b & THROUGH_FIELD != 0 {
        base
    } else {
        base + 1
    };
    for dst in first..=base + 1 {
        if !advance(s) {
            return Status::Budget;
        }
        if !host.try_named(s.pc, base, dst) {
            let status = host.execute(s.pc, &mut s.remaining);
            if status != Status::Ok {
                return status;
            }
        }
    }
    if b & LOCAL_ARG != 0 {
        if !advance(s) {
            return Status::Budget;
        }
        if !host.try_load_local(base + 2, (b >> 16) as usize) {
            let status = host.execute(s.pc, &mut s.remaining);
            if status != Status::Ok {
                return status;
            }
        }
    }
    if !advance(s) {
        return Status::Budget;
    }
    if s.hot_calls & 1u32.rotate_left(s.pc) == 0 {
        return Status::Call;
    }
    let status = host.try_hot_call(s.pc, &mut s.remaining);
    if matches!(status, Status::Ok | Status::Poll) {
        s.method_calls += 1;
    }
    status
}

fn dispatch<H: Host>(host: &mut H, s: &mut Scratch, request: u32, a: u32, b: u32) -> Status {
    if request == Request::NumericSlow as u32 {
        if host.numeric_miss(s.pc) {
            // Generated code charged this PC. Replay it once in the interpreter.
            s.remaining += 1;
            return Status::Deopt;
        }
        s.numeric_slow_paths = s.numeric_slow_paths.saturating_add(1);
        return host.execute(s.pc, &mut s.remaining);
    }
    if request == Request::Execute as u32 {
        return host.execute(s.pc, &mut s.remaining);
    }
    if request == Request::Projection as u32 {
        if s.remaining < u64::from(a - 1) || !host.project(s.pc) {
            return Status::NonNumeric;
        }
        s.remaining -= u64::from(a - 1);
        s.pc += a - 1;
        s.elided_allocations += 1;
        return Status::Ok;
    }
    if request == Request::IndexedAdd as u32 {
        if s.remaining < 5 || !host.try_indexed_add(s.pc) {
            return Status::NonNumeric;
        }
        s.remaining -= 5;
        s.pc += 5;
        s.element_adds += 1;
        return Status::Ok;
    }
    if request == Request::ElementAdd as u32 || request == Request::FieldAdd as u32 {
        if s.remaining < 2 || !host.try_element_add(s.pc) {
            return Status::NonNumeric;
        }
        s.remaining -= 2;
        s.pc += 2;
        if request == Request::ElementAdd as u32 {
            s.element_adds += 1;
        } else {
            s.field_adds += 1;
        }
        return Status::Ok;
    }
    if request == Request::FieldUpdate as u32 {
        if s.remaining < 3 || !host.try_update_field(s.pc) {
            return Status::NonNumeric;
        }
        s.remaining -= 3;
        s.pc += 3;
        s.field_updates += 1;
        return Status::Ok;
    }
    if request == Request::LoopStep as u32 {
        // The first load is charged. Keep the ordinary PC-by-PC path
        // whenever the budget could expire inside this sequence.
        if s.remaining < 8 {
            return Status::NonNumeric;
        }
        let mut remaining = s.remaining - 8;
        let Some(jump) = host.loop_step_with_budget(s.pc, a, &mut remaining) else {
            return Status::NonNumeric;
        };
        s.remaining = remaining;
        s.pc = a + 3;
        s.predicate = u32::from(jump);
        s.integer_branches += 1;
        return Status::Ok;
    }
    if request == Request::LocalBranch as u32 {
        if s.remaining < 3 {
            return Status::NonNumeric;
        }
        let Some(jump) = host.try_integer_branch(s.pc) else {
            return Status::NonNumeric;
        };
        s.remaining -= 3;
        if a != 0 && !jump {
            host.fold_header(a - 1, s.pc, &mut s.remaining);
        }
        s.pc += 3;
        s.predicate = u32::from(jump);
        s.integer_branches += 1;
        return Status::Ok;
    }
    if request == Request::HotCall as u32 {
        return host.try_hot_call(s.pc, &mut s.remaining);
    }
    if request == Request::PrepareCall as u32 {
        // The first input load has already been charged.
        let extra = u64::from(a.saturating_sub(1));
        if s.remaining < extra || !host.prepare_call(s.pc, a) {
            return Status::NonNumeric;
        }
        s.remaining -= extra;
        return Status::Ok;
    }
    if request == Request::Trace as u32 {
        let status = host.trace(s.pc, &mut s.remaining);
        if status == Status::Deopt {
            // The interpreter will charge the unexecuted header again.
            s.remaining += 1;
        }
        return status;
    }
    if request == Request::BeginRegion as u32 {
        let Some(inputs) = host.begin_region(a, s.pc, &mut s.remaining) else {
            return Status::NonNumeric;
        };
        s.inputs = inputs.bounds;
        s.region_values.0.write(inputs.values);
        return Status::Ok;
    }
    if request == Request::EndRegion as u32 {
        return if host.end_region(a, s.inputs.stop, s.inputs.accumulator) {
            Status::Ok
        } else {
            Status::Fault
        };
    }
    if request == Request::BeginLoop as u32 {
        let Some(mut input) = host.loop_inputs(s.pc) else {
            return Status::NonNumeric;
        };
        let mut trips = u64::from(input.start.abs_diff(input.stop));
        let cost = trips * u64::from(b);
        // Always rerun the final four-instruction condition so its register
        // writes and fallthrough PC are exactly those of ordinary execution.
        if trips == 0 || (input.start < input.stop) != (a != 0) || cost + 4 > s.remaining {
            return Status::NonNumeric;
        }
        // Leave the final extended trip to write the third temporary.
        if b as usize != js_bytecode::fusion::REDUCTION_LEN {
            if trips <= 1 {
                return Status::NonNumeric;
            }
            input.stop += if a != 0 { -1 } else { 1 };
            trips -= 1;
        }
        s.inputs = input;
        s.remaining -= trips * u64::from(b);
        s.loop_iterations += trips;
        return Status::Ok;
    }
    if request == Request::EndLoop as u32 {
        return if host.finish_loop(s.pc, s.inputs.stop, s.inputs.accumulator) {
            Status::Ok
        } else {
            Status::Fault
        };
    }
    if request == Request::InlinePair as u32 {
        let arms = [a, b].map(|v| (v >> 8, v & 255));
        if s.remaining < u64::from(arms[0].1.max(arms[1].1)) {
            return Status::NonNumeric;
        }
        let Some((second, poll)) = host.try_inline_pair(s.pc, arms) else {
            return Status::NonNumeric;
        };
        s.remaining -= u64::from(arms[usize::from(second)].1);
        s.predicate = u32::from(second) | (u32::from(poll) << 1);
        return Status::Ok;
    }
    if request == Request::InlineCall as u32 || request == Request::InlineImport as u32 {
        if s.remaining < u64::from(b) {
            return Status::NonNumeric;
        }
        let accept = if request == Request::InlineImport as u32 {
            host.try_import(s.pc, a)
        } else {
            host.try_inline(s.pc, a, b)
        };
        if !accept {
            return Status::NonNumeric;
        }
        s.remaining -= u64::from(b);
        return Status::Ok;
    }
    if request == Request::UpdateLocal as u32 {
        // The caller already charged LdaLocal. A short budget takes the
        // original path so it still stops at precisely the failing PC.
        if s.remaining < 3
            || !host.try_update_local(a as usize, (b & 0xffff) as usize, b >> 16 != 0)
        {
            return Status::NonNumeric;
        }
        s.remaining -= 3;
        s.pc += 3;
        return Status::Ok;
    }
    if request == Request::Indexed as u32 {
        if host.try_indexed(
            s.pc,
            (a & 0xffff) as usize,
            (a >> 16) as usize,
            (b & 0xffff) as usize,
            b >> 16 != 0,
        ) {
            return Status::Ok;
        }
        return host.execute(s.pc, &mut s.remaining);
    }
    if request == Request::Method as u32 {
        return method(host, s, a, b);
    }
    if request == Request::LoadNamed as u32 {
        if !host.try_receiver(b & 0xffff, (a & 0xffff) as usize, (a >> 16) as usize) {
            let status = host.execute(s.pc, &mut s.remaining);
            if status != Status::Ok {
                return status;
            }
        }
        s.pc += 1;
        if s.remaining == 0 {
            return Status::Budget;
        }
        s.remaining -= 1;
        return if host.try_named(s.pc, (a & 0xffff) as usize, (b >> 16) as usize) {
            Status::Ok
        } else {
            host.execute(s.pc, &mut s.remaining)
        };
    }
    if request == Request::LoadPair as u32 || request == Request::BindPair as u32 {
        // The binding may throw. Charge each load only after the previous
        // operation has succeeded, preserving the precise failing PC.
        if request == Request::BindPair as u32 {
            let status = host.execute(s.pc, &mut s.remaining);
            if status != Status::Ok {
                return status;
            }
            s.pc += 1;
            if s.remaining == 0 {
                return Status::Budget;
            }
            s.remaining -= 1;
        }
        // Each operand packs a destination (low half) and local (high).
        let load = |host: &mut H, s: &mut Scratch, pair: u32| {
            if host.try_load_local((pair & 0xffff) as usize, (pair >> 16) as usize) {
                Status::Ok
            } else {
                host.execute(s.pc, &mut s.remaining)
            }
        };
        let first = load(host, s, a);
        if first != Status::Ok {
            return first;
        }
        s.pc += 1;
        if s.remaining == 0 {
            return Status::Budget;
        }
        s.remaining -= 1;
        return load(host, s, b);
    }
    if request == Request::LoadLocal as u32 || request == Request::StoreLocal as u32 {
        let done = if request == Request::LoadLocal as u32 {
            host.try_load_local(a as usize, b as usize)
        } else {
            host.try_store_local(a as usize, b as usize)
        };
        return if done {
            Status::Ok
        } else {
            host.execute(s.pc, &mut s.remaining)
        };
    }
    if request == Request::Property as u32 {
        if host.try_property(s.pc) {
            return Status::Ok;
        }
        return host.execute(s.pc, &mut s.remaining);
    }
    if request == Request::Literal as u32 {
        // CLIF charged the first PC. Publish and charge each subsequent
        // PC before effects, including the PC that exhausts the budget.
        for offset in 0..a {
            if offset != 0 {
                s.pc += 1;
                if s.remaining == 0 {
                    return Status::Budget;
                }
                s.remaining -= 1;
            }
            let status = host.execute(s.pc, &mut s.remaining);
            if status != Status::Ok {
                return status;
            }
        }
        if b != 0 && host.poll_after_allocation(b) {
            return Status::Poll;
        }
        return Status::Ok;
    }
    let regs = host.registers();
    let a = a as usize;
    let b = b as usize;
    match request {
        n if n == Request::Move as u32 => regs[a] = regs[b].clone(),
        n if n == Request::Truthy as u32 => s.predicate = u32::from(regs[a].to_boolean()),
        _ => return Status::Fault,
    }
    Status::Ok
}
