//! Native entry and helper ABI. Only the fixed-width scratch area is visible
//! to Cranelift. Values, binding cells and exceptions stay with the host.

use js_runtime::value::{Value, ValueData};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[repr(C)]
#[derive(Debug, Default)]
pub struct Scratch {
    pub remaining: u64,
    pub lhs: f64,
    pub rhs: f64,
    /// Enter at zero or at a verified continuation. On exit this names the
    /// last completed or failing instruction (or the fallthrough PC).
    pub pc: u32,
    pub predicate: u32,
    /// Register containing the return value, or UNDEFINED on fallthrough.
    pub result: u32,
    /// Number guards that delegated just this operation to the VM.
    pub numeric_slow_paths: u64,
}

pub const UNDEFINED: u32 = u32::MAX;

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Ok = 0,
    Throw = 1,
    Fault = 2,
    Budget = 3,
    /// Only returned by the operand probe. Retry this instruction in the VM.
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
    Numbers,
    WriteNumber,
    WriteBoolean,
    Truthy,
    Nullish,
    Property,
    Literal,
}

pub type Helper = unsafe extern "C" fn(*mut c_void, *mut Scratch, u32, u32, u32) -> u32;
pub type Entry = unsafe extern "C" fn(*mut c_void, *mut Scratch, Helper) -> u32;

/// An active VM frame. Implementations keep thrown values and fault details
/// rooted on the host until the entry returns.
pub trait Host {
    fn registers(&mut self) -> &mut [Value];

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
    // SAFETY: the caller guarantees a matching native entry. The two distinct
    // borrows stay live for the call, including synchronous helper calls.
    match unsafe { entry((host as *mut H).cast(), scratch, helper::<H>) } {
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
        if request == Request::Execute as u32 {
            return host.execute(s.pc, &mut s.remaining);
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
            n if n == Request::Numbers as u32 => {
                let (Some(lhs), Some(rhs)) = (number(&regs[a]), number(&regs[b])) else {
                    s.numeric_slow_paths = s.numeric_slow_paths.saturating_add(1);
                    return Status::NonNumeric;
                };
                s.lhs = lhs;
                s.rhs = rhs;
            }
            n if n == Request::WriteNumber as u32 => {
                // Keep compact exact integers, without turning -0 into +0.
                let i = s.lhs as i32;
                regs[a] = if f64::from(i).to_bits() == s.lhs.to_bits() {
                    Value::integer(i)
                } else {
                    Value::number(s.lhs)
                };
            }
            n if n == Request::WriteBoolean as u32 => regs[a] = Value::boolean(b != 0),
            n if n == Request::Truthy as u32 => s.predicate = u32::from(regs[a].to_boolean()),
            n if n == Request::Nullish as u32 => s.predicate = u32::from(regs[a].is_nullish()),
            _ => return Status::Fault,
        }
        Status::Ok
    }));
    result.unwrap_or(Status::Fault) as u32
}
