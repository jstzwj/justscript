//! A call at depth d may return after many calls at greater depths. Keep
//! independent, empty allocation buffers for those activations. Captured
//! cells live in the closures themselves and suspended frames retain their
//! storage. No live GC handle may be held by this pool.
use super::*;
use js_runtime::value::{Cell, DynamicEnvironment};

const DEPTHS: usize = 32;
const MAX_CAPACITY: usize = 256;

#[derive(Default)]
pub(super) struct FrameBuffers(Vec<Buffers>);

#[derive(Default)]
struct Buffers {
    locals: Vec<Cell>,
    registers: Vec<Value>,
    args: Vec<Value>,
    keys: Vec<Value>,
    dynamic: Vec<DynamicEnvironment>,
    with: Vec<Value>,
}

impl FrameBuffers {
    #[inline]
    pub(super) fn arguments(&mut self, depth: usize) -> Vec<Value> {
        self.0
            .get_mut(depth)
            .map(|slot| std::mem::take(&mut slot.args))
            .unwrap_or_default()
    }

    #[inline]
    pub(super) fn restore(&mut self, depth: usize, frame: &mut CallFrame) {
        if let Some(slot) = self.0.get_mut(depth) {
            frame.locals = std::mem::take(&mut slot.locals);
            frame.registers = std::mem::take(&mut slot.registers);
            frame.member_keys = std::mem::take(&mut slot.keys);
            frame.outer_dynamic_environments = std::mem::take(&mut slot.dynamic);
            frame.with_environments = std::mem::take(&mut slot.with);
        }
    }

    #[inline]
    pub(super) fn recycle(&mut self, depth: usize, frame: &mut CallFrame) {
        if depth >= DEPTHS {
            return;
        }
        if depth >= self.0.len() {
            self.0.resize_with(depth + 1, Buffers::default);
        }
        let slot = &mut self.0[depth];
        fn keep<T>(old: &mut Vec<T>, returned: &mut Vec<T>) {
            if returned.capacity() > old.capacity() && returned.capacity() <= MAX_CAPACITY {
                returned.clear();
                std::mem::swap(old, returned);
            }
        }
        keep(&mut slot.locals, &mut frame.locals);
        keep(&mut slot.registers, &mut frame.registers);
        keep(&mut slot.args, &mut frame.arguments);
        keep(&mut slot.keys, &mut frame.member_keys);
        keep(&mut slot.dynamic, &mut frame.outer_dynamic_environments);
        keep(&mut slot.with, &mut frame.with_environments);
    }
}
