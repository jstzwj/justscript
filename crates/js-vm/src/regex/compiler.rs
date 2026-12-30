//! AST → instruction list compilation (Pike VM path).

use super::*;
use super::parser::*;

// ---- Compiler (AST → instruction list, Pike VM path) ----------------------

struct Compiler {
    insns: Vec<Insn>,
}

impl Compiler {
    fn new() -> Self {
        Compiler { insns: Vec::new() }
    }

    fn emit(&mut self, insn: Insn) -> usize {
        let i = self.insns.len();
        self.insns.push(insn);
        i
    }
    fn here(&self) -> usize {
        self.insns.len()
    }

    fn compile(&mut self, ast: &Ast) {
        match ast {
            Ast::Empty => {}
            Ast::Char(c, ignore_case) => {
                self.emit(Insn::Char(*c, *ignore_case));
            }
            Ast::Dot(dotall) => {
                self.emit(Insn::Dot(*dotall));
            }
            Ast::Class(r, n, ignore_case) => {
                self.emit(Insn::class(r.clone(), *n, *ignore_case));
            }
            Ast::Start(multiline) => {
                self.emit(Insn::Start(*multiline));
            }
            Ast::End(multiline) => {
                self.emit(Insn::End(*multiline));
            }
            Ast::WordBoundary(ignore_case) => {
                self.emit(Insn::WordB(*ignore_case));
            }
            Ast::NotWordBoundary(ignore_case) => {
                self.emit(Insn::NotWordB(*ignore_case));
            }
            Ast::UnicodeProperty(ranges, negated, ignore_case, unicode_sets) => {
                self.emit(Insn::UnicodeProperty(
                    ranges.clone(),
                    *negated,
                    *ignore_case,
                    *unicode_sets,
                ));
            }
            Ast::UnicodeSet(set, ignore_case) => {
                debug_assert!(set.strings.is_empty());
                self.emit(Insn::class(set.ranges.clone(), false, *ignore_case));
            }
            Ast::Concat(parts) => {
                for p in parts {
                    self.compile(p);
                }
            }
            Ast::Alt(alts) => {
                let mut jumps = Vec::new();
                for (i, alt) in alts.iter().enumerate() {
                    if i + 1 < alts.len() {
                        let split = self.emit(Insn::Split(0, 0));
                        let l1 = self.here();
                        self.compile(alt);
                        jumps.push(self.emit(Insn::Jmp(0)));
                        let l2 = self.here();
                        self.insns[split] = Insn::Split(l1, l2);
                    } else {
                        self.compile(alt);
                    }
                }
                let end = self.here();
                for j in jumps {
                    self.insns[j] = Insn::Jmp(end);
                }
            }
            Ast::Star(body, greedy) => {
                let l1 = self.here();
                let split = self.emit(Insn::Split(0, 0));
                let l2 = self.here();
                self.compile(body);
                self.emit(Insn::Jmp(l1));
                let l3 = self.here();
                self.insns[split] = if *greedy {
                    Insn::Split(l2, l3)
                } else {
                    Insn::Split(l3, l2)
                };
            }
            Ast::Plus(body, greedy) => {
                let l1 = self.here();
                self.compile(body);
                let split = self.emit(Insn::Split(0, 0));
                let l3 = self.here();
                self.insns[split] = if *greedy {
                    Insn::Split(l1, l3)
                } else {
                    Insn::Split(l3, l1)
                };
            }
            // RepeatMatcher rejects an optional repetition which made no
            // progress. In particular /()?/ must leave group 1 undefined.
            Ast::Quest(body, _) if super::parser::is_always_zero_width(body) => {}
            Ast::Quest(body, greedy) => {
                let split = self.emit(Insn::Split(0, 0));
                let l1 = self.here();
                self.compile(body);
                let l2 = self.here();
                self.insns[split] = if *greedy {
                    Insn::Split(l1, l2)
                } else {
                    Insn::Split(l2, l1)
                };
            }
            Ast::Group(body, n) => {
                self.emit(Insn::Save(2 * n));
                self.compile(body);
                self.emit(Insn::Save(2 * n + 1));
            }
            Ast::ResetCaptures(body, groups) => {
                self.emit(Insn::ClearCaptures(groups.clone()));
                self.compile(body);
            }
            // Lookaround / backreferences are unreachable on the Pike VM path
            // (needs_backtrack ⇒ backtracking simulator is used instead).
            Ast::Repeat(..) | Ast::Look(..) | Ast::Backref(..) | Ast::NamedBackref(..) => {}
        }
    }
}

/// Compile a pattern + flags into a [`RegexProgram`].
pub fn compile(pattern: &str, flags: &str) -> Result<RegexProgram, String> {
    let unicode = flags.contains('u') || flags.contains('v');
    let modifiers = Modifiers {
        ignore_case: flags.contains('i'),
        multiline: flags.contains('m'),
        dotall: flags.contains('s'),
    };
    let (ast, num_groups, names) = Parser::parse(pattern, unicode, flags.contains('v'), modifiers)?;
    let nb = needs_backtrack(&ast);
    let insns = if nb {
        Vec::new()
    } else {
        let mut c = Compiler::new();
        c.emit(Insn::Save(0));
        c.compile(&ast);
        c.emit(Insn::Save(1));
        c.emit(Insn::Match);
        c.insns
    };
    Ok(RegexProgram {
        filter: filter::Filter::new(&ast, &insns, num_groups),
        insns,
        ast,
        num_groups,
        names,
        ignore_case: flags.contains('i'),
        multiline: flags.contains('m'),
        dotall: flags.contains('s'),
        unicode,
        needs_backtrack: nb,
    })
}

/// Compile an ECMAScript UTF-16 pattern without conflating lone surrogates
/// with valid Unicode scalar values used by the parser's internal tape.
pub fn compile_js_string(pattern: &JsString, flags: &str) -> Result<RegexProgram, String> {
    // Keep literal surrogate units distinct from textual Unicode escapes.
    // Only two adjacent raw units or two fixed-width escapes form a pair.
    let mut source = String::with_capacity(pattern.len());
    let units = pattern.code_units().iter().copied();
    if flags.contains('u') || flags.contains('v') {
        for scalar in char::decode_utf16(units) {
            source.push(scalar.unwrap_or_else(|e| super::vm::code_unit_tape_char(e.unpaired_surrogate())));
        }
    } else {
        source.extend(units.map(super::vm::code_unit_tape_char));
    }
    compile(&source, flags)
}

