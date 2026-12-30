//! Guard long scalar reductions with invariant object and callable inputs.
//! Resolve both paths without invoking JS. A successful proof describes
//! only arithmetic on numbers, a counted index and at most two local sums.
//! Keep the last trip in ordinary execution for all temporary effects.
use super::*;
use js_bytecode::{fusion, Instruction};
use js_runtime::value::Cell;
use smallvec::SmallVec;
mod capture;
mod construct;
use capture::Capture;

const NONE: u16 = u16::MAX;
const MAX_NODES: usize = 12;

pub(super) struct Plan {
    head: usize,
    back: usize,
    index: u16,
    sums: [u16; 2],
    temporary: u16,
}

impl Plan {
    pub(super) fn new(code: &[Instruction], head: usize) -> Option<Self> {
        use Opcode::*;
        if !(12..=56).contains(&code.len())
            || !fusion::local_branch(code)
            || code[3].op != JumpIfFalse
            || code[3].a as usize != head + code.len()
        {
            return None;
        }
        let tail = code.len() - 5;
        let index = code[0].b;
        let upper = if code[1].op == LdaLocal {
            code[1].b
        } else {
            NONE
        };
        if code[tail].b != index
            || index == upper
            || code[tail + 4].op != Jump
            || code[tail + 4].a as usize != head
            || !matches!(
                (fusion::local_update(&code[tail..]), code[2].op),
                (Some(true), Lt | Le) | (Some(false), Gt | Ge)
            )
        {
            return None;
        }
        let mut temporary = NONE;
        let mut sums = [NONE; 2];
        let mut interesting = false;
        for i in &code[4..tail] {
            match i.op {
                StaLocal if i.a != index && i.a != upper && i.a != NONE => {
                    if !sums.contains(&i.a) {
                        *sums.iter_mut().find(|x| **x == NONE)? = i.a;
                    }
                }
                RenewLocal
                    if temporary == NONE
                        && i.a != index
                        && i.a != upper
                        && i.a != NONE
                        && matches!(i.b, 1 | 2) =>
                {
                    temporary = i.a
                }
                InitLocal if i.a == temporary && temporary != NONE => (),
                Call | CallMethod | New | NewRegex | GetNamedProp | JumpIfTrue | JumpIfFalse => {
                    interesting = true
                }
                LdaLocal | LdaConst | LdaUpvalue | GetGlobal | Jump | BitAnd | Mov | Add | Sub
                | Mul | Div => (),
                _ => return None,
            }
        }
        if !interesting || sums[0] == NONE || (temporary != NONE && sums.contains(&temporary)) {
            return None;
        }
        Some(Self {
            head,
            back: head + code.len() - 1,
            index,
            sums,
            temporary,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Term {
    Index,
    Sum,
    Total,
    Captured,
    Constant(f64),
    Node(u8),
}

#[derive(Clone)]
enum Symbol {
    Defined(Term),
    Reference(Value),
    String(JsString),
    RegExp(u16),
    TestMethod,
    Boolean(bool),
    Fresh,
    Predicate(i32),
    Unknown,
}

impl Symbol {
    fn numeric(&self) -> Option<Term> {
        match self {
            Self::Defined(x) => Some(*x),
            _ => None,
        }
    }
    // Only arithmetic may coerce a Boolean into a number. In particular a
    // Boolean written directly to a binding must not become 0 or 1.
    fn arithmetic_operand(&self) -> Option<Term> {
        if let Self::Boolean(b) = self {
            return Some(Term::Constant(u8::from(*b) as f64));
        }
        self.numeric()
    }

    fn value(v: Value) -> Option<Self> {
        match v.data() {
            ValueData::Integer(x) => Some(Self::Defined(Term::Constant(f64::from(*x)))),
            ValueData::Number(x) => Some(Self::Defined(Term::Constant(*x))),
            ValueData::String(s) => Some(Self::String(s.clone())),
            _ if v.is_object() => Some(Self::Reference(v)),
            _ => None,
        }
    }
}

/// Inspect the actual prototype chain on every entry. Neither the absence
/// of an own property nor a matching property name alone proves a hit.
fn read_data(receiver: &Value, key: &Value) -> Option<Value> {
    let ValueData::String(name) = key.data() else {
        return None;
    };
    let mut current = receiver.clone();
    for _ in 0..5 {
        let ValueData::Object(obj) = current.data() else {
            return None;
        };
        let parent = {
            let data = obj.borrow();
            if !data.plain_for_ic() {
                return None;
            }
            match data.properties.get(name.as_str()) {
                Some(PropertyDescriptor::Data { value, .. }) => return Some(value.clone()),
                Some(_) => return None,
                None => data.proto.clone()?,
            }
        };
        current = parent;
    }
    None
}

#[derive(Clone, Copy)]
struct Binary(Opcode, Term, Term);

#[derive(Clone, Copy)]
pub(crate) struct Call {
    pub caller: usize,
    pub pc: u32,
    pub callee: usize,
    pub construct: bool,
    pub reads_object: bool,
}

struct Path<'a> {
    vm: &'a Interpreter,
    frame: &'a CallFrame,
    module: &'a BytecodeModule,
    plan: &'a Plan,
    truth: bool,
    mask: Option<i32>,
    sums: [Term; 2],
    calls: SmallVec<[Call; 4]>,
    read_upvalue: bool,
    capture: Option<Capture>,
    legacy: Option<(JsString, crate::regex::RegexMatch)>,
    fields: SmallVec<[(&'a str, Term); 4]>,
    nodes: SmallVec<[Binary; MAX_NODES]>,
    steps: u64,
    branches: u64,
}

impl<'a> Path<'a> {
    fn new(
        vm: &'a Interpreter,
        frame: &'a CallFrame,
        module: &'a BytecodeModule,
        plan: &'a Plan,
        truth: bool,
    ) -> Self {
        Self {
            vm,
            frame,
            module,
            plan,
            truth,
            mask: None,
            sums: [Term::Sum, Term::Total],
            calls: SmallVec::new(),
            read_upvalue: false,
            capture: None,
            legacy: None,
            fields: SmallVec::new(),
            nodes: SmallVec::new(),
            // Four header instructions, four for the update, one jump.
            steps: 9,
            branches: 1, // induction test
        }
    }

    fn binary(&mut self, op: Opcode, a: Term, b: Term) -> Option<Symbol> {
        if let (Term::Constant(x), Term::Constant(y)) = (a, b) {
            return Some(Symbol::Defined(Term::Constant(arithmetic(op, x, y))));
        }
        if self.nodes.len() >= MAX_NODES {
            return None;
        }
        let id = self.nodes.len() as u8;
        self.nodes.push(Binary(op, a, b));
        Some(Symbol::Defined(Term::Node(id)))
    }

    fn local(&self, slot: u16, temp: &Symbol) -> Option<Symbol> {
        if slot == self.plan.index {
            return Some(Symbol::Defined(Term::Index));
        }
        if slot == self.plan.temporary {
            return Some(temp.clone());
        }
        if let Some(i) = self.plan.sums.iter().position(|s| *s == slot) {
            return Some(Symbol::Defined(self.sums[i]));
        }
        Symbol::value(self.frame.locals[slot as usize].get_inline()?)
    }

    fn inline(
        &mut self,
        target: &Symbol,
        this: Option<&Symbol>,
        args: &[Symbol],
        depth: usize,
        caller: usize,
        pc: usize,
    ) -> Option<Symbol> {
        if depth > 3 || self.vm.frames.len() + depth > MAX_FRAMES || self.calls.len() >= 4 {
            return None;
        }
        let Symbol::Reference(value) = target else {
            return None;
        };
        let f = value.as_function()?;
        // An ordinary closure carries its outer environment even when it
        // never performs a dynamic lookup. Nested bodies below may only
        // read explicit parameter slots and the live function's upvalues.
        // A named expression may have an unused inner name. Any load of
        // that non-parameter local is rejected in walk.
        if !ordinary_target(self.frame, &f, self.vm.realm_id)
            || !f.with_environments.is_empty()
            || (this.is_some() && f.this_cell.is_some())
        {
            return None;
        }
        let callee = f.id as usize;
        let body = self.module.functions.get(callee.checked_sub(1)?)?;
        if body.is_async
            || body.is_generator
            || body.is_class_constructor
            || (this.is_some() && body.is_arrow)
            || !body.is_simple_params
            || body.arguments_object_slot.is_some()
            || body.param_count as usize != args.len()
            || !body.eval_environments.is_empty()
            || !body.handlers.is_empty()
            || body.code.len() > 48
            || body.register_count > 32
        {
            return None;
        }
        for ins in &body.code {
            if ins.op == Opcode::StaUpvalue {
                self.prepare_capture(&f, ins.a)?;
            }
        }
        self.calls.push(Call {
            caller,
            pc: pc as u32,
            callee,
            construct: false,
            reads_object: (this.is_some()
                || args.iter().any(|a| matches!(a, Symbol::Reference(_))))
                && body.code.iter().any(|i| i.op == Opcode::GetNamedProp),
        });
        self.walk(callee, Some(&f), this, args, depth)
    }

    // All branches must be forward and take the same predicate of the
    // induction variable, possibly with reversed sense. Reject any missing
    // definition rather than speculating on a previous trip's register.
    fn walk(
        &mut self,
        index: usize,
        f: Option<&JsFunction>,
        this: Option<&Symbol>,
        args: &[Symbol],
        depth: usize,
    ) -> Option<Symbol> {
        use Opcode::*;
        let body = func_ref(self.module, index);
        let root = depth == 0;
        if body.register_count > 128 {
            return None;
        }
        let mut regs = vec![Symbol::Unknown; body.register_count as usize];
        let mut temporary = Symbol::Unknown;
        let mut renewed = false;
        let mut pc = if root { self.plan.head + 4 } else { 0 };
        let end = if root {
            self.plan.back - 4
        } else {
            body.code.len()
        };
        while pc < end {
            if self.steps >= 128 {
                return None;
            }
            self.steps += 1;
            let ins = body.code[pc];
            let (a, b, c) = (ins.a as usize, ins.b as usize, ins.c as usize);
            let site = pc;
            pc += 1;
            let value = match ins.op {
                NewRegex if root => Symbol::RegExp(ins.b),
                GetNamedProp if matches!(regs[b], Symbol::RegExp(_)) => {
                    let ValueData::String(key) = self.module.constants.get(ins.c).data() else {
                        return None;
                    };
                    if key.as_str() != "test" {
                        return None;
                    }
                    // A property access may itself execute JS. Accept only
                    // direct calls to the checked method in this iteration.
                    if !matches!(body.code.get(pc..pc+2),Some([load,call]) if matches!(load.op,LdaConst|LdaLocal|LdaUpvalue) && call.op==CallMethod && call.b==ins.b && call.b+1==ins.a && call.c==1 && load.a==call.b+2)
                    {
                        return None;
                    }
                    Symbol::TestMethod
                }
                CallMethod if c == 1 && matches!(regs[b + 1], Symbol::TestMethod) => {
                    let Symbol::RegExp(literal) = regs[b] else {
                        return None;
                    };
                    let Symbol::String(input) = &regs[b + 2] else {
                        return None;
                    };
                    let (source, flags) = self.module.constants.regexp_parts(literal)?;
                    let result = self
                        .vm
                        .regexp_literals
                        .literal_test(self.vm, source, flags, input)?;
                    let matched = result.is_some();
                    if let Some(m) = result {
                        self.legacy = Some((input.clone(), m));
                    }
                    Symbol::Boolean(matched)
                }
                LdaLocal if root => self.local(ins.b, &temporary)?,
                LdaLocal if body.locals.kinds().get(b) == Some(&BindingKind::Parameter) => {
                    args.get(b)?.clone()
                }
                LdaThis => this?.clone(),
                LdaConst => Symbol::value(self.module.constants.get(ins.b).clone())?,
                GetGlobal if root => {
                    let ValueData::String(k) = self.module.constants.get(ins.b).data() else {
                        return None;
                    };
                    Symbol::value(self.vm.global_data(k.as_str())?)?
                }
                LdaUpvalue => {
                    let cell = if let Some(f) = f {
                        f.upvalues.get(b)?
                    } else {
                        self.frame.upvalues.get(b)?
                    };
                    self.read_capture(cell)?
                }
                StaUpvalue if !root => {
                    self.write_capture(f?.upvalues.get(a)?, regs[b].numeric()?)?;
                    continue;
                }
                New if root && c <= 4 => self.construct(&regs[b], &regs[b + 1..b + 1 + c], site)?,
                GetNamedProp if matches!(regs[b], Symbol::Fresh) => {
                    self.field(self.module.constants.get(ins.c))?
                }
                GetNamedProp => {
                    let Symbol::Reference(obj) = &regs[b] else {
                        return None;
                    };
                    Symbol::value(read_data(obj, self.module.constants.get(ins.c))?)?
                }
                Mov => regs[b].clone(),
                Add | Sub | Mul | Div => self.binary(
                    ins.op,
                    regs[b].arithmetic_operand()?,
                    regs[c].arithmetic_operand()?,
                )?,
                BitAnd => {
                    let value = regs[b].numeric()?;
                    let Term::Constant(k) = regs[c].numeric()? else {
                        return None;
                    };
                    if value == Term::Index {
                        Symbol::Predicate(number_word(k) as i32)
                    } else if matches!(value, Term::Node(_)) && self.capture.is_some() {
                        self.binary(BitAnd, value, Term::Constant(k))?
                    } else {
                        return None;
                    }
                }
                Jump | JumpIfTrue | JumpIfFalse => {
                    if a < pc || a > end {
                        return None;
                    }
                    let taken = if ins.op == Jump {
                        true
                    } else {
                        let Symbol::Predicate(mask) = regs[b] else {
                            return None;
                        };
                        if self.mask.is_some_and(|m| m != mask) {
                            return None;
                        }
                        self.mask = Some(mask);
                        self.branches += u64::from(root);
                        self.truth == (ins.op == JumpIfTrue)
                    };
                    if taken {
                        pc = a;
                    }
                    continue;
                }
                RenewLocal if root && ins.a == self.plan.temporary && !renewed => {
                    // Only the per-trip lexical temporary may be replaced.
                    self.frame.locals[a].get_inline()?;
                    renewed = true;
                    continue;
                }
                InitLocal
                    if root
                        && renewed
                        && ins.a == self.plan.temporary
                        && matches!(temporary, Symbol::Unknown) =>
                {
                    if matches!(regs[b], Symbol::Unknown) {
                        return None;
                    }
                    temporary = regs[b].clone();
                    continue;
                }
                StaLocal if root => {
                    let i = self.plan.sums.iter().position(|slot| *slot == ins.a)?;
                    self.sums[i] = regs[b].numeric()?;
                    continue;
                }
                Call | CallMethod if c <= 4 => {
                    let method = ins.op == CallMethod;
                    let target = b + usize::from(method);
                    let receiver = if method { Some(&regs[b]) } else { None };
                    self.inline(
                        &regs[target],
                        receiver,
                        &regs[target + 1..target + 1 + c],
                        depth + 1,
                        index,
                        site,
                    )?
                }
                Return if !root => return Some(regs[a].clone()),
                _ => return None,
            };
            if matches!(value, Symbol::Unknown) {
                return None;
            }
            regs[a] = value;
        }
        if root && (self.plan.temporary == NONE || !matches!(temporary, Symbol::Unknown)) {
            Some(Symbol::Defined(self.sums[0]))
        } else {
            None
        }
    }
}

fn arithmetic(op: Opcode, x: f64, y: f64) -> f64 {
    match op {
        Opcode::Add => x + y,
        Opcode::Sub => x - y,
        Opcode::Mul => x * y,
        Opcode::Div => x / y,
        _ => unreachable!(),
    }
}

impl Path<'_> {
    fn node(&self, t: Term) -> Option<Binary> {
        let Term::Node(i) = t else { return None };
        self.nodes.get(i as usize).copied()
    }

    fn reduction(&self) -> Option<Reduction> {
        use Opcode::*;
        use Term::*;
        let Binary(op, x, y) = self.node(self.sums[0])?;
        if self.plan.sums[1] != NONE {
            let Binary(Add, Total, other) = self.node(self.sums[1])? else {
                return None;
            };
            if other != self.sums[0] {
                return None;
            }
        }
        match (op, x, y) {
            (Add, Sum, Constant(n)) | (Add, Constant(n), Sum) => Some(Reduction::Add(n)),
            (Sub, Sum, Constant(n)) => Some(Reduction::Add(-n)),
            (Add, Sum, Index) => Some(Reduction::Index),
            (Add, Sum, Node(_)) => {
                let Binary(combine, left, right) = self.node(y)?;
                match (combine, left, right) {
                    (Add, Constant(k), Index) | (Add, Index, Constant(k)) => {
                        Some(Reduction::Offset(k))
                    }
                    (Sub, Constant(k), Index) => Some(Reduction::Reverse(k)),
                    (Mul, Index, Constant(k)) | (Mul, Constant(k), Index) => {
                        Some(Reduction::Scale(k))
                    }
                    (_, Node(_), Constant(k)) => {
                        let Binary(first, a, b) = self.node(left)?;
                        let (term, reverse) = match (first, a, b) {
                            (Add, Constant(n), Index) | (Add, Index, Constant(n)) => (n, false),
                            (Sub, Constant(n), Index) => (n, true),
                            _ => return None,
                        };
                        Some(Reduction::Mapped {
                            term,
                            reverse,
                            combine,
                            k,
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Reduction {
    Add(f64),
    Index,
    Offset(f64),
    Reverse(f64),
    Scale(f64),
    Mapped {
        term: f64,
        reverse: bool,
        combine: Opcode,
        k: f64,
    },
}

impl Reduction {
    #[inline]
    fn operand(self, i: i32) -> f64 {
        let x = f64::from(i);
        match self {
            Self::Add(n) => n,
            Self::Index => x,
            Self::Offset(n) => n + x,
            Self::Reverse(n) => n - x,
            Self::Scale(n) => n * x,
            Self::Mapped {
                term,
                reverse,
                combine,
                k,
            } => {
                let y = if reverse { term - x } else { term + x };
                arithmetic(combine, y, k)
            }
        }
    }
}

pub(super) struct Result {
    counter: u16,
    destinations: [u16; 2],
    pub stop: i32,
    pub limit: i32,
    sums: [f64; 2],
    capture: Option<(Cell, f64)>,
    legacy: Option<(JsString, crate::regex::RegexMatch)>,
    pub steps: u64,
    pub branches: u64,
    pub trips: u64,
    pub calls: SmallVec<[(Call, u64); 8]>,
}

impl Result {
    pub fn commit(&self, vm: &Interpreter) {
        let frame = vm.frames.last().unwrap();
        if let Some((subject, result)) = &self.legacy {
            crate::builtins::remember_match(vm, subject, result);
        }
        if let Some((cell, value)) = &self.capture {
            cell.set_mutable(crate::trace::boxed(*value))
                .expect("validated numeric capture");
        }
        for (&slot, &value) in self.destinations.iter().zip(&self.sums) {
            if slot != NONE {
                assert!(frame.locals[slot as usize].set_inline_mutable(crate::trace::boxed(value)));
            }
        }
        assert!(frame.locals[self.counter as usize].set_inline_mutable(Value::integer(self.stop)));
    }
}

impl Plan {
    pub fn run(&self, vm: &Interpreter, budget: u64) -> Option<Result> {
        let frame = vm.frames.last()?;
        let module = frame.stored_module()?;
        let code = &func_ref(module, frame.func_index).code[self.head..=self.back];
        let current = frame.locals[self.index as usize].get_inline_mutable()?;
        let bound = if code[1].op == Opcode::LdaConst {
            module.constants.get(code[1].b).clone()
        } else {
            frame.locals[code[1].b as usize].get_inline()?
        };
        let (ValueData::Integer(start), ValueData::Integer(limit)) = (current.data(), bound.data())
        else {
            return None;
        };
        let (start, limit) = (*start, *limit);
        let (end, delta) = match code[2].op {
            Opcode::Lt => (limit, 1),
            Opcode::Le => (limit.checked_add(1)?, 1),
            Opcode::Gt => (limit, -1),
            Opcode::Ge => (limit.checked_sub(1)?, -1),
            _ => return None,
        };
        if (end > start) != (delta > 0) || start.abs_diff(end) < 64 {
            return None;
        }
        let stop = end - delta;
        let trips = u64::from(start.abs_diff(stop));
        let mut sums = [0.; 2];
        for (dst, &id) in sums.iter_mut().zip(&self.sums) {
            if id != NONE {
                let value = frame.locals[id as usize].get_inline_mutable()?;
                if !fusion::is_number(&value) {
                    return None;
                }
                *dst = num_f64(&value);
            }
        }
        let mut no = Path::new(vm, frame, module, self, false);
        no.walk(frame.func_index, None, None, &[], 0)?;
        let mut yes = Path::new(vm, frame, module, self, true);
        let other = if no.mask.is_some() {
            yes.walk(frame.func_index, None, None, &[], 0)?;
            // Reject conditional legacy writes. With an invariant path the
            // final successful match is the same on every committed trip.
            if yes.mask != no.mask || yes.legacy.is_some() || no.legacy.is_some() {
                return None;
            }
            &yes
        } else {
            &no
        };
        let mask = no.mask.unwrap_or(0);
        if budget < trips * no.steps.max(other.steps) {
            return None;
        }
        let mut chosen = 0u64;
        let [mut sum, mut total] = sums;
        let capture = if no.capture.is_some() || other.capture.is_some() {
            Some(no.captured_sum(&mut sum, trips)?)
        } else {
            let left = no.reduction()?;
            let right = other.reduction()?;
            let mut i = start;
            let running_total = self.sums[1] != NONE;
            macro_rules! reduce {
                ($a:expr,$b:expr) => {
                    while i != stop {
                        let select = i & mask != 0;
                        let operand = if select { $b } else { $a };
                        sum += operand;
                        if running_total {
                            total += sum;
                        }
                        chosen += u64::from(select);
                        i += delta;
                    }
                };
            }
            // Keep dispatch outside the common arithmetic loops. Perform every
            // ordered addition even when the operand is constant.
            match (left, right) {
                (Reduction::Add(x), Reduction::Add(y)) => reduce!(x, y),
                (Reduction::Offset(x), Reduction::Reverse(y)) => {
                    reduce!(x + f64::from(i), y - f64::from(i))
                }
                (Reduction::Reverse(x), Reduction::Offset(y)) => {
                    reduce!(x - f64::from(i), y + f64::from(i))
                }
                (
                    Reduction::Mapped {
                        term: x,
                        reverse: false,
                        combine: Opcode::Mul,
                        k,
                    },
                    _,
                ) if mask == 0 => reduce!((x + f64::from(i)) * k, (x + f64::from(i)) * k),
                _ => reduce!(left.operand(i), right.operand(i)),
            }
            None
        };
        let mut calls = SmallVec::new();
        for (path, n) in [(&no, trips - chosen), (other, chosen)] {
            if n != 0 {
                calls.extend(path.calls.iter().map(|c| (*c, n)));
            }
        }
        Some(Result {
            counter: self.index,
            destinations: self.sums,
            stop,
            limit,
            sums: [sum, total],
            capture,
            steps: (trips - chosen) * no.steps + chosen * other.steps,
            branches: (trips - chosen) * no.branches + chosen * other.branches,
            trips,
            calls,
            legacy: no.legacy,
        })
    }
}
