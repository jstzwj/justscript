//! VarDeclaredNames and the additional variable bindings of Annex B.3.2.
//! A block declaration always has a lexical binding. Only eligible ordinary
//! functions acquire a second, outer binding that is written at the declaration.
use super::*;
use js_syntax::ast::ProgramItem;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Hoisted {
    pub names: Vec<String>,
    pub copies: HashSet<js_syntax::Span>,
    strict: bool,
    // Names that would cause an early error if the current declaration
    // were replaced by a var statement, plus function parameter exclusions.
    blocked: Vec<String>,
}

impl Hoisted {
    pub fn program(
        program: &Program,
        strict: bool,
        lexical: &[(String, crate::local::BindingKind)],
        var_conflicts: &HashSet<String>,
    ) -> Self {
        let mut plan = Self {
            strict,
            ..Self::default()
        };
        if !strict {
            plan.blocked.extend(var_conflicts.iter().cloned());
            plan.blocked
                .extend(lexical.iter().map(|(name, _)| name.clone()));
        }
        for item in &program.body {
            match item {
                ProgramItem::Stmt(statement) => plan.statement(statement, true),
                ProgramItem::Decl(declaration) => {
                    collect_decl_hoisted(declaration, &mut plan.names)
                }
            }
        }
        plan
    }

    pub fn function(body: &[Stmt], strict: bool, parameters: &HashSet<String>) -> Self {
        let mut plan = Self {
            strict,
            ..Self::default()
        };
        if !strict {
            plan.blocked.extend(parameters.iter().cloned());
            plan.blocked.push("arguments".into());
            plan.exclude_lexicals(body.iter(), false);
        }
        for statement in body {
            plan.statement(statement, true);
        }
        plan
    }

    fn exclude_lexicals<'a>(&mut self, statements: impl Iterator<Item = &'a Stmt>, block: bool) {
        let mut bindings = Vec::new();
        for statement in statements {
            collect_stmt_scope_lexical(statement, &mut bindings, block, self.strict);
        }
        self.blocked
            .extend(bindings.into_iter().map(|(name, _)| name));
    }

    fn block<'a>(&mut self, statements: impl Iterator<Item = &'a Stmt> + Clone) {
        let depth = self.blocked.len();
        // Only *intervening* scopes participate. The declaration's own
        // lexical binding is removed by the hypothetical replacement.
        if !self.strict {
            for statement in statements.clone() {
                if let Stmt::Decl(decl) = unlabelled(statement) {
                    if let Decl::Function(f) = decl.as_ref() {
                        if !f.is_async && !f.is_generator {
                            if let Some(name) = &f.name {
                                if !self.blocked.contains(name) {
                                    self.names.push(name.clone());
                                    self.copies.insert(f.span);
                                }
                            }
                        }
                    }
                }
            }
            self.exclude_lexicals(statements.clone(), true);
        }
        for statement in statements {
            self.statement(statement, false);
        }
        self.blocked.truncate(depth);
    }

    fn loop_body(&mut self, head: ForHeadLexical<'_>, body: &Stmt) {
        let depth = self.blocked.len();
        if !self.strict {
            self.blocked.extend(
                collect_for_head_lexical(head)
                    .into_iter()
                    .map(|(name, _)| name),
            );
        }
        self.statement(body, false);
        self.blocked.truncate(depth);
    }

    fn statement(&mut self, stmt: &Stmt, direct: bool) {
        match stmt {
            Stmt::Block { body, .. } => self.block(body.iter()),
            Stmt::Decl(decl) => {
                if direct || !matches!(decl.as_ref(), Decl::Function(_)) {
                    collect_decl_hoisted(decl, &mut self.names);
                }
            }
            Stmt::If { cons, alt, .. } => {
                self.statement(cons, false);
                if let Some(alt) = alt {
                    self.statement(alt, false);
                }
            }
            Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::With { body, .. } => {
                self.statement(body, false)
            }
            Stmt::Labeled { body, .. } => self.statement(body, direct),
            Stmt::For { init, body, .. } => {
                if let Some(ForInit::Var(decl)) = init {
                    collect_decl_hoisted(decl, &mut self.names);
                }
                self.loop_body(ForHeadLexical::ForInit(init.as_ref()), body);
            }
            Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
                if let ForTarget::Var(decl) = left {
                    collect_decl_hoisted(decl, &mut self.names);
                }
                self.loop_body(ForHeadLexical::ForTarget(left), body);
            }
            Stmt::Switch { cases, .. } => self.block(cases.iter().flat_map(|case| &case.body)),
            Stmt::Try {
                block,
                handler,
                finalizer,
                ..
            } => {
                self.block(block.body.iter());
                if let Some(catch) = handler {
                    let depth = self.blocked.len();
                    // Annex B lets a var declaration shadow a simple catch
                    // parameter. A destructuring catch still conflicts.
                    if let Some(pat) = &catch.param {
                        if !matches!(pat, Pat::Ident { .. }) {
                            collect_pat_bindings(pat, &mut self.blocked);
                        }
                    }
                    self.block(catch.body.iter());
                    self.blocked.truncate(depth);
                }
                if let Some(body) = finalizer {
                    self.block(body.iter());
                }
            }
            _ => {}
        }
    }
}
