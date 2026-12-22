//! Lazily compiled numeric control flow. A trace owns only code and indices.
//! Live arrays are borrowed solely during one callback-free machine-code call.
mod emit;
use super::*;
use crate::trace::{ARRAYS, SLOTS, TEMPS};
use js_bytecode::{Instruction, Opcode};
use js_runtime::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Local(u16),
    Upvalue(u16),
}

#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub source: Source,
    pub written: bool,
    pub array: Option<usize>,
}

pub struct Plan {
    bindings: Vec<Binding>,
    temps: Vec<u16>,
    arrays: usize,
    code: Vec<Op>,
}

struct Op {
    ins: Instruction,
    slot: usize,
    constant: f64,
}

pub const NUMBER: u32 = 1;
pub const BOOLEAN: u32 = 2;
pub const ARRAY: u32 = 3;
pub const GUARD: u32 = 1;
pub const WIDEN: u32 = 2;

#[derive(Default)]
#[repr(C)]
pub struct State {
    pub remaining: u64,
    pub trips: u64,
    pub locals: [f64; SLOTS],
    pub values: [f64; TEMPS],
    pub kinds: [u32; TEMPS],
}

#[repr(C)]
struct Dense {
    ptr: *mut Value,
    len: usize,
}

type Entry = unsafe extern "C" fn(*mut State, *const Dense) -> u32;
pub struct Kernel {
    entry: Entry,
    arrays: usize,
    _memory: ExecutableMemory,
}

impl Kernel {
    pub fn run(&self, state: &mut State, arrays: &mut [&mut [Value]]) -> u32 {
        assert_eq!(arrays.len(), self.arrays);
        let mut dense = [const {
            Dense {
                ptr: std::ptr::null_mut(),
                len: 0,
            }
        }; ARRAYS];
        for (data, slice) in dense.iter_mut().zip(arrays) {
            data.ptr = slice.as_mut_ptr();
            data.len = slice.len();
        }
        // SAFETY: all slice borrows stay exclusive and live until return.
        // Every address is checked against its matching length. Generated
        // stores only replace numeric Values, and no callback is possible.
        unsafe { (self.entry)(state, dense.as_ptr()) }
    }
}

impl Plan {
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }
    pub fn temps(&self) -> &[u16] {
        &self.temps
    }
    pub fn len_in_steps(&self) -> usize {
        self.code.len()
    }
    pub fn new(module: &BytecodeModule, index: usize, head: usize) -> Option<Self> {
        use Opcode::*;
        let func = if index == 0 {
            &module.main
        } else {
            module.functions.get(index - 1)?
        };
        if head >= func.code.len() || !crate::trace::candidate(&func.code, head) {
            return None;
        }
        let body = &func.code[head..func.code[head + 3].a as usize];
        let mut plan = Plan {
            bindings: vec![],
            temps: vec![],
            arrays: 0,
            code: vec![],
        };
        // Translate bytecode operands to compact SSA indices. Dynamic checks
        // below also verify the actual reaching receiver at control-flow joins.
        for (pc, mut ins) in body.iter().copied().enumerate() {
            let mut slot = 0;
            let mut constant = 0.;
            let temp = |r: &mut u16, temps: &mut Vec<u16>| -> Option<()> {
                let i = temps.iter().position(|v| v == r).unwrap_or_else(|| {
                    temps.push(*r);
                    temps.len() - 1
                });
                *r = i as u16;
                (i < TEMPS).then_some(())
            };
            match ins.op {
                Jump | JumpIfTrue | JumpIfFalse => {
                    ins.a -= head as u16;
                    if ins.op != Jump {
                        temp(&mut ins.b, &mut plan.temps)?
                    }
                }
                LdaConst => {
                    constant = crate::abi::number(module.constants.get(ins.b))?;
                    temp(&mut ins.a, &mut plan.temps)?;
                }
                LdaLocal | LdaUpvalue | StaLocal => {
                    let src = match ins.op {
                        LdaUpvalue => Source::Upvalue(ins.b),
                        StaLocal => Source::Local(ins.a),
                        _ => Source::Local(ins.b),
                    };
                    slot = plan
                        .bindings
                        .iter()
                        .position(|v| v.source == src)
                        .unwrap_or_else(|| {
                            plan.bindings.push(Binding {
                                source: src,
                                written: false,
                                array: None,
                            });
                            plan.bindings.len() - 1
                        });
                    if slot >= SLOTS {
                        return None;
                    }
                    plan.bindings[slot].written |= ins.op == StaLocal;
                    temp(
                        if ins.op == StaLocal {
                            &mut ins.b
                        } else {
                            &mut ins.a
                        },
                        &mut plan.temps,
                    )?;
                }
                _ => {
                    if matches!(ins.op, GetProp | SetProp | SetPropStrict) {
                        let base = if ins.op == GetProp { ins.b } else { ins.a };
                        let prev = body[..pc]
                            .iter()
                            .rposition(|i| matches!(i.op, LdaLocal | LdaUpvalue) && i.a == base)?;
                        let binding = &mut plan.bindings[plan.code[prev].slot];
                        let array = *binding.array.get_or_insert_with(|| {
                            plan.arrays += 1;
                            plan.arrays - 1
                        });
                        if array >= ARRAYS {
                            return None;
                        }
                        slot = array;
                    }
                    temp(&mut ins.a, &mut plan.temps)?;
                    temp(&mut ins.b, &mut plan.temps)?;
                    if !matches!(ins.op, Pos | Neg | Inc | Dec | ToNumeric | Mov | BitNot) {
                        temp(&mut ins.c, &mut plan.temps)?
                    }
                }
            }
            plan.code.push(Op {
                ins,
                slot,
                constant,
            });
        }
        if plan.bindings.iter().any(|v| v.array.is_some() && v.written) {
            return None;
        }
        Some(plan)
    }

    pub fn compile(&self, int_mask: u16) -> Result<Kernel, String> {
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
            _memory: memory,
        })
    }
}
