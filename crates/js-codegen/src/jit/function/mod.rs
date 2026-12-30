//! Acyclic whole-function compilation with single-word SSA values.
mod word;
use word::{Spills, MISS, UNDEFINED};
mod emit;
mod inputs;
use super::*;
pub use inputs::CallInputs;
use js_bytecode::{local::BindingKind, BytecodeFunction, Instruction, Opcode};
use js_runtime::value::Value;
use std::ffi::c_void;

const LIMIT: usize = 80;
const PARAMS: usize = 6;
const FIRST: usize = 2 + PARAMS;
// input words and optional closed-expression outputs
const OUTPUTS: usize = 12;
type Bank = [u64; FIRST + OUTPUTS];

#[derive(Clone, Copy)]
pub struct Site {
    pub ins: Instruction,
    pub target: Option<usize>,
    /// A two-target guard returns a Boolean selecting the inlined body.
    pub alternate: Option<usize>,
    pub intrinsic: bool,
}

/// The host may read guarded data and stage stores. It must not run JS,
/// collect garbage or publish any stores before a successful return.
pub trait Host {
    fn operation(
        &mut self,
        site: &Site,
        id: usize,
        x: &Value,
        y: &Value,
        z: &Value,
    ) -> Option<Value>;
}

type Helper = unsafe extern "C" fn(*mut c_void, u32, u64, u64, u64) -> u64;
type Entry = unsafe extern "C" fn(*mut Bank, *mut c_void, Helper) -> u32;
struct Context<'a, H> {
    sites: &'a [Site],
    host: &'a mut H,
    spills: &'a mut Spills,
}
unsafe extern "C" fn helper<H: Host>(ctx: *mut c_void, id: u32, x: u64, y: u64, z: u64) -> u64 {
    // SAFETY: invoke keeps the host and spills live for the synchronous call.
    let ctx = unsafe { &mut *ctx.cast::<Context<'_, H>>() };
    let site = &ctx.sites[id as usize];
    let a = ctx.spills.unpack(x);
    let undefined = Value::undefined();
    // Most loads have a single input. The unused operands are emitted as
    // undefined, so they need no decoding or spill access.
    let result = match site.ins.op {
        Opcode::JumpIfFalse | Opcode::JumpIfTrue => return u64::from(a.to_boolean()),
        Opcode::Not => Value::boolean(!a.to_boolean()),
        Opcode::GetNamedProp | Opcode::GetGlobal | Opcode::LdaConst
        | Opcode::LdaUpvalue | Opcode::StaUpvalue | Opcode::Typeof => {
            let Some(v) = ctx.host.operation(site,id as usize,&a,&undefined,&undefined) else {
                return MISS;
            };
            v
        }
        _ => match ctx.host.operation(
            site,
            id as usize,
            &a,
            &ctx.spills.unpack(y),
            &ctx.spills.unpack(z),
        ) {
            Some(v) => v,
            None => return MISS,
        },
    };
    ctx.spills.pack(&result)
}

pub struct Kernel {
    sites: Vec<Site>,
    params: usize,
    uses_this: bool,
    entry: Entry,
    _memory: ExecutableMemory,
}

pub struct Completed {
    pub result: Value,
    pub pc: usize,
    pub steps: u64,
}

impl Kernel {
    pub fn size(&self) -> usize {
        self.sites.len()
    }
    pub fn run<H: Host>(&self, host: &mut H, this: &Value, args: &[Value]) -> Option<Completed> {
        let mut bank = [UNDEFINED; FIRST + OUTPUTS];
        let mut spills = Spills::new();
        if self.uses_this {
            bank[1] = spills.pack(this);
        }
        for (dst, arg) in bank[2..2 + self.params].iter_mut().zip(args) {
            *dst = spills.pack(arg);
        }
        let word = self.invoke(host, &mut bank, &mut spills);
        if word == 0 {
            return None;
        }
        Some(Completed {
            result: spills.unpack(bank[0]),
            pc: (word & 0xffff) as usize,
            steps: u64::from(word >> 16),
        })
    }
    #[inline]
    fn invoke<H: Host>(&self, host: &mut H, bank: &mut Bank, spills: &mut Spills) -> u32 {
        let mut ctx = Context {
            sites: &self.sites,
            host,
            spills,
        };
        // SAFETY: all input loads and the bounded output stores use fixed
        // offsets within bank. A miss leaves no observable VM writes.
        unsafe { (self.entry)(bank, (&mut ctx as *mut Context<'_, H>).cast(), helper::<H>) }
    }
}

// Reachability and lexical initialization are checked before generating
// code. Inline targets are suggestions from bounded call feedback.
// A live function identity check dominates every inlined body.
struct Body<'a> {
    func: &'a BytecodeFunction,
    ids: Vec<Option<usize>>,
    children: Vec<(usize, Body<'a>, Option<Body<'a>>)>,
}
impl<'a> Body<'a> {
    fn plan(
        module: &'a BytecodeModule,
        index: usize,
        nested: bool,
        sites: &mut Vec<Site>,
        lookup: &impl Fn(u32) -> Option<(usize, Option<usize>)>,
    ) -> Option<Self> {
        use Opcode::*;
        let f = module.functions.get(index.checked_sub(1)?)?;
        if f.code.is_empty()
            || f.code.len() > LIMIT
            || f.register_count > 32
            || f.locals.slot_count() > 24
            || !f.is_simple_params
            || f.arguments_object_slot.is_some()
            || f.is_async
            || f.is_generator
            || f.is_class_constructor
            || !f.eval_environments.is_empty()
            || !f.handlers.is_empty()
            || f.param_count as usize > PARAMS
        {
            return None;
        }
        let mut body = Self {
            func: f,
            ids: vec![None; f.code.len()],
            children: vec![],
        };
        let mut reachable = [false; LIMIT + 1];
        reachable[0] = true;
        let mut initial = [false; 24];
        let kind = |i: u16| {
            f.locals
                .kinds()
                .get(i as usize)
                .copied()
                .unwrap_or_default()
        };
        // FunctionName stays unavailable. A named expression that never
        // touches its self binding can use the same plan as an anonymous one.
        for s in 0..f.locals.slot_count() {
            initial[s as usize] = matches!(kind(s), BindingKind::Var | BindingKind::Parameter);
            if kind(s) == BindingKind::Parameter && s >= f.param_count {
                return None;
            }
        }
        let mut straight = true;
        let mut calls = 0;
        // A captured write may only coexist with reads of the very same
        // binding and local computations. No alias can observe a partial update.
        if let Some(write) = f.code.iter().find(|i| i.op == StaUpvalue) {
            if nested
                || f.code.iter().any(|i| match i.op {
                    StaUpvalue => i.a != write.a,
                    LdaUpvalue => i.b != write.a,
                    Call | CallMethod | GetGlobal | GetNamedProp | GetProp | SetProp
                    | SetPropStrict | SetNamedProp | SetNamedPropStrict => true,
                    _ => false,
                })
            {
                return None;
            }
        }
        for (pc, &ins) in f.code.iter().enumerate() {
            if !reachable[pc] {
                continue;
            }
            if sites.len() >= LIMIT {
                return None;
            }
            let id = sites.len();
            sites.push(Site {
                ins,
                intrinsic: false,
                target: None,
                alternate: None,
            });
            body.ids[pc] = Some(id);
            match ins.op {
                Return => continue,
                Jump | JumpIfFalse | JumpIfTrue | JumpIfNullish => {
                    let target = ins.a as usize;
                    if target <= pc || target >= f.code.len() {
                        return None;
                    }
                    reachable[target] = true;
                    straight = false;
                    if ins.op == Jump {
                        continue;
                    }
                }
                LdaThis if !f.is_arrow => (),
                LdaLocal if initial[ins.b as usize] => (),
                StaLocal if initial[ins.a as usize] && kind(ins.a) != BindingKind::Const => (),
                InitLocal
                    if straight
                        && !initial[ins.a as usize]
                        && matches!(kind(ins.a), BindingKind::Let | BindingKind::Const) =>
                {
                    initial[ins.a as usize] = true
                }
                LdaUpvalue | StaUpvalue => (),
                Call | CallMethod if !nested && calls < 3 => {
                    calls += 1;
                    // Native string methods have no bytecode call-cache entry.
                    // Use a producer hint and guard the actual callable, receiver
                    // and argument at runtime, including after rebinding.
                    let string_method = |get: &Instruction| {
                        get.op == GetNamedProp
                            && get.a == ins.b + 1
                            && matches!(module.constants.get(get.c).data(),
                                js_runtime::value::ValueData::String(s) if s.as_str() == "charCodeAt")
                    };
                    if ins.op == CallMethod
                        && ins.c == 1
                        && f.code[..pc].iter().rev().take(5).any(string_method)
                    {
                        sites[id].intrinsic = true;
                        reachable[pc + 1] = true;
                        continue;
                    }
                    let (target, alternate) = lookup(pc as u32)?;
                    if target == index || alternate == Some(index) {
                        return None;
                    }
                    // Both arms share the instruction and spill limit. Only
                    // the taken path contributes steps and logical calls.
                    let child = Body::plan(module, target, true, sites, lookup)?;
                    let other = match alternate {
                        Some(other) => Some(Body::plan(module, other, true, sites, lookup)?),
                        None => None,
                    };
                    sites[id].target = Some(target);
                    sites[id].alternate = alternate;
                    body.children.push((pc, child, other));
                }
                LdaUndefined | LdaNull | LdaTrue | LdaFalse | LdaConst | Mov | GetGlobal
                | GetNamedProp | GetProp | Neg | Pos | ToNumeric | Inc | Dec | Add | Sub | Mul
                | Div | BitAnd | BitOr | BitXor | BitNot | Shl | Shr | Ushr | Not | StrictEq
                | Eq | Lt | Le | Gt | Ge | Typeof => (),
                SetNamedProp | SetNamedPropStrict | SetProp | SetPropStrict if !nested => (),
                _ => return None,
            }
            reachable[pc + 1] = true;
        }
        (!reachable[f.code.len()]).then_some(body)
    }
}

/// Called only for a first-tier compiled module. Reuse the verifier's
/// register and local bounds without trusting profiling data as bytecode.
pub fn compile(
    module: &BytecodeModule,
    index: usize,
    lookup: impl Fn(u32) -> Option<usize>,
) -> Result<Option<Kernel>, String> {
    compile_with_feedback(module, index, |pc| Some((lookup(pc)?, None)))
}

pub fn compile_with_feedback(
    module: &BytecodeModule,
    index: usize,
    lookup: impl Fn(u32) -> Option<(usize, Option<usize>)>,
) -> Result<Option<Kernel>, String> {
    let mut sites = Vec::new();
    let Some(plan) = Body::plan(module, index, false, &mut sites, &lookup) else {
        return Ok(None);
    };
    finish(&plan, sites, Some(module)).map(Some)
}

fn finish(
    plan: &Body<'_>,
    sites: Vec<Site>,
    module: Option<&BytecodeModule>,
) -> Result<Kernel, String> {
    let isa = isa::optimized_host().map_err(|e| e.to_string())?;
    let ir = emit::lower(plan, isa.as_ref(), module);
    cranelift_codegen::verify_function(&ir, isa.as_ref()).map_err(|e| e.to_string())?;
    let mut memory = ExecutableMemory(Some(JITModule::new(JITBuilder::with_isa(
        isa,
        default_libcall_names(),
    ))));
    let jit = memory.0.as_mut().unwrap();
    let id = jit
        .declare_function("hot_function", Linkage::Local, &ir.signature)
        .map_err(|e| e.to_string())?;
    let mut context = jit.make_context();
    context.func = ir;
    jit.define_function(id, &mut context)
        .map_err(|e| e.to_string())?;
    jit.finalize_definitions().map_err(|e| e.to_string())?;
    // SAFETY: the verified function takes two pointers and the callback
    // pointer with the host calling convention and returns one u32.
    let entry = unsafe { std::mem::transmute::<*const u8, Entry>(jit.get_finalized_function(id)) };
    Ok(Kernel {
        params: plan.func.param_count as usize,
        uses_this: plan.func.code.iter().any(|i| i.op == Opcode::LdaThis),
        sites,
        entry,
        _memory: memory,
    })
}
