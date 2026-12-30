//! A necessary substring can reject an input before decoding a regex tape.
//! Only exact ASCII atoms in mandatory positions are considered. A hit alone
//! is sufficient solely for a whole literal without captures or assertions.
use super::{Ast, Insn, RegexMatch};
use js_runtime::value::JsString;

#[derive(Clone, Debug, Default)]
pub(super) enum Filter {
    #[default]
    None,
    Literal(Box<str>),
    Required(Box<str>),
}

impl Filter {
    pub(super) fn new(ast: &Ast, insns: &[Insn], groups: usize) -> Self {
        // No lookaround or backreference paths. Their match can depend on
        // input outside the searched interval.
        let [Insn::Save(0), body @ .., Insn::Save(1), Insn::Match] = insns else {
            return Self::None;
        };
        // A skipped optional zero-width group still contributes an
        // undefined capture to the result, even if no Save was emitted.
        if groups == 0
            && !body.is_empty()
            && body
                .iter()
                .all(|op| matches!(op, Insn::Char(c, false) if c.is_ascii()))
        {
            return Self::Literal(
                body.iter()
                    .map(|op| {
                        let Insn::Char(c, _) = op else { unreachable!() };
                        *c
                    })
                    .collect(),
            );
        }
        let mut best = String::new();
        required(ast, &mut best);
        if best.len() >= 3 {
            Self::Required(best.into_boxed_str())
        } else {
            Self::None
        }
    }

    /// Outer None delegates to the VM, inner None is a proved miss.
    #[inline]
    pub(super) fn check(
        &self,
        input: &JsString,
        start: usize,
        sticky: bool,
    ) -> Option<Option<RegexMatch>> {
        match self {
            Self::None => None,
            Self::Required(text) => {
                if input.len() < text.len() || (start == 0 && !input.as_str().contains(&**text)) {
                    Some(None)
                } else {
                    None
                }
            }
            Self::Literal(text) => {
                let source = input.as_str();
                // Equality holds exactly on ASCII, where UTF-8, UTF-16
                // and code-point indices all coincide.
                if source.len() != input.len() {
                    return None;
                }
                let tail = &source[start.min(source.len())..];
                let index = if sticky {
                    tail.starts_with(&**text).then_some(0)
                } else {
                    tail.find(&**text)
                };
                Some(index.map(|i| {
                    let range = Some((start + i, start + i + text.len()));
                    RegexMatch {
                        captures: vec![range],
                        captures_utf16: vec![range],
                    }
                }))
            }
        }
    }
}

fn required(ast: &Ast, best: &mut String) {
    match ast {
        Ast::Group(inner, _) | Ast::Plus(inner, _) | Ast::ResetCaptures(inner, _) => {
            required(inner, best)
        }
        Ast::Repeat(inner, min, _, _) if *min > 0 => required(inner, best),
        Ast::Concat(parts) => {
            let mut run = String::new();
            for part in parts {
                if let Ast::Char(c, false) = part {
                    if c.is_ascii() {
                        run.push(*c);
                        continue;
                    }
                }
                if run.len() > best.len() {
                    best.clone_from(&run);
                }
                run.clear();
                required(part, best);
            }
            if run.len() > best.len() {
                *best = run;
            }
        }
        _ => {}
    }
}
