//! Native entry and helper ABI. Native code can access primitive
//! register fields until the next callback. Cells and heap objects stay opaque.

use js_runtime::value::{Value, ValueData};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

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
}

pub type Helper = unsafe extern "C" fn(*mut c_void, *mut Scratch, u32, u32, u32) -> u32;
pub type Entry = unsafe extern "C" fn(*mut c_void, *mut Scratch, Helper) -> u32;

/// An active VM frame. Implementations keep thrown values and fault details
/// rooted on the host until the entry returns.
pub trait Host {
    /// Return the entire initialized register file, exclusively accessible
    /// until the next host callback. Callbacks may move the backing storage.
    fn registers(&mut self) -> &mut [Value];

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

    /// Attempt a guarded load or store. A miss must have no JS side effects.
    fn try_property(&mut self, _pc: u32) -> bool {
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
    let regs = unsafe { (*context).registers() };
    scratch.register_count = u32::try_from(regs.len()).unwrap_or(u32::MAX);
    scratch.registers = regs.as_mut_ptr();
    // SAFETY: the caller guarantees a matching native entry. The two distinct
    // borrows stay live for the call, including synchronous helper calls.
    let status = unsafe { entry(context.cast(), scratch, helper::<H>) };
    scratch.registers = std::ptr::null_mut();
    scratch.register_count = 0;
    match status {
        0 => Status::Ok,
        1 => Status::Throw,
        3 => Status::Budget,
        5 => Status::Call,
        6 => Status::Poll,
        7 => Status::Control,
        8 => Status::Suspend,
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
            let regs = host.registers();
            if regs.len() < s.register_count as usize {
                return Status::Fault;
            }
            s.registers = regs.as_mut_ptr();
        }
        status
    }));
    result.unwrap_or(Status::Fault) as u32
}

fn dispatch<H: Host>(host: &mut H, s: &mut Scratch, request: u32, a: u32, b: u32) -> Status {
    if request == Request::NumericSlow as u32 {
        s.numeric_slow_paths = s.numeric_slow_paths.saturating_add(1);
        return host.execute(s.pc, &mut s.remaining);
    }
    if request == Request::Execute as u32 {
        return host.execute(s.pc, &mut s.remaining);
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
    if request == Request::LoadPair as u32 {
        // One callback, two separately charged bytecode operations.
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
