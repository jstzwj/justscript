//! Interpret a straight-line loop in strips. One opcode dispatch handles
//! multiple independent elements. An ordered accumulator still performs
//! each addition in source order. No hardware features or JIT are required.
use super::*;

const WIDTH: usize = 32;
type Row = [f64; WIDTH];

#[derive(Clone, Copy)]
struct Access {
    array: u8,
    key: u8,
    backward: bool,
}

impl Access {
    fn range(&self, rows: &[Row], len: usize) -> Option<std::ops::Range<usize>> {
        let first = index(rows[self.key as usize][0])?;
        let lo = if self.backward {
            first.checked_sub(len - 1)?
        } else {
            first
        };
        Some(lo..lo + len)
    }
}

enum Step {
    Eval(Op),
    Load(u8, Access),
    Reduce(Op),
}

pub(super) struct Strips {
    counters: Vec<(u8, i32)>,
    steps: Vec<Step>,
    writes: Vec<(Access, u8)>,
    aliases: Vec<(Access, Access)>,
    carried: Vec<(u8, u8)>,
    ordered: Vec<Op>,
    scratch: std::cell::RefCell<Vec<Row>>,
    slots: usize,
}

impl Strips {
    pub(super) fn new(recipe: &Recipe, plan: &Plan) -> Option<Self> {
        use Opcode::*;
        if plan.arrays == 0 {
            return None;
        }
        let mut counters = Vec::new();
        let mut direction = [0i32; 256];
        let mut dependent = [false; 256];
        let mut carried = Vec::new();
        for &(slot, src) in &recipe.outputs {
            if plan.bindings[slot as usize].overwritten {
                continue;
            }
            let op = recipe.ops.iter().find(|op| op.a == src)?;
            match op.op {
                Inc | Dec if op.b == slot => {
                    let step = if op.op == Inc { 1 } else { -1 };
                    counters.push((slot, step));
                    direction[slot as usize] = step;
                    direction[src as usize] = step;
                }
                Add | Sub | Mul | Div => {
                    dependent[slot as usize] = true;
                    carried.push((slot, src));
                }
                _ => return None,
            }
        }
        // A single ordered reduction can run directly over a row.
        let reduction = match carried.as_slice() {
            &[(slot, src)]
                if recipe.ops.iter().all(|i| {
                    let unary = matches!(i.op, Inc | Dec | Neg | BitNot);
                    (i.op == GetProp || (i.a == src) == (i.b == slot)) && (unary || i.c != slot)
                }) && !recipe
                    .writes
                    .iter()
                    .any(|&(_, k, v)| k == slot || v == slot)
                    && !recipe.outputs.iter().any(|&(_, v)| v == slot) =>
            {
                dependent[slot as usize] = false;
                carried.clear();
                Some(src)
            }
            _ => None,
        };
        let access = |array: u8, key: u8| {
            let step = direction[key as usize];
            (step != 0).then_some(Access {
                array,
                key,
                backward: step < 0,
            })
        };
        let mut writes = Vec::new();
        for &(array, key, value) in &recipe.writes {
            // Two overlapping writes need their original order.
            if writes
                .iter()
                .any(|(dst, _): &(Access, u8)| dst.array == array && dst.key != key)
            {
                return None;
            }
            writes.push((access(array, key)?, value));
        }
        let mut aliases = Vec::new();
        let mut ordered = Vec::new();
        let mut steps = Vec::new();
        for &op in &recipe.ops {
            steps.push(if op.op == GetProp {
                let read = access(op.b, op.c)?;
                for &(write, _) in &writes {
                    if write.array == read.array && write.key != read.key {
                        aliases.push((read, write));
                    }
                }
                Step::Load(op.a, read)
            } else if dependent[op.b as usize] || dependent[op.c as usize] {
                if !matches!(op.op, Add | Sub | Mul | Div | Inc | Dec | Neg) {
                    return None;
                }
                dependent[op.a as usize] = true;
                ordered.push(op);
                continue;
            } else if reduction == Some(op.a) {
                Step::Reduce(op)
            } else {
                Step::Eval(op)
            });
        }
        Some(Self {
            counters,
            steps,
            writes,
            aliases,
            carried,
            ordered,
            scratch: Default::default(),
            slots: SLOTS + plan.code.len(),
        })
    }

    /// Keep the original evaluation order across lanes for every expression
    /// that depends on a previous result. All other operations have already
    /// populated their rows, including all the checked array reads.
    fn scan(&self, rows: &mut [Row], len: usize) {
        use Opcode::*;
        for lane in 0..len {
            for &Op { op, a, b, c } in &self.ordered {
                let x = rows[b as usize][lane];
                let y = rows[c as usize][lane];
                rows[a as usize][lane] = match op {
                    Add => x + y,
                    Sub => x - y,
                    Mul => x * y,
                    Div => x / y,
                    Inc => x + 1.,
                    Dec => x - 1.,
                    Neg => -x,
                    _ => unreachable!(),
                };
            }
            if lane + 1 < len {
                for &(dst, src) in &self.carried {
                    rows[dst as usize][lane + 1] = rows[src as usize][lane];
                }
            }
        }
    }
    fn strip(
        &self,
        rows: &mut [Row],
        len: usize,
        arrays: &Arrays,
        slices: &mut [&mut [Value]],
    ) -> Option<()> {
        use Opcode::*;
        for step in &self.steps {
            match *step {
                Step::Load(dst, access) => {
                    let slot = arrays.slots[access.array as usize];
                    let input = slices[slot].get(access.range(rows, len)?)?;
                    let out = &mut rows[dst as usize];
                    for (i, v) in input.iter().enumerate() {
                        let n = match v.data() {
                            ValueData::Integer(n) => f64::from(*n),
                            ValueData::Number(n) => *n,
                            _ => return None,
                        };
                        out[if access.backward { len - i - 1 } else { i }] = n;
                    }
                }
                Step::Eval(Op { op, a, b, c }) => {
                    // Each arithmetic instruction defines a fresh slot after
                    // both inputs. Borrow the input rows without copying them.
                    let (src, dst) = rows.split_at_mut(a as usize);
                    let x = &src[b as usize];
                    let y = &src[c as usize];
                    let dst = &mut dst[0];
                    // Arithmetic is pure. For a short tail the padded lanes are
                    // discarded, and all reads and writes use the exact length.
                    macro_rules! map {
                        ($i:ident,$e:expr) => {
                            for $i in 0..WIDTH {
                                dst[$i] = $e;
                            }
                        };
                    }
                    match op {
                        Add => map!(i, x[i] + y[i]),
                        Sub => map!(i, x[i] - y[i]),
                        Mul => map!(i, x[i] * y[i]),
                        Div => map!(i, x[i] / y[i]),
                        Inc => map!(i, x[i] + 1.),
                        Dec => map!(i, x[i] - 1.),
                        Neg => map!(i, -x[i]),
                        BitAnd => map!(i, f64::from(word(x[i]) & word(y[i]))),
                        BitOr => map!(i, f64::from(word(x[i]) | word(y[i]))),
                        BitXor => map!(i, f64::from(word(x[i]) ^ word(y[i]))),
                        BitNot => map!(i, f64::from(!word(x[i]))),
                        Shl => map!(i, f64::from(word(x[i]).wrapping_shl(word(y[i]) as u32))),
                        Shr => map!(i, f64::from(word(x[i]).wrapping_shr(word(y[i]) as u32))),
                        Ushr => map!(
                            i,
                            f64::from((word(x[i]) as u32).wrapping_shr(word(y[i]) as u32))
                        ),
                        _ => unreachable!(),
                    }
                }
                Step::Reduce(Op { op, a, b, c }) => {
                    let mut x = rows[b as usize][0];
                    let y = rows[c as usize];
                    let dst = &mut rows[a as usize];
                    for i in 0..WIDTH {
                        x = match op {
                            Add => x + y[i],
                            Sub => x - y[i],
                            Mul => x * y[i],
                            Div => x / y[i],
                            _ => unreachable!(),
                        };
                        dst[i] = x;
                    }
                    // A saved temporary may still contain the incoming sum
                    // of the final lane when a following strip fails.
                    if len > 1 {
                        rows[b as usize][len - 1] = dst[len - 2];
                    }
                }
            }
        }
        // A load may overlap a future write. It must never observe a
        // value produced by an earlier lane since we loaded all lanes first.
        for &(read, write) in &self.aliases {
            let r = read.range(rows, len)?;
            let w = write.range(rows, len)?;
            if r.start < w.end
                && w.start < r.end
                && (read.backward != write.backward
                    || if read.backward {
                        r.start > w.start
                    } else {
                        r.start < w.start
                    })
            {
                return None;
            }
        }
        if !self.carried.is_empty() {
            self.scan(rows, len);
        }
        // A failed guard replays from this strip's first trip. Do not
        // publish any writes until all destinations are known to be safe.
        let mut targets = [0; 2];
        for ((dst, _), start) in self.writes.iter().zip(&mut targets) {
            let slot = arrays.slots[dst.array as usize];
            let range = dst.range(rows, len)?;
            *start = range.start;
            if !slices[slot]
                .get(range)?
                .iter()
                .all(js_bytecode::fusion::is_number)
            {
                return None;
            }
        }
        for ((dst, src), start) in self.writes.iter().zip(targets) {
            let slot = arrays.slots[dst.array as usize];
            let input = &rows[*src as usize];
            for (i, out) in slices[slot][start..start + len].iter_mut().enumerate() {
                *out = crate::trace::boxed(input[if dst.backward { len - i - 1 } else { i }]);
            }
        }
        Some(())
    }

    pub(super) fn run(
        &self,
        recipe: &Recipe,
        state: &mut State,
        arrays: &Arrays,
        slices: &mut [&mut [Value]],
        trips: u32,
    ) {
        if trips < WIDTH as u32 * 3 {
            return;
        }
        for &(slot, step) in &self.counters {
            let x = state.locals[slot as usize];
            let n = x as i32;
            if x.to_bits() != f64::from(n).to_bits()
                || i32::try_from(i64::from(n) + i64::from(step) * i64::from(trips)).is_err()
            {
                return;
            }
        }
        // Batches cannot reenter the VM. Reuse the numeric storage across
        // invocations. Every reachable definition precedes its first read.
        let mut rows = self.scratch.borrow_mut();
        rows.resize(self.slots, [0.; WIDTH]);
        for (dst, &value) in rows.iter_mut().zip(&state.locals) {
            dst.fill(value);
        }
        for &(slot, value) in &recipe.constants {
            rows[slot as usize].fill(value);
        }
        for start in (0..trips as usize).step_by(WIDTH) {
            let len = (trips as usize - start).min(WIDTH);
            for &(slot, step) in &self.counters {
                let x = state.locals[slot as usize];
                for (i, v) in rows[slot as usize].iter_mut().enumerate() {
                    *v = x + f64::from(step) * i as f64;
                }
            }
            if self.strip(&mut rows, len, arrays, slices).is_none() {
                break;
            }
            for &(slot, src) in &recipe.outputs {
                state.locals[slot as usize] = rows[src as usize][len - 1];
            }
            for &(i, r) in &recipe.restore {
                state.kinds[i] = r.kind;
                state.values[i] = rows[r.slot as usize][len - 1];
            }
            for &(slot, _) in &recipe.outputs {
                rows[slot as usize][0] = state.locals[slot as usize];
            }
            state.trips += len as u64;
        }
    }
}
