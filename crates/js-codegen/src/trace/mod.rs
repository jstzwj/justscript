//! Numeric loop plans, state and code generation for JIT and linked AOT.
//! No live JS value is held after returning from the synchronous kernel.
mod emit;
#[cfg(feature = "jit")]
use crate::{isa, jit::ExecutableMemory};
#[cfg(feature = "jit")]
use cranelift_jit::{JITBuilder, JITModule};
#[cfg(feature = "jit")]
use cranelift_module::{default_libcall_names, Linkage, Module};
use js_bytecode::{BytecodeModule, Instruction, Opcode};
use js_runtime::value::Value;

pub use js_bytecode::trace::{
    exit_test, Binding, Source, State, ARRAY, ARRAYS, BOOLEAN, GUARD, INDEX_KEY, NUMBER, SLOTS,
    TEMPS, WIDEN,
};

/// Only verified, unmodified plans can be compiled to a native kernel.
pub struct Plan(js_bytecode::trace::Plan);

impl std::ops::Deref for Plan {
    type Target = js_bytecode::trace::Plan;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A closed argument expression in a loop. Stop before the effectful call,
/// and require every input register to be defined inside this range. Small
/// indexed loads are common even when the surrounding function cannot inline.
pub fn call_inputs(code: &[Instruction]) -> Option<usize> {
    use Opcode::*;
    let mut defined = 0u64;
    let mut loads = 0;
    let mut indexed = false;
    for (n, ins) in code.iter().take(13).enumerate() {
        let live = |r: u16| r < 64 && (defined >> r) & 1 == 1;
        match ins.op {
            LdaLocal | LdaUpvalue | LdaConst if loads < 6 => loads += 1,
            GetProp | Add | Sub | Mul | BitAnd | BitOr | BitXor | Shl | Shr | Ushr
                if live(ins.b) && live(ins.c) =>
            {
                indexed |= ins.op == GetProp
            }
            Call | CallMethod if indexed => return Some(n),
            _ => return None,
        }
        if ins.a >= 64 {
            return None;
        }
        defined |= 1 << ins.a;
    }
    None
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Dense {
    ptr: *mut Value,
    len: usize,
}

type Entry = unsafe extern "C" fn(*mut State, *const Dense) -> u32;
pub struct Kernel {
    entry: Entry,
    arrays: usize,
    #[cfg(feature = "jit")]
    _memory: Option<ExecutableMemory>,
}

impl Kernel {
    pub fn run(&self, state: &mut State, arrays: &mut [&mut [Value]]) -> u32 {
        assert_eq!(arrays.len(), self.arrays);
        self.run_mapped(state, arrays, &std::array::from_fn(|i| i))
    }

    /// Each distinct backing store has one exclusive borrow. Multiple
    /// read-only slots may refer to the same descriptor.
    pub fn run_mapped(
        &self,
        state: &mut State,
        arrays: &mut [&mut [Value]],
        slots: &[usize; ARRAYS],
    ) -> u32 {
        let mut dense = [const {
            Dense {
                ptr: std::ptr::null_mut(),
                len: 0,
            }
        }; ARRAYS];
        for (data, slice) in dense.iter_mut().zip(arrays.iter_mut()) {
            data.ptr = slice.as_mut_ptr();
            data.len = slice.len();
        }
        let mut mapped = dense;
        for i in 0..self.arrays {
            assert!(slots[i] < arrays.len());
            mapped[i] = dense[slots[i]];
        }
        // SAFETY: all slice borrows stay exclusive and live until return.
        // Every address is checked against its matching length. Generated
        // stores only replace numeric Values, and no callback is possible.
        unsafe { (self.entry)(state, mapped.as_ptr()) }
    }
}

impl Plan {
    pub fn new(module: &BytecodeModule, index: usize, head: usize) -> Option<Self> {
        js_bytecode::trace::Plan::new(module, index, head).map(Self)
    }

    #[cfg(feature = "jit")]
    pub fn compile(&self, int_mask: u32) -> Result<Kernel, String> {
        let isa = isa::optimized_host().map_err(|e| e.to_string())?;
        let ir = emit::lower(self, int_mask, isa.as_ref());
        cranelift_codegen::verify_function(&ir, isa.as_ref()).map_err(|e| e.to_string())?;
        let mut memory = ExecutableMemory(Some(JITModule::new(JITBuilder::with_isa(
            isa,
            default_libcall_names(),
        ))));
        let jit = memory.0.as_mut().unwrap();
        let id = jit
            .declare_function("numeric_cfg", Linkage::Local, &ir.signature)
            .map_err(|e| e.to_string())?;
        let mut ctx = jit.make_context();
        ctx.func = ir;
        jit.define_function(id, &mut ctx)
            .map_err(|e| e.to_string())?;
        jit.finalize_definitions().map_err(|e| e.to_string())?;
        // SAFETY: verified host ABI with two pointers and an i32 return.
        let entry =
            unsafe { std::mem::transmute::<*const u8, Entry>(jit.get_finalized_function(id)) };
        Ok(Kernel {
            entry,
            arrays: self.arrays,
            _memory: Some(memory),
        })
    }
}

/// Object data written by the AOT compiler. Each pointer has the same
/// signature as the JIT kernel. The VM checks the slot and bytecode header.
#[repr(C)]
pub struct LinkedTrace {
    pub slot: u32,
    pub head: u32,
    entry: Entry,
}

impl LinkedTrace {
    /// # Safety
    /// This descriptor must have been linked with the same plan, layout and
    /// target ABI. Its entry must remain executable for the kernel lifetime.
    pub unsafe fn bind(&self, plan: &Plan) -> Kernel {
        Kernel {
            entry: self.entry,
            arrays: plan.arrays,
            #[cfg(feature = "jit")]
            _memory: None,
        }
    }
}

#[cfg(feature = "aot")]
pub(crate) fn lower(
    plan: &Plan,
    isa: &dyn cranelift_codegen::isa::TargetIsa,
) -> cranelift_codegen::ir::Function {
    // LinkedLoop validates the induction slot before every entry. All
    // remaining locals use the full Number representation without feedback.
    emit::lower(plan, 1, isa)
}
