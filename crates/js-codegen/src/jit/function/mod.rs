//! Acyclic whole-function compilation. SSA values are indices into an
//! invocation-local array. A new result gets its own slot, so moves,
//! parameters, branch joins and inline returns need no JS value copies.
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
type Bank = [Value; LIMIT + FIRST];

#[derive(Clone, Copy)]
pub struct Site {
    pub ins: Instruction,
    pub target: Option<usize>,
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

type Helper = unsafe extern "C" fn(*mut c_void, *mut Bank, u32, u32, u32, u32) -> u32;
type Entry = unsafe extern "C" fn(*mut Bank, *mut c_void, Helper) -> u32;
struct Context<'a, H> {
    sites: &'a [Site],
    host: &'a mut H,
}

unsafe extern "C" fn helper<H: Host>(
    ctx: *mut c_void,
    bank: *mut Bank,
    id: u32,
    x: u32,
    y: u32,
    z: u32,
) -> u32 {
    // SAFETY: run supplies both live pointers and the matching monomorphized
    // callback. No bank or host reference is retained after this call.
    let ctx = unsafe { &mut *ctx.cast::<Context<'_, H>>() };
    let bank = unsafe { &mut *bank };
    let id = id as usize;
    let site = &ctx.sites[id];
    let a = &bank[x as usize];
    let result = match site.ins.op {
        Opcode::JumpIfFalse | Opcode::JumpIfTrue => return u32::from(a.to_boolean()),
        Opcode::JumpIfNullish => return u32::from(a.is_nullish()),
        Opcode::Not => Value::boolean(!a.to_boolean()),
        _ => match ctx
            .host
            .operation(site, id, a, &bank[y as usize], &bank[z as usize])
        {
            Some(v) => v,
            None => return 0,
        },
    };
    bank[FIRST + id] = result;
    1
}

pub struct Kernel {
    sites: Vec<Site>,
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
        let mut bank: Bank = std::array::from_fn(|_| Value::undefined());
        bank[1] = this.clone();
        for (dst, arg) in bank[2..FIRST].iter_mut().zip(args) {
            *dst = arg.clone();
        }
        let word = self.invoke(host, &mut bank);
        if word == 0 {
            return None;
        }
        Some(Completed {
            result: bank[(word & 255) as usize].clone(),
            pc: ((word >> 8) & 255) as usize,
            steps: u64::from(word >> 16),
        })
    }

    fn invoke<H: Host>(&self, host: &mut H, bank: &mut Bank) -> u32 {
        let mut ctx = Context {
            sites: &self.sites,
            host,
        };
        // SAFETY: the code is owned by self and uses the verified host ABI.
        // Each SSA index is either an input, zero (undefined), or FIRST+id
        // for a statically bounded site. Only numeric slots are written by
        // machine code. Rust handles all references and other variants.
        unsafe { (self.entry)(bank, (&mut ctx as *mut Context<'_, H>).cast(), helper::<H>) }
    }
}

// Reachability and lexical initialization are checked before generating
// code. Inline targets are suggestions from monomorphic call feedback.
// A live function identity check dominates every inlined body.
struct Body<'a> {
    func: &'a BytecodeFunction,
    ids: Vec<Option<usize>>,
    children: Vec<(usize, Body<'a>)>,
}
impl<'a> Body<'a> {
    fn plan(
        module: &'a BytecodeModule,
        index: usize,
        nested: bool,
        sites: &mut Vec<Site>,
        lookup: &impl Fn(u32) -> Option<usize>,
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
                    let target = lookup(pc as u32)?;
                    if target == index {
                        return None;
                    }
                    let child = Body::plan(module, target, true, sites, lookup)?;
                    sites[id].target = Some(target);
                    body.children.push((pc, child));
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
    let mut sites = Vec::new();
    let Some(plan) = Body::plan(module, index, false, &mut sites, &lookup) else {
        return Ok(None);
    };
    finish(&plan, sites).map(Some)
}

fn finish(plan: &Body<'_>, sites: Vec<Site>) -> Result<Kernel, String> {
    let isa = isa::optimized_host().map_err(|e| e.to_string())?;
    let ir = emit::lower(plan, isa.as_ref());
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
        sites,
        entry,
        _memory: memory,
    })
}
