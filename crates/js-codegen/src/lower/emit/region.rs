//! Prove a complete counted loop before moving checks out of the back edge.
//! Emit one ordered floating-point dataflow graph, with no VM calls inside.
use super::*;
use js_bytecode::region::{Node, Plan};

impl Emitter<'_> {
    pub(super) fn emit_region(&mut self, module: &BytecodeModule, plan: &Plan) {
        let zero = self.constant(0);
        let status = self.call_packed(Request::BeginRegion, plan.id, zero);
        let slow = self.guard(status);
        let data = offset_of!(Scratch, inputs) as i32;
        let slots = offset_of!(Scratch, region_values) as i32;
        let mut load = |ty, off| self.b.ins().load(ty, MemFlags::new(), self.scratch, off);
        let first = load(I32, data + offset_of!(crate::abi::LoopInputs, start) as i32);
        let stop = load(I32, data + offset_of!(crate::abi::LoopInputs, stop) as i32);
        let initial = load(
            F64,
            data + offset_of!(crate::abi::LoopInputs, accumulator) as i32,
        );
        let mut values = vec![initial; plan.nodes.len()];
        for (n, node) in plan.nodes.iter().enumerate() {
            if let Node::Input(slot) = node {
                values[n] = load(F64, slots + (*slot as i32) * 8);
            }
        }
        let body = self.b.create_block();
        let done = self.b.create_block();
        let index = self.b.append_block_param(body, I32);
        let acc = self.b.append_block_param(body, F64);
        self.b.ins().jump(body, &[first, initial]);
        self.b.switch_to_block(body);
        for (n, node) in plan.nodes.iter().enumerate() {
            values[n] = match *node {
                Node::Index => self.b.ins().fcvt_from_sint(F64, index),
                Node::Accumulator => acc,
                Node::Constant(value) => self.b.ins().f64const(Ieee64::with_bits(value.to_bits())),
                Node::Input(_) => continue,
                Node::Arithmetic(op, x, y) => self.arithmetic(op, values[x], values[y]),
                Node::Leaf(target, steps, ref args) => {
                    let args: Vec<_> = args.iter().map(|&i| values[i]).collect();
                    self.numeric_leaf(module, target, steps, &args)
                }
                Node::Dense(base, mask) => {
                    // The constant mask bounds the load within the scalar
                    // snapshot. Machine code never receives an array pointer.
                    let key = self.b.ins().band_imm(index, i64::from(mask));
                    let ptr = self.b.func.dfg.value_type(self.scratch);
                    let wide = if ptr == I32 {
                        key
                    } else {
                        self.b.ins().uextend(ptr, key)
                    };
                    let off = self.b.ins().ishl_imm(wide, 3);
                    let addr = self.b.ins().iadd(self.scratch, off);
                    self.b
                        .ins()
                        .load(F64, MemFlags::new(), addr, slots + base as i32 * 8)
                }
            }
        }
        let result = values[plan.result];
        let delta = if self.code[plan.back - 2].op == Opcode::Inc {
            1
        } else {
            -1
        };
        let next = self.b.ins().iadd_imm(index, delta);
        let more = self.b.ins().icmp(IntCC::NotEqual, next, stop);
        self.b.ins().brif(more, body, &[next, result], done, &[]);
        self.b.switch_to_block(done);
        self.b.ins().store(
            MemFlags::new(),
            result,
            self.scratch,
            data + offset_of!(crate::abi::LoopInputs, accumulator) as i32,
        );
        let zero = self.constant(0);
        let status = self.call_packed(Request::EndRegion, plan.id, zero);
        let header = self.block(plan.head);
        self.check(status, header);
        self.b.switch_to_block(slow);
    }
}
