//! Keep one directly writable numeric binding in a scalar until commit.
//! No second writer, dynamic lookup, unproven alias or possible reentry.
use super::*;

pub(super) struct Capture {
    cell: Cell,
    value: f64,
    term: Term,
}

impl Path<'_> {
    pub(super) fn prepare_capture(&mut self, f: &JsFunction, slot: u16) -> Option<()> {
        // A read before we knew about this write might already have been
        // folded into a constant, including through an indirect binding.
        if self.read_upvalue || self.capture.is_some() {
            return None;
        }
        let cell = f.upvalues.get(slot as usize)?;
        let value = cell.get_shared_mutable()?;
        if !fusion::is_number(&value) {
            return None;
        }
        self.capture = Some(Capture {
            cell: cell.clone(),
            value: num_f64(&value),
            term: Term::Captured,
        });
        Some(())
    }

    pub(super) fn read_capture(&mut self, cell: &Cell) -> Option<Symbol> {
        self.read_upvalue = true;
        if let Some(state) = &self.capture {
            if Cell::ptr_eq(&state.cell, cell) {
                return Some(Symbol::Defined(state.term));
            }
        }
        Symbol::value(cell.get().ok()?)
    }

    pub(super) fn write_capture(&mut self, cell: &Cell, x: Term) -> Option<()> {
        let state = self.capture.as_mut()?;
        if state.term != Term::Captured || !Cell::ptr_eq(&state.cell, cell) {
            return None;
        }
        state.term = x;
        Some(())
    }

    pub(super) fn captured_sum(&self, sum: &mut f64, trips: u64) -> Option<(Cell, f64)> {
        use Opcode::*;
        use Term::*;
        let state = self.capture.as_ref()?;
        let Binary(Add, Sum, addend) = self.node(self.sums[0])? else {
            return None;
        };
        if self.mask.is_some() || self.plan.sums[1] != NONE || addend != state.term {
            return None;
        }
        let (update, mask) = match self.node(addend)? {
            Binary(BitAnd, x, Constant(k)) => (self.node(x)?, Some(number_word(k) as i32)),
            update => (update, None),
        };
        let delta = match update {
            Binary(Add, Captured, Constant(k)) | Binary(Add, Constant(k), Captured) => k,
            Binary(Sub, Captured, Constant(k)) => -k,
            _ => return None,
        };
        let mut x = state.value;
        if let Some(mask) = mask {
            if x == f64::from(x as i32) && delta == f64::from(delta as i32) {
                // The sum of two i32s is exactly representable as a double.
                // BitAnd then takes its signed low 32 bits, even on overflow.
                let mut word = x as i32;
                for _ in 0..trips {
                    word = word.wrapping_add(delta as i32) & mask;
                    *sum += f64::from(word);
                }
                x = f64::from(word);
            } else {
                for _ in 0..trips {
                    x = f64::from(number_word(x + delta) as i32 & mask);
                    *sum += x;
                }
            }
        } else {
            for _ in 0..trips {
                x += delta;
                *sum += x;
            }
        }
        Some((state.cell.clone(), x))
    }
}
