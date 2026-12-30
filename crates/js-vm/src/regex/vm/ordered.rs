//! Try the highest priority path without copying all captures at every
//! transition. Use this only for the regular instruction set. A bounded
//! worklist protects the fast path from ambiguous or very long expressions.
use super::*;

#[derive(Default)]
struct Scratch {
    slots: Vec<Option<usize>>,
    // Index of the alternative, input position and length of the undo log.
    choices: Vec<(usize, usize, usize)>,
    undo: Vec<(usize, Option<usize>)>,
}

impl Scratch {
    #[inline]
    fn save(&mut self, slot: usize, value: Option<usize>) {
        if !self.choices.is_empty() {
            self.undo.push((slot, self.slots[slot]));
        }
        self.slots[slot] = value;
    }

    fn backtrack(&mut self) -> Option<(usize, usize)> {
        let (pc, pos, checkpoint) = self.choices.pop()?;
        while self.undo.len() > checkpoint {
            let (slot, value) = self.undo.pop().unwrap();
            self.slots[slot] = value;
        }
        Some((pc, pos))
    }
}

impl RegexProgram {
    /// Try just the initial position. A miss or exhausted budget goes to
    /// the ordinary leftmost Pike search, which considers every start.
    pub(super) fn ordered_captures(
        &self,
        tape: &RegexTape,
        start: usize,
        input: &str,
    ) -> Option<RegexMatch> {
        if self.num_groups > 64 || start > tape.chars.len() {
            return None;
        }
        thread_local! {
            static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch::default());
        }
        // No JS execution or callbacks can run while matching.
        SCRATCH.with_borrow_mut(|work| {
            work.slots.clear();
            work.slots.resize((self.num_groups + 1) * 2, None);
            work.choices.clear();
            work.undo.clear();
            let vm = VmCtx {
                insns: &self.insns,
                chars: &tape.chars,
                n: tape.chars.len(),
                unicode: self.unicode,
            };
            vm.try_ordered(start, work)?;
            Some(build_match(input, tape, &work.slots))
        })
    }
}

impl VmCtx<'_> {
    fn try_ordered(&self, start: usize, work: &mut Scratch) -> Option<()> {
        let mut pc = 0;
        let mut pos = start;
        for _ in 0..4096 {
            match &self.insns[pc] {
                Insn::Match => return Some(()),
                Insn::Save(slot) => work.save(*slot, Some(pos)),
                Insn::ClearCaptures(groups) => {
                    if work.undo.len() + groups.len() * 2 > 4096 {
                        return None;
                    }
                    for group in groups {
                        work.save(2 * group, None);
                        work.save(2 * group + 1, None);
                    }
                }
                Insn::Jmp(target) => {
                    pc = *target;
                    continue;
                }
                Insn::Split(first, second) => {
                    work.choices.push((*second, pos, work.undo.len()));
                    pc = *first;
                    continue;
                }
                op => {
                    let matched = match op {
                        Insn::Start(m) => {
                            pos == 0 || (*m && is_regex_line_terminator(self.chars[pos - 1]))
                        }
                        Insn::End(m) => {
                            pos == self.n || (*m && is_regex_line_terminator(self.chars[pos]))
                        }
                        Insn::WordB(fold) => is_boundary(self.chars, pos, *fold, self.unicode),
                        Insn::NotWordB(fold) => !is_boundary(self.chars, pos, *fold, self.unicode),
                        _ if pos < self.n && self.consumes(pc, self.chars[pos]) => {
                            pos += 1;
                            true
                        }
                        _ => false,
                    };
                    if !matched {
                        (pc, pos) = work.backtrack()?;
                        continue;
                    }
                }
            }
            pc += 1;
        }
        None
    }
}
