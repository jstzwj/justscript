//! 语句编译域：块/语句分发/声明/函数声明提升/try/for-of/for-in 与 for 目标辅助（阶段 5 从原 compiler.rs 机械搬出）



use super::*;



/// Compile a sequence of [`ProgramItem`]s. Expression statements write the
/// frame's Completion Record register at every nesting depth; Script/eval exit
/// reads that register rather than depending on operand-stack residue.
///
/// A statement list that directly contains a `using`/`await using` declaration
/// is wrapped in a disposable scope: `EnterDisposableScope` at the start, the
/// items in between, and `DisposeResources` on normal fall-through. Nested
/// blocks/functions wrap their own scopes independently. (Abrupt exits —
/// `return`/`throw`/`break`/`continue` — get their own disposal emission in
/// 7B-3; for now the normal path is covered.)
pub(crate) fn compile_block(
    items: &[js_syntax::ast::ProgramItem],
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    top_level: bool,
) {
    if !top_level {
        compile_block_function_initializers(items, func, ctx);
    }
    let has_using = items.iter().any(|item| match item {
        js_syntax::ast::ProgramItem::Stmt(s) => stmt_is_using_decl(s),
        js_syntax::ast::ProgramItem::Decl(d) => decl_is_using_decl(d),
    });
    if has_using {
        // A disposable scope must release its resources on EVERY exit — normal
        // fall-through, `return`, `throw`, and `break`/`continue` that leave the
        // scope. This is exactly `finally` semantics, so compile the scope as a
        // finally-protected region: `TryBegin` (finally_pc = the dispose
        // sequence), the items, `TryEnd`, then the dispose sequence ending in
        // `FinallyEnd` to consume any pending completion (re-raise a throw /
        // finish a return) after the disposers ran.
        let spec_idx = func.handlers.len() as u16;
        func.handlers.push(crate::module::HandlerSpec::default());
        let try_begin_pc = func.code.len();
        ctx.dispose_depth += 1;
        func.emit(Instruction::new(Opcode::TryBegin, spec_idx));
        ctx.handler_depth += 1;
        func.emit_bare(Opcode::EnterDisposableScope);
        for item in items {
            match item {
                js_syntax::ast::ProgramItem::Stmt(s) => compile_stmt(s, func, ctx, top_level),
                js_syntax::ast::ProgramItem::Decl(d) => compile_decl(d, func, ctx, top_level),
            }
        }
        ctx.dispose_depth -= 1;
        ctx.handler_depth -= 1;
        func.emit_bare(Opcode::TryEnd); // normal exit → pop the handler
        let dispose_pc = func.code.len();
        func.emit_bare(Opcode::DisposeResources);
        func.emit_bare(Opcode::FinallyEnd);
        func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
            catch_pc: None,
            finally_pc: Some(dispose_pc as u16),
        };
        let _ = try_begin_pc;
        return;
    }
    for item in items {
        match item {
            js_syntax::ast::ProgramItem::Stmt(s) => compile_stmt(s, func, ctx, top_level),
            js_syntax::ast::ProgramItem::Decl(d) => compile_decl(d, func, ctx, top_level),
        }
    }
}

/// Whether a statement is a `using`/`await using` declaration.
pub(crate) fn stmt_is_using_decl(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Decl(d) => decl_is_using_decl(d),
        _ => false,
    }
}

/// Whether a declaration is a `using`/`await using` declaration.
pub(crate) fn decl_is_using_decl(decl: &Decl) -> bool {
    matches!(
        decl,
        Decl::Var {
            kind: js_syntax::ast::stmt::VarKind::Using | js_syntax::ast::stmt::VarKind::AwaitUsing,
            ..
        }
    )
}

pub(crate) fn compile_stmt(stmt: &Stmt, func: &mut BytecodeFunction, ctx: &mut CompilerCtx, top_level: bool) {
    compile_stmt_with_labels(stmt, func, ctx, top_level, &[]);
}

pub(crate) fn compile_stmt_with_labels(
    stmt: &Stmt,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    _top_level: bool,
    target_labels: &[String],
) {
    let start_pc = func.code.len();
    match stmt {
        Stmt::Empty(_) | Stmt::Debugger(_) => {}
        Stmt::Block { body, .. } => {
            // A `Stmt::Block` pushes its own block scope frame and pre-allocates
            // the block's DIRECT lexical bindings into it (and entry-renews their
            // cells), so a forward-capturing closure (textually before the
            // declarator in the block) and the declarator share one cell.
            // Nested blocks/loops/functions are NOT recursed by the lexical
            // collector — they own their own scopes.
            let items: Vec<_> = body
                .iter()
                .map(|s| js_syntax::ast::ProgramItem::Stmt(s.clone()))
                .collect();
            let mut lexical = Vec::new();
            collect_scope_lexical(&items, &mut lexical, true, ctx.current_strict());
            ctx.enter_block_in_func(func, &lexical);
            compile_block(&items, func, ctx, false);
            ctx.leave_block(func);
        }
        Stmt::Expr { expr, .. } => {
            // Script/eval `<main>` tracks the statement completion (observable
            // at the host boundary). Ordinary function bodies never observe it
            // — `Return` supplies the value — so the statement value is
            // compiled in discard form there (no Dup/Pop value round-trip).
            if func.is_script_main {
                compile_expr(expr, func, ctx);
                func.emit_bare(Opcode::SetCompletionValue);
            } else {
                compile_expr_discard(expr, func, ctx);
            }
        }
        Stmt::Return { arg, .. } => {
            match arg {
                Some(e) => {
                    compile_expr(e, func, ctx);
                    // AsyncGeneratorStart awaits the value of an explicit
                    // ReturnStatement expression. An absent expression (and
                    // implicit fall-through) returns undefined directly and
                    // therefore intentionally does not take this extra turn.
                    if func.is_async && func.is_generator {
                        func.emit_bare(Opcode::AsyncGeneratorAwaitReturn);
                    }
                }
                None => func.emit_bare(Opcode::LdaUndefined),
            }
            func.emit_bare(Opcode::Return);
        }
        Stmt::Decl(d) => compile_decl(d, func, ctx, false),
        Stmt::If {
            test, cons, alt, ..
        } => {
            if func.is_script_main {
                func.emit_bare(Opcode::SetCompletionUndefined);
            }
            compile_expr(test, func, ctx);
            let jmp_false = emit_placeholder(func, Opcode::JumpIfFalse);
            compile_stmt(cons, func, ctx, false);
            let jmp_end = if alt.is_some() {
                let j = emit_placeholder(func, Opcode::Jump);
                patch(func, jmp_false, func.here());
                compile_stmt(alt.as_ref().unwrap(), func, ctx, false);
                Some(j)
            } else {
                patch(func, jmp_false, func.here());
                None
            };
            if let Some(j) = jmp_end {
                patch(func, j, func.here());
            }
        }
        Stmt::While { test, body, .. } => {
            if func.is_script_main {
                func.emit_bare(Opcode::SetCompletionUndefined);
            }
            let start = func.here();
            compile_expr(test, func, ctx);
            let jmp_end = emit_placeholder(func, Opcode::JumpIfFalse);
            ctx.push_loop(target_labels, true);
            compile_stmt(body, func, ctx, false);
            // `continue` targets the test.
            let continue_target = start;
            emit_jump(func, Opcode::Jump, start);
            let end = func.here();
            ctx.pop_loop(func, end, continue_target);
            patch(func, jmp_end, end);
        }
        Stmt::DoWhile { body, test, .. } => {
            if func.is_script_main {
                func.emit_bare(Opcode::SetCompletionUndefined);
            }
            let start = func.here();
            ctx.push_loop(target_labels, true);
            compile_stmt(body, func, ctx, false);
            let test_target = func.here();
            compile_expr(test, func, ctx);
            emit_jump(func, Opcode::JumpIfTrue, start);
            let end = func.here();
            ctx.pop_loop(func, end, test_target);
        }
        Stmt::For {
            init,
            test,
            update,
            body,
            ..
        } => {
            if func.is_script_main {
                func.emit_bare(Opcode::SetCompletionUndefined);
            }
            // The whole `for (let i = ...; ...; ...)` is one lexical block
            // (target + body share it), matching `compile_for_of/in`. Pre-
            // allocate the init's lexical loop-variable bindings into this
            // block frame (and entry-renew their cells) so a forward-capturing
            // closure in the body and the init declarator share one cell.
            // (Body-internal lexical bindings are pre-allocated by the body's
            // own `Stmt::Block` if it is one.)
            let for_head_lexical = collect_for_head_lexical(ForHeadLexical::ForInit(init.as_ref()));
            ctx.enter_block_in_func(func, &for_head_lexical);
            // `for (using x = ...; ...; ...)`: the disposable resource lives for
            // the whole loop and is released when the loop ends. Compiled as a
            // finally-protected region so a throw/return/break all run the
            // dispose sequence (`break` targets the dispose sequence).
            let init_has_using = matches!(
                init,
                Some(ForInit::Var(d)) if decl_is_using_decl(d)
            );
            let spec_idx = if init_has_using {
                let spec_idx = func.handlers.len() as u16;
                func.handlers.push(crate::module::HandlerSpec::default());
                ctx.dispose_depth += 1;
                func.emit(Instruction::new(Opcode::TryBegin, spec_idx));
                ctx.handler_depth += 1;
                func.emit_bare(Opcode::EnterDisposableScope);
                Some(spec_idx)
            } else {
                None
            };
            // Initializer.
            match init {
                Some(ForInit::Var(d)) => compile_decl(d, func, ctx, false),
                Some(ForInit::Expr(e)) => {
                    // The init expression's value is grammatically discarded
                    // (even in `<main>`): compile in side-effect-only form.
                    compile_expr_discard(e, func, ctx);
                }
                None => {}
            }
            // Per-iteration fresh binding for `let`/`const` loop variables.
            //
            // ECMA-262 ForBodyEvaluation creates a fresh lexical binding for
            // each `let`/`const` declared in the init, *copying* the previous
            // iteration's value into it, before running the body. This is what
            // makes `for (let i = 0; i < 3; i++) { fns.push(() => i); }` capture
            // 0/1/2 rather than 3/3/3: each closure sees the cell that was
            // current when the body ran, and the next iteration's increment
            // writes to a *different* cell.
            //
            // We realize this by emitting, at the top of every iteration (the
            // loop's back-jump target), a `LdaLocal; RenewLocal; InitLocal`
            // triple for each lexical binding introduced by the init. The
            // `LdaLocal` reads the previous iteration's final value; RenewLocal
            // swaps the slot's cell for a fresh uninitialized one; InitLocal
            // writes the saved value back. A closure created in the body
            // captures the new cell; the next `i++` updates it; the iteration
            // after that mints yet another cell, leaving the captured one
            // frozen at its body-time value.
            let lexical_slots: Vec<(u16, crate::local::BindingKind)> = match init {
                Some(ForInit::Var(boxed)) => collect_for_lexical_slots(boxed.as_ref(), ctx),
                _ => Vec::new(),
            };
            // Per-iteration cell renewal is only observable through closures
            // (or a direct eval fabricating one): if no closure-creation point
            // exists anywhere in the loop subtree, the loop variable keeps one
            // cell for the whole loop — indistinguishable to any observer, and
            // three fewer instructions per iteration (plus one fewer per
            // back-edge) in the hottest loop shape there is.
            let renew_lexical = !lexical_slots.is_empty() && {
                let init_may = init.as_ref().is_some_and(|i| match i {
                    ForInit::Var(decl) => crate::compiler::decl_may_capture(decl),
                    ForInit::Expr(expr) => crate::compiler::expr_may_capture(expr),
                });
                init_may
                    || test.as_deref().is_some_and(crate::compiler::expr_may_capture)
                    || update.as_deref().is_some_and(crate::compiler::expr_may_capture)
                    || crate::compiler::stmt_may_capture(body)
            };
            // ForBodyEvaluation performs CreatePerIterationEnvironment once
            // before the FIRST test/body evaluation. The initializer's cell
            // remains captured by closures created in the init; test/body use
            // a fresh cell initialized from its value. Subsequent iterations
            // repeat the same copy below before evaluating the update.
            if renew_lexical {
                for &(slot, kind) in &lexical_slots {
                    func.emit(Instruction::new(Opcode::LdaLocal, slot));
                    func.emit(Instruction::new(
                        Opcode::RenewLocal,
                        crate::pack_renew_local(slot, kind),
                    ));
                    func.emit(Instruction::new(Opcode::InitLocal, slot));
                }
            }
            // `start` is the loop-back target: test → body → perIter → update → here.
            // The per-iteration fresh binding (CreatePerIterationEnvironment) runs
            // AFTER the body and BEFORE the update, so that the `i++` writes to a
            // brand-new cell that the next iteration's test reads — while the cell
            // a body closure captured is left untouched at its body-time value.
            // First iteration uses the init's cell directly (no pre-body perIter
            // needed): init already RenewLocal+InitLocal'd it.
            let start = func.here();
            // Test.
            let jmp_end = match test {
                Some(t) => {
                    compile_expr(t, func, ctx);
                    Some(emit_placeholder(func, Opcode::JumpIfFalse))
                }
                None => None,
            };
            ctx.push_loop(target_labels, true);
            compile_stmt(body, func, ctx, false);
            // `continue` jumps to the per-iteration renewal (the spec's update
            // entry point), so a `continue` still produces a fresh binding.
            let update_target = func.here();
            // CreatePerIterationEnvironment: for each lexical loop binding, copy
            // the current cell's value into a fresh cell. The body's closures
            // captured the previous cell; the update below writes this new one.
            if renew_lexical {
                for &(slot, kind) in &lexical_slots {
                    func.emit(Instruction::new(Opcode::LdaLocal, slot)); // [prev]
                    func.emit(Instruction::new(
                        Opcode::RenewLocal,
                        crate::pack_renew_local(slot, kind),
                    )); // [prev]
                    func.emit(Instruction::new(Opcode::InitLocal, slot)); // []
                }
            }
            if let Some(u) = update {
                // The update expression's value is grammatically discarded
                // (even in `<main>`): side-effect-only form, no Dup/Pop.
                compile_expr_discard(u, func, ctx);
            }
            emit_jump(func, Opcode::Jump, start);
            let end = func.here();
            ctx.pop_loop(func, end, update_target);
            if let Some(jf) = jmp_end {
                patch(func, jf, end);
            }
            if let Some(spec_idx) = spec_idx {
                // Normal loop exit (test false) and `break` both land here; pop
                // the handler, then run the dispose sequence. An exception
                // thrown anywhere in the loop jumps straight to the dispose
                // sequence (handler still active), leaving `completion` set for
                // `FinallyEnd` to re-raise after disposal.
                ctx.dispose_depth -= 1;
                ctx.handler_depth -= 1;
                func.emit_bare(Opcode::TryEnd);
                let dispose_pc = func.code.len();
                func.emit_bare(Opcode::DisposeResources);
                func.emit_bare(Opcode::FinallyEnd);
                func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
                    catch_pc: None,
                    finally_pc: Some(dispose_pc as u16),
                };
            }
            ctx.leave_block(func);
        }
        Stmt::Switch { disc, cases, .. } => {
            if func.is_script_main {
                func.emit_bare(Opcode::SetCompletionUndefined);
            }
            // ECMA-262: a `switch` evaluates the discriminant in the OUTER
            // (lexically enclosing) environment, then creates ONE shared
            // CaseBlock environment for all case-clause lexical declarations,
            // THEN evaluates case expressions and bodies inside it. Stash the
            // discriminant in a scratch local (function-scoped) BEFORE entering
            // the CaseBlock so the operand stack stays clean across comparisons
            // and bodies.
            compile_expr(disc, func, ctx);
            let tmp = func.locals.intern("<switch-disc>");
            func.emit(Instruction::new(Opcode::StaLocal, tmp));
            // Collect the DIRECT lexical declarations across ALL case clauses
            // (case bodies; case expressions are pure expressions and contribute
            // no bindings). These share the ONE CaseBlock scope: a `let x` in
            // any case is visible to every other case's body, and shadows the
            // outer `x` for the switch's whole lifetime.
            let mut caseblock_lexical: Vec<(String, crate::local::BindingKind)> = Vec::new();
            for c in cases {
                let items: Vec<_> = c
                    .body
                    .iter()
                    .map(|s| js_syntax::ast::ProgramItem::Stmt(s.clone()))
                    .collect();
                collect_scope_lexical(&items, &mut caseblock_lexical, true, ctx.current_strict());
            }
            ctx.enter_block_in_func(func, &caseblock_lexical);
            let caseblock_items: Vec<_> = cases
                .iter()
                .flat_map(|case| case.body.iter())
                .map(|statement| js_syntax::ast::ProgramItem::Stmt(statement.clone()))
                .collect();
            compile_block_function_initializers(&caseblock_items, func, ctx);
            // First pass: emit comparisons jumping to each case body. The
            // discriminant is read from the scratch local INSIDE the CaseBlock
            // (it was stashed before entering — the scratch local is function-
            // scoped, so it remains visible through the block frame).
            let mut case_jumps = Vec::new();
            let mut default_idx: Option<usize> = None;
            for (i, c) in cases.iter().enumerate() {
                if let Some(t) = &c.test {
                    func.emit(Instruction::new(Opcode::LdaLocal, tmp));
                    compile_expr(t, func, ctx);
                    func.emit_bare(Opcode::StrictEq);
                    let j = emit_placeholder(func, Opcode::JumpIfTrue);
                    case_jumps.push((i, j));
                } else {
                    default_idx = Some(i);
                }
            }
            // No match: jump to default (or end).
            let jmp_default = emit_placeholder(func, Opcode::Jump);
            // Switches allow `break` only.
            ctx.push_loop(&[], false);
            let mut body_starts = vec![0u16; cases.len()];
            for (i, c) in cases.iter().enumerate() {
                body_starts[i] = func.here();
                for s in &c.body {
                    compile_stmt(s, func, ctx, false);
                }
            }
            let end = func.here();
            for (i, j) in case_jumps {
                patch(func, j, body_starts[i]);
            }
            patch(
                func,
                jmp_default,
                default_idx.map(|i| body_starts[i]).unwrap_or(end),
            );
            ctx.pop_loop(func, end, end);
            ctx.leave_block(func);
        }
        Stmt::Break { label, .. } => {
            if !ctx.emit_break(func, label.as_deref()) {
                ctx.errors.push(Diagnostic::error(
                    stmt.span(),
                    "`break` outside of a loop or switch",
                ));
            }
        }
        Stmt::Continue { label, .. } => {
            if !ctx.emit_continue(func, label.as_deref()) {
                ctx.errors.push(Diagnostic::error(
                    stmt.span(),
                    "`continue` outside of a loop",
                ));
            }
        }
        Stmt::Throw { arg, .. } => {
            compile_expr(arg, func, ctx);
            func.emit_bare(Opcode::Throw);
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
            ..
        } => {
            compile_try(block, handler.as_deref(), finalizer.as_ref(), func, ctx);
        }
        Stmt::ForOf {
            left,
            right,
            body,
            is_async,
            ..
        } => {
            compile_for_of(left, right, body, func, ctx, target_labels, *is_async);
        }
        Stmt::ForIn {
            left, right, body, ..
        } => {
            compile_for_in(left, right, body, func, ctx, target_labels);
        }
        Stmt::Labeled { label, body, .. } => {
            let mut labels = vec![label.clone()];
            let mut target = body.as_ref();
            while let Stmt::Labeled {
                label: nested,
                body,
                ..
            } = target
            {
                labels.push(nested.clone());
                target = body.as_ref();
            }
            if is_iteration_statement(target) {
                compile_stmt_with_labels(target, func, ctx, false, &labels);
            } else {
                ctx.push_label(labels);
                compile_stmt(target, func, ctx, false);
                let end = func.here();
                ctx.pop_label(func, end);
            }
        }
        Stmt::With { obj, body, .. } => {
            compile_expr(obj, func, ctx);
            func.emit_bare(Opcode::EnterWith);
            // WithStatement applies UpdateEmpty to the body's completion. An
            // empty body therefore produces undefined instead of inheriting a
            // preceding StatementList value.
            func.emit_bare(Opcode::SetCompletionUndefined);

            // Restoring the lexical environment is unconditional. Model that
            // obligation as a finally-only protected region so throw, return,
            // break, and continue all remove the object Environment Record.
            // A control-flow jump whose target remains inside the with body
            // does not cross this handler and therefore keeps the environment.
            let spec_idx = func.handlers.len() as u16;
            func.handlers.push(crate::module::HandlerSpec::default());
            func.emit(Instruction::new(Opcode::TryBegin, spec_idx));
            ctx.handler_depth += 1;
            ctx.with_depth += 1;
            // Push a `with` scope-chain marker so `uses_dynamic_name` can detect
            // that this `with`'s object environment sits on the chain at this
            // position. The marker holds no bindings; references inside the body
            // that resolve to an ENCLOSING binding (further out than the marker)
            // are shadowed by the object env and must be looked up dynamically.
            ctx.scopes.push(Scope::with_marker());
            compile_stmt(body, func, ctx, false);
            // Pop the marker on exit (guard: a stray inner pop won't drop a
            // function frame, but the marker is always on top here).
            if ctx.scopes.last().map_or(false, |s| s.is_with) {
                ctx.scopes.pop();
            }
            ctx.with_depth -= 1;
            ctx.handler_depth -= 1;
            func.emit_bare(Opcode::TryEnd);
            func.emit_bare(Opcode::LeaveWith);
            let jump_end = emit_placeholder(func, Opcode::Jump);

            let finally_pc = func.here();
            func.emit_bare(Opcode::LeaveWith);
            func.emit_bare(Opcode::FinallyEnd);
            let end = func.here();
            patch(func, jump_end, end);
            func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
                catch_pc: None,
                finally_pc: Some(finally_pc),
            };
        }
    }
    func.annotate_since(start_pc, stmt.span());
}

pub(crate) fn is_iteration_statement(statement: &Stmt) -> bool {
    matches!(
        statement,
        Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For { .. }
            | Stmt::ForIn { .. }
            | Stmt::ForOf { .. }
    )
}

pub(crate) fn compile_decl(
    decl: &Decl,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    module_level: bool,
) {
    let start_pc = func.code.len();
    match decl {
        Decl::Var {
            kind, declarations, ..
        } => {
            let binding_kind = match kind {
                js_syntax::ast::stmt::VarKind::Let => crate::local::BindingKind::Let,
                js_syntax::ast::stmt::VarKind::Const => crate::local::BindingKind::Const,
                // `using`/`await using` introduce IMMUTABLE lexical bindings
                // (ECMA-262: a `using` binding cannot be reassigned — assigning
                // throws TypeError, exactly like `const`). Modeled as `Const`
                // for cell instantiation (TDZ until the initializer runs, then
                // immutable); the disposal protocol runs alongside via
                // `AddDisposableResource`.
                js_syntax::ast::stmt::VarKind::Using
                | js_syntax::ast::stmt::VarKind::AwaitUsing => crate::local::BindingKind::Const,
                js_syntax::ast::stmt::VarKind::Var => crate::local::BindingKind::Var,
            };
            for d in declarations {
                // Ensure the pattern's binding names are in scope (idempotent;
                // the hoisting pre-pass usually did this already) and tag each
                // slot with the declaration flavor so the runtime instantiates
                // let/const cells in the TDZ.
                declare_pattern_names_kind(&d.name, func, ctx, binding_kind);
                // `using`/`await using` capture the initializer as a disposable
                // resource. The `AddDisposableResource` opcode reads the value
                // on top of the stack (the initializer result) and records it in
                // the innermost scope WITHOUT consuming it, so `lower_pattern`
                // still binds it. Operand distinguishes sync (`using`) from
                // async (`await using`).
                let is_using = matches!(
                    kind,
                    js_syntax::ast::stmt::VarKind::Using
                        | js_syntax::ast::stmt::VarKind::AwaitUsing
                );
                let dispose_kind_operand =
                    if matches!(kind, js_syntax::ast::stmt::VarKind::AwaitUsing) {
                        1u16
                    } else {
                        0u16
                    };
                if let Some(init) = &d.init {
                    // VariableDeclaration : BindingIdentifier Initializer
                    // resolves its binding before evaluating the initializer.
                    // This matters when an Object Environment Record is live:
                    // the RHS may delete the property that selected that
                    // record, but PutValue must still use the original
                    // Reference rather than resolving the name again.
                    let prepared_var = match (&kind, &d.name) {
                        (js_syntax::ast::stmt::VarKind::Var, Pat::Ident { name, .. }) => {
                            let reference = ctx.resolve_var(name);
                            if ctx.uses_object_environment_name(&reference) {
                                Some(prepare_identifier_target(name, func, ctx))
                            } else {
                                // A statically selected declarative/global
                                // binding needs no runtime Reference snapshot;
                                // retaining one here would add three bytecodes
                                // to every ordinary `var x = ...`, including
                                // hot loop bodies.
                                Some(PreparedAssignmentTarget::Ident(name.clone()))
                            }
                        }
                        _ => None,
                    };
                    if let Pat::Ident { name, .. } = &d.name {
                        compile_named_evaluation(init, name, func, ctx);
                    } else {
                        compile_expr(init, func, ctx);
                    } // [value]
                    if is_using {
                        func.emit(Instruction::new(
                            Opcode::AddDisposableResource,
                            dispose_kind_operand,
                        ));
                    }
                    // A `var` binding is instantiated in the VariableEnvironment,
                    // but its initializer performs PutValue after ResolveBinding.
                    // In a `with` body the intervening object Environment Record
                    // can therefore receive the write. Lexical declarations use
                    // InitializeBinding against their pre-created cell instead.
                    let mode = if matches!(kind, js_syntax::ast::stmt::VarKind::Var) {
                        PatternMode::PutValue
                    } else {
                        PatternMode::InitializeBinding
                    };
                    if let Some(target) = prepared_var {
                        put_prepared_assignment(target, func, ctx);
                    } else {
                        lower_pattern(&d.name, mode, func, ctx);
                    }
                // consumes
                } else if !matches!(kind, js_syntax::ast::stmt::VarKind::Var) {
                    // `let x;` (no initializer): per spec this initializes `x`
                    // to undefined when the declaration is evaluated, taking it
                    // out of the TDZ. `const x;` is a parse error and never
                    // reaches here. A `using x;` initializes to undefined,
                    // which (sync) records no resource.
                    func.emit_bare(Opcode::LdaUndefined);
                    if is_using {
                        func.emit(Instruction::new(
                            Opcode::AddDisposableResource,
                            dispose_kind_operand,
                        ));
                    }
                    lower_pattern(&d.name, PatternMode::InitializeBinding, func, ctx);
                }
            }
        }
        Decl::Function(f) => compile_function_decl(f, func, ctx, module_level),
        Decl::Class(c) => {
            let global_lex = ctx.lexical_target_is_global && ctx.scopes.len() == 1;
            let name_slot = if global_lex {
                None
            } else {
                c.name.as_ref().map(|name| ctx.declare_lexical(func, name))
            };
            compile_class_definition(
                c.span,
                c.name.as_deref(),
                c.name.as_deref(),
                &c.body,
                c.superclass.as_deref(),
                func,
                ctx,
            );
            if let Some(name) = &c.name {
                // Class bindings are lexical (`let`-like: TDZ until evaluation).
                // A top-level Script class lives in the realm's `global_lexical`
                // (Declarative sub-record; GDI built the TDZ cell) — initialize
                // THAT cell so the body (which resolves `name` to GlobalLexical,
                // since no <main> slot exists) and cross-Script references read
                // the class value, not TDZ. A nested class writes its enclosing
                // function/<main> slot (pre-declared above so the body captures
                // it as an upvalue).
                if global_lex {
                    let idx = ctx.constants.intern_str(name);
                    func.emit(Instruction::new(Opcode::InitGlobalLexical, idx));
                } else {
                    func.emit(Instruction::new(Opcode::InitLocal, name_slot.unwrap()));
                }
            }
        }
        Decl::Import { .. } => {}
        Decl::Export { spec, .. } => match spec {
            ExportSpec::Named { .. } | ExportSpec::All { .. } | ExportSpec::ReExport { .. } => {}
            ExportSpec::Decl(inner) => compile_decl(inner, func, ctx, module_level),
            ExportSpec::Default(expr) => {
                compile_named_evaluation(expr, "default", func, ctx);
                // The `*default*` export binding is lexical.
                let slot = ctx.declare_lexical(func, crate::module::DEFAULT_EXPORT_LOCAL);
                func.emit(Instruction::new(Opcode::InitLocal, slot));
            }
            ExportSpec::DefaultDecl(inner) => compile_default_decl(inner, func, ctx, module_level),
        },
    }
    func.annotate_since(start_pc, decl.span());
}

pub(crate) fn compile_default_decl(
    decl: &Decl,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    module_level: bool,
) {
    match decl {
        Decl::Function(function) if function.name.is_none() => {
            let id = compile_function_value(
                function.span,
                Some("default"),
                None,
                &function.params,
                FunctionBody::Block(&function.body),
                false,
                function.is_async,
                function.is_generator,
                func,
                ctx,
            );
            let slot = ctx.declare_lexical(func, crate::module::DEFAULT_EXPORT_LOCAL);
            if module_level && ctx.is_module {
                ctx.module_function_initializers.push((slot, id));
            } else {
                func.emit(Instruction::new(Opcode::LdaFunction, id as u16));
                func.emit(Instruction::new(Opcode::InitLocal, slot));
            }
        }
        Decl::Class(class) if class.name.is_none() => {
            compile_class_definition(
                class.span,
                None,
                Some("default"),
                &class.body,
                class.superclass.as_deref(),
                func,
                ctx,
            );
            let slot = ctx.declare_lexical(func, crate::module::DEFAULT_EXPORT_LOCAL);
            func.emit(Instruction::new(Opcode::InitLocal, slot));
        }
        _ => compile_decl(decl, func, ctx, module_level),
    }
}

pub(crate) fn compile_function_decl(
    f: &FunctionDecl,
    parent: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    module_level: bool,
) {
    if ctx.preinitialized_block_functions.remove(&f.span) {
        return;
    }
    let id = compile_function_value(
        f.span,
        f.name.as_deref(),
        None,
        &f.params,
        FunctionBody::Block(&f.body),
        false,
        f.is_async,
        f.is_generator,
        parent,
        ctx,
    );
    // Bind the function by name in the enclosing scope.
    if let Some(name) = &f.name {
        if ctx.var_target_is_script_global() && !ctx.function_captures_block_lexical(id) {
            // A function declaration whose nearest enclosing FUNCTION scope is
            // `<main>` is hoisted to the global object by
            // GlobalDeclarationInstantiation (pre-instantiated before the body
            // runs) — INCLUDING one declared inside a top-level block/loop, since
            // a function declaration is function-scoped like `var`. No `<main>`
            // slot and no bytecode emission here; a forward reference resolves
            // through `GetGlobal` to the property GDI installed. A function
            // declared inside a nested function keeps the slot model.
            //
            // EXCEPTION: a `<main>`-block fundecl that captures a sibling block
            // lexical (`let`/`const`) CANNOT go through GDI. GDI pre-instantiates
            // the function with its OWN `locals` slice (independent `Rc` cells),
            // so the captured block-let cell would never receive the
            // declarator's `InitLocal` and stay TDZ forever (e.g. `{ let it=5;
            // function g(){return it} g() }` threw ReferenceError). Such a
            // fundecl falls through to the local-slot path below, where
            // `function_value` captures the cell from the LIVE frame — the same
            // `Rc` the entry-renew + `InitLocal` write. (This is rare enough —
            // annex-B function-in-block that closes over a sibling lexical —
            // that losing the cross-Script global-property binding is
            // acceptable; the function is block-local.)
            ctx.global_declarations.functions.push((name.clone(), id));
            return;
        }
        if ctx.var_target_is_eval_outer() {
            // EvalDeclarationInstantiation creates hoisted functions before
            // the eval body starts. Emitting this assignment at the source
            // declaration would make forward references fail and would
            // recreate a binding after `delete f` earlier in the body.
            ctx.eval_function_initializers.push((name.clone(), id));
            return;
        }
        let slot = ctx.declare_local(parent, name);
        if module_level && ctx.is_module {
            ctx.module_function_initializers.push((slot, id));
        } else {
            parent.emit(Instruction::new(Opcode::LdaFunction, id as u16));
            // SetMutableBinding: function declarations are hoisted, so the
            // binding already exists in the function environment (a `Var` slot
            // pre-initialized to `undefined` by `build_locals`). The declaration
            // statement assigns the function value over it — SetMutableBinding,
            // not InitializeBinding (which is one-shot and would reject the
            // already-initialized slot).
            parent.emit(Instruction::new(Opcode::StaLocal, slot));
        }
    }
}

pub(crate) fn is_lexical_block_function(function: &FunctionDecl, strict: bool) -> bool {
    strict || function.is_async || function.is_generator
}

/// BlockDeclarationInstantiation for block-level function declarations. The
/// lexical cells were preallocated and renewed by `enter_block_in_func`; this
/// creates each closure before evaluating any statement in the block, so a
/// textually earlier reference sees the initialized function binding.
pub(crate) fn compile_block_function_initializers(
    items: &[js_syntax::ast::ProgramItem],
    function: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    let strict = ctx.current_strict();
    for item in items {
        let declaration = match item {
            js_syntax::ast::ProgramItem::Stmt(Stmt::Decl(declaration)) => declaration.as_ref(),
            js_syntax::ast::ProgramItem::Decl(declaration) => declaration,
            _ => continue,
        };
        let Decl::Function(declaration) = declaration else {
            continue;
        };
        if !is_lexical_block_function(declaration, strict) {
            continue;
        }
        let Some(name) = declaration.name.as_deref() else {
            continue;
        };
        let id = compile_function_value(
            declaration.span,
            Some(name),
            None,
            &declaration.params,
            FunctionBody::Block(&declaration.body),
            false,
            declaration.is_async,
            declaration.is_generator,
            function,
            ctx,
        );
        let slot = ctx.declare_lexical(function, name);
        function.emit(Instruction::new(Opcode::LdaFunction, id as u16));
        function.emit(Instruction::new(Opcode::InitLocal, slot));
        ctx.preinitialized_block_functions.insert(declaration.span);
    }
}

/// Compile a function body (a `Vec<Stmt>`).
pub(crate) fn compile_stmt_list_body(body: &[Stmt], func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    let items: Vec<_> = body
        .iter()
        .map(|s| js_syntax::ast::ProgramItem::Stmt(s.clone()))
        .collect();
    compile_block(&items, func, ctx, false);
}

/// Compile a function body after its direct FunctionDeclarations have already
/// been instantiated by `compile_direct_function_initializers`.
pub(crate) fn compile_function_stmt_list_body(
    body: &[Stmt],
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    let items: Vec<_> = body
        .iter()
        .filter(|statement| {
            !matches!(statement, Stmt::Decl(declaration) if matches!(declaration.as_ref(), Decl::Function(_)))
        })
        .map(|statement| js_syntax::ast::ProgramItem::Stmt(statement.clone()))
        .collect();
    compile_block(&items, func, ctx, false);
}

/// Extract import attributes from a literal `import(source, options)` options
/// expression of the shape `{ with: { key: "value", ... } }`. Returns `None`
/// for any non-literal form (computed keys, non-string values, spread, or
/// accessor properties) so the caller records the request with no static
/// attributes. Attributes are sorted so source order is not part of request
/// identity.
pub(crate) fn extract_literal_import_attributes(options: Option<&Expr>) -> Option<Vec<(String, String)>> {
    use js_syntax::ast::pat::PropKey;
    let with_expr = match options {
        Some(Expr::Object { props, .. }) => props.iter().find_map(|prop| {
            if prop.computed || !matches!(prop.kind, ObjectPropKind::Init) {
                return None;
            }
            let is_with = match &prop.key {
                PropKey::Ident(name) | PropKey::String(name) => name == "with",
                _ => false,
            };
            if !is_with {
                return None;
            }
            match &prop.value {
                ObjectPropValue::Expr(expr) => Some(expr),
                _ => None,
            }
        }),
        _ => None,
    }?;
    let inner_props = match with_expr {
        Expr::Object { props, .. } => props,
        _ => return None,
    };
    let mut attributes = Vec::new();
    for prop in inner_props {
        if prop.computed || !matches!(prop.kind, ObjectPropKind::Init) {
            return None;
        }
        let key = match &prop.key {
            PropKey::Ident(name) | PropKey::String(name) => name.clone(),
            _ => return None,
        };
        let value = match &prop.value {
            ObjectPropValue::Expr(Expr::Lit(Lit::String(_, raw, _, _))) => raw.clone(),
            _ => return None,
        };
        attributes.push((key, value.as_str().to_string()));
    }
    attributes.sort();
    Some(attributes)
}

/// Compile `try { B } catch(e?) { C } finally? { F }`.
///
/// Emits a `TryBegin` referencing a handler spec (catch_pc + finally_pc,
/// backpatched), the try body, a `TryEnd` on normal exit, the catch clause,
/// and (if present) a finally block ending in `FinallyEnd`.
pub(crate) fn compile_try(
    block: &js_syntax::ast::stmt::TryBlock,
    handler: Option<&js_syntax::ast::stmt::CatchClause>,
    finalizer: Option<&Vec<Stmt>>,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    // TryStatement always applies UpdateEmpty(..., undefined), unlike a plain
    // BlockStatement whose empty completion preserves the surrounding
    // StatementList value.
    func.emit_bare(Opcode::SetCompletionUndefined);
    let spec_idx = func.handlers.len() as u16;
    func.handlers.push(crate::module::HandlerSpec::default());
    func.emit(Instruction::new(Opcode::TryBegin, spec_idx));
    ctx.handler_depth += 1;
    // Try body. This is a lexical BLOCK: a `let`/`const` declared here gets a
    // fresh binding (RenewLocal) exactly like `Stmt::Block`, so a module-level
    // hoisted slot is renewed rather than re-initialized over the
    // already-initialized module cell. The block's direct lexical bindings are
    // pre-allocated so a forward-capturing closure in the body shares the slot.
    let items: Vec<_> = block
        .body
        .iter()
        .map(|s| js_syntax::ast::ProgramItem::Stmt(s.clone()))
        .collect();
    let mut try_lexical = Vec::new();
    collect_scope_lexical(&items, &mut try_lexical, true, ctx.current_strict());
    ctx.enter_block_in_func(func, &try_lexical);
    compile_block(&items, func, ctx, false);
    func.emit_bare(Opcode::TryEnd); // normal try exit → pop handler
    ctx.handler_depth -= 1;
    let jmp_past_catch = emit_placeholder(func, Opcode::Jump);
    ctx.leave_block(func);

    // Catch clause.
    let catch_pc = if handler.is_some() {
        let pc = func.here();
        if let Some(h) = handler {
            // CatchClauseEvaluation starts a fresh completion value; an empty
            // catch must not retain an expression evaluated before the throw.
            func.emit_bare(Opcode::SetCompletionUndefined);
            // The thrown value is on the stack. CatchClauseEvaluation creates
            // a parameter Environment Record first, initializes the pattern in
            // that record, then evaluates the catch Block in a distinct nested
            // lexical environment. Keeping these scopes separate matters when
            // a parameter initializer and the body both close over a
            // same-named outer/body binding.
            let catch_items: Vec<_> = h
                .body
                .iter()
                .map(|s| js_syntax::ast::ProgramItem::Stmt(s.clone()))
                .collect();
            let mut catch_param_lexical = Vec::new();
            if let Some(p) = &h.param {
                let mut param_names = Vec::new();
                collect_pat_bindings(p, &mut param_names);
                for n in param_names {
                    catch_param_lexical.push((n, crate::local::BindingKind::Let));
                }
            }
            ctx.enter_block_in_func(func, &catch_param_lexical);
            if finalizer.is_some() {
                // Exception dispatch re-arms a finally-only handler while the
                // catch body executes.
                ctx.handler_depth += 1;
            }
            match &h.param {
                Some(p) => lower_pattern(p, PatternMode::InitializeBinding, func, ctx),
                None => func.emit_bare(Opcode::Pop),
            }

            let mut catch_body_lexical = Vec::new();
            collect_scope_lexical(
                &catch_items,
                &mut catch_body_lexical,
                true,
                ctx.current_strict(),
            );
            ctx.enter_block_in_func(func, &catch_body_lexical);
            compile_block(&catch_items, func, ctx, false);
            ctx.leave_block(func);
            // Exception dispatch re-arms a finally-only handler while the
            // catch body runs. Normal completion pops it before entering the
            // finalizer; abrupt completion consumes it in the VM.
            if finalizer.is_some() {
                func.emit_bare(Opcode::TryEnd);
                ctx.handler_depth -= 1;
            }
            ctx.leave_block(func);
        }
        Some(pc)
    } else {
        None
    };
    let jmp_to_after = emit_placeholder(func, Opcode::Jump);

    // Finally block (also the join point for normal + caught paths).
    let after_pc = func.here();
    if let Some(fin) = finalizer {
        // A normally-completing finally is discarded and the preceding try /
        // catch completion is restored. An abrupt exit skips the restore and
        // therefore carries the finalizer's own UpdateEmpty value.
        let saved_completion = fresh_temp(func, "finally-completion");
        func.emit_bare(Opcode::LoadCompletionValue);
        func.emit(Instruction::new(Opcode::StaLocal, saved_completion));
        func.emit_bare(Opcode::SetCompletionUndefined);
        let items: Vec<_> = fin
            .iter()
            .map(|s| js_syntax::ast::ProgramItem::Stmt(s.clone()))
            .collect();
        let mut fin_lexical = Vec::new();
        collect_scope_lexical(&items, &mut fin_lexical, true, ctx.current_strict());
        ctx.enter_block_in_func(func, &fin_lexical);
        compile_block(&items, func, ctx, false);
        func.emit(Instruction::new(Opcode::LdaLocal, saved_completion));
        func.emit_bare(Opcode::SetCompletionValue);
        func.emit_bare(Opcode::FinallyEnd);
        ctx.leave_block(func);
    }
    let end = func.here();

    patch(func, jmp_past_catch, after_pc);
    patch(func, jmp_to_after, after_pc);
    func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
        catch_pc,
        finally_pc: if finalizer.is_some() {
            Some(after_pc)
        } else {
            None
        },
    };
    let _ = end;
}

/// Extract the binding pattern from a for-in/of target.
pub(crate) fn for_target_pat(left: &ForTarget) -> &Pat {
    match left {
        ForTarget::Var(d) => {
            // `for (var x of ...)` — single declarator, no init.
            match d.as_ref() {
                Decl::Var { declarations, .. } => &declarations[0].name,
                _ => unreachable!("for-Var target must be a Var declaration"),
            }
        }
        ForTarget::Pat(p) => p,
        // A call target never binds; `assign_for_target` diverts it to the
        // evaluate-then-throw path before reaching here.
        ForTarget::Call(_) => unreachable!("call for-targets bind no pattern"),
    }
}

/// The `AddDisposableResource` operand for a `for...of`/`for...in` target that
/// is a `using`/`await using` declaration: `0` = sync (`using`), `1` = async
/// (`await using`). `None` for an ordinary (`let`/`const`/`var`/pattern) target,
/// which records no resource.
pub(crate) fn for_target_using_operand(target: &ForTarget) -> Option<u16> {
    match target {
        ForTarget::Var(d) => match d.as_ref() {
            Decl::Var { kind, .. } => match kind {
                js_syntax::ast::stmt::VarKind::Using => Some(0),
                js_syntax::ast::stmt::VarKind::AwaitUsing => Some(1),
                _ => None,
            },
            _ => None,
        },
        ForTarget::Pat(_) | ForTarget::Call(_) => None,
    }
}

/// Whether a `for...of`/`for...in` target is a `using`/`await using`
/// declaration (whose per-iteration value is captured as a disposable resource).
pub(crate) fn for_target_is_using(target: &ForTarget) -> bool {
    for_target_using_operand(target).is_some()
}

pub(crate) fn assign_for_target(target: &ForTarget, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    // Per-iteration fresh binding (P0-1 entry-renew model). The head's lexical
    // slot's cell was minted at scope ENTRY (by `enter_block_in_func`'s entry-
    // renew) for the FIRST iteration; each SUBSEQUENT iteration must mint its
    // own fresh cell so a closure captured in one iteration does not see a later
    // iteration's value. `store_binding_ident` (called below via `lower_pattern`)
    // no longer renews at the declaration site, so the renew must happen HERE,
    // immediately before the binding initialization, for every iteration.
    // (Body-internal lexical bindings are renewed by their own block's entry-
    // renew; the head slots are this loop's responsibility.)
    if let ForTarget::Var(boxed) = target {
        for (slot, kind) in collect_for_lexical_slots(boxed.as_ref(), ctx) {
            func.emit(Instruction::new(
                Opcode::RenewLocal,
                crate::pack_renew_local(slot, kind),
            ));
        }
    }
    // A `for (using x of ...)` / `for (using x in ...)` target records the
    // iterated value in the per-iteration disposable scope (the caller must have
    // entered one) before binding it. `AddDisposableResource` reads the value on
    // top of the stack without consuming it; `lower_pattern` then binds it.
    if let Some(operand) = for_target_using_operand(target) {
        func.emit(Instruction::new(Opcode::AddDisposableResource, operand));
    }
    // Annex B web-compat (`for (f() in o)`): evaluate the call for its side
    // effects, discard the value, throw ReferenceError. Reached once per
    // iteration, before the first enumerated key would be bound.
    if let ForTarget::Call(expr) = target {
        compile_expr(expr, func, ctx);
        func.emit_bare(Opcode::Pop);
        func.emit_bare(Opcode::ThrowCallTarget);
        return;
    }
    match target {
        ForTarget::Var(decl) => {
            let mode = match decl.as_ref() {
                Decl::Var {
                    kind: js_syntax::ast::stmt::VarKind::Var,
                    ..
                } => PatternMode::PutValue,
                _ => PatternMode::InitializeBinding,
            };
            lower_pattern(for_target_pat(target), mode, func, ctx);
        }
        ForTarget::Pat(pattern) => lower_pattern(pattern, PatternMode::PutValue, func, ctx),
        // Diverted above (evaluate-then-throw); never reaches the binding path.
        ForTarget::Call(_) => unreachable!("call for-targets never bind"),
    }
}

/// Lower `for (target of iterable) body` via the **iterator protocol**.
///
/// Uses the frozen IterStep/IterValue opcodes and emits one close scope that
/// covers the loop body. `break`, `continue` and `return` from the body all
/// route through an `IterClose` sequence (a non-exhausted iterator is closed
/// exactly once); a throw inside the body is caught, the iterator is closed,
/// and the original exception is re-raised. `for-in` still uses ObjectKeys.
pub(crate) fn compile_for_of(
    left: &ForTarget,
    right: &Expr,
    body: &Stmt,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    target_labels: &[String],
    is_async: bool,
) {
    func.emit_bare(Opcode::SetCompletionUndefined);
    // The whole `for (let x of ...)` is one lexical block. Pre-allocate the
    // head's lexical loop-variable bindings and entry-renew their cells so a
    // forward-capturing closure in the body shares the slot with the per-
    // iteration declarator. Per-iteration fresh cells are produced explicitly
    // (`assign_for_target` renews the head slot before each iteration's
    // binding init), giving each iteration's body closures their own cell.
    let for_head_lexical = collect_for_head_lexical(ForHeadLexical::ForTarget(left));
    ctx.enter_block_in_func(func, &for_head_lexical);
    // For a `for (let/const x of ...)` declaration, tag the (already-hoisted)
    // binding slot with the declaration flavor so the runtime instantiates
    // it in the TDZ (and as immutable for `const`). The hoisting pre-pass
    // interned the slot as `Var`; this re-tags it. Without this, a `const`
    // loop variable would be mutable.
    if let ForTarget::Var(boxed) = left {
        if let Decl::Var {
            kind, declarations, ..
        } = boxed.as_ref()
        {
            let binding_kind = match kind {
                js_syntax::ast::stmt::VarKind::Let => crate::local::BindingKind::Let,
                js_syntax::ast::stmt::VarKind::Const
                | js_syntax::ast::stmt::VarKind::Using
                | js_syntax::ast::stmt::VarKind::AwaitUsing => crate::local::BindingKind::Const,
                js_syntax::ast::stmt::VarKind::Var => crate::local::BindingKind::Var,
            };
            for d in declarations {
                declare_pattern_names_kind(&d.name, func, ctx, binding_kind);
            }
        }
    }
    // Each syntactic loop owns a distinct iterator-record slot. Interning a
    // fixed synthetic name aliases nested for-of loops, so the inner loop
    // overwrites the outer record and prematurely exhausts it.
    let iter = fresh_temp(func, "forof-iter");
    // ITER = GetIterator(right)  (async hint for `for await`)
    compile_expr(right, func, ctx);
    func.emit_bare(if is_async {
        Opcode::GetAsyncIterator
    } else {
        Opcode::GetIterator
    });
    func.emit(Instruction::new(Opcode::StaLocal, iter));

    let start = func.here();
    // IteratorStep: false means [[Done]] (no further next() calls). For
    // `for await` the step is `await iter.next()` then validate + read `done`.
    let step = fresh_temp(func, "forof-step");
    if is_async {
        func.emit(Instruction::new(Opcode::LdaLocal, iter)); // [iterRecord]
        func.emit_bare(Opcode::AsyncIterNext); // [nextRaw]
        func.emit_bare(Opcode::Await); // [nextResult]
        func.emit(Instruction::new(Opcode::StaLocal, step)); // []
        func.emit(Instruction::new(Opcode::LdaLocal, iter)); // [iterRecord]
        func.emit(Instruction::new(Opcode::LdaLocal, step)); // [iterRecord, result]
        func.emit_bare(Opcode::AsyncIterComplete); // [result | false]
    } else {
        func.emit(Instruction::new(Opcode::LdaLocal, iter)); // [iter]
        func.emit_bare(Opcode::IterStep); // [result | false]
    }
    func.emit(Instruction::new(Opcode::StaLocal, step)); // []
    func.emit(Instruction::new(Opcode::LdaLocal, step)); // [result | false]
                                                         // JumpIfFalse pops its operand; reload the saved result below.
    let jmp_end = emit_placeholder(func, Opcode::JumpIfFalse); // []

    // target = IteratorValue(result)
    // IterValue new contract: [iterRecord, result] -> [value]. Carries the
    // iterator record so a value-getter abrupt can mark `[[Done]]` true.
    func.emit(Instruction::new(Opcode::LdaLocal, iter)); // [iterRecord]
    func.emit(Instruction::new(Opcode::LdaLocal, step)); // [iterRecord, result]
    func.emit_bare(if is_async {
        Opcode::AsyncIterValue
    } else {
        Opcode::IterValue
    }); // [value]

    if for_target_is_using(left) {
        // `for (using x of ...)` / `for (await using x of ...)`: each iteration's
        // `using` binding lives for exactly that iteration's body and is disposed
        // when the body exits — normal completion, `continue`, `break`, `return`,
        // or `throw` (ECMA-262 ForIn/OfBodyEvaluation + the using extension).
        //
        // The per-iteration scope is finally-protected so a throw/return disposes
        // it (then closes the iterator). Normal fall-through and `continue` land
        // on a dispose-and-loop sequence; `break` lands on a dispose-and-close
        // sequence. A `break`/`continue` that also crosses a nested disposable
        // scope (e.g. a `using` block inside the body) inline-unwinds those inner
        // scopes at the jump site (see `emit_dispose_unwind`), then lands here,
        // so resources release inner-to-outer exactly once.
        let spec_idx = func.handlers.len() as u16;
        func.handlers.push(crate::module::HandlerSpec::default());
        ctx.dispose_depth += 1;
        func.emit(Instruction::new(Opcode::TryBegin, spec_idx));
        ctx.handler_depth += 1;
        func.emit_bare(Opcode::EnterDisposableScope); // iteration scope
        assign_for_target(left, func, ctx); // [value] → AddDisposableResource + bind

        ctx.push_loop(target_labels, true);
        compile_stmt(body, func, ctx, false);

        // Normal end-of-body and explicit `continue`: pop the iteration handler
        // and dispose this iteration's resources (inner scopes already unwound
        // inline if crossed), then loop. TryEnd precedes DisposeResources so a
        // throwing disposer does not re-enter the still-active handler and hit an
        // already-popped scope.
        let continue_target = func.here();
        func.emit_bare(Opcode::TryEnd);
        func.emit_bare(Opcode::DisposeResources);
        emit_jump(func, Opcode::Jump, start);

        // `break`: pop the iteration handler, dispose this iteration's resources,
        // then close the iterator (resource disposal precedes IteratorClose per
        // spec).
        let break_target = func.here();
        func.emit_bare(Opcode::TryEnd);
        func.emit_bare(Opcode::DisposeResources);
        func.emit(Instruction::new(Opcode::LdaLocal, iter));
        func.emit_bare(if is_async {
            Opcode::AsyncIterClose
        } else {
            Opcode::IterClose
        });
        let break_exit = emit_placeholder(func, Opcode::Jump);

        // Finally (body threw / returned): the VM enters with a pending
        // completion; dispose this iteration's resources, close the iterator,
        // then `FinallyEnd` re-raises / completes the return.
        let finally_pc = func.here();
        func.emit_bare(Opcode::DisposeResources);
        func.emit(Instruction::new(Opcode::LdaLocal, iter));
        func.emit_bare(if is_async {
            Opcode::AsyncIterClose
        } else {
            Opcode::IterClose
        });
        func.emit_bare(Opcode::FinallyEnd);

        let end = func.here();
        patch(func, break_exit, end);
        patch(func, jmp_end, end);
        ctx.pop_loop(func, break_target, continue_target);
        ctx.handler_depth -= 1;
        func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
            catch_pc: None,
            finally_pc: Some(finally_pc),
        };
        ctx.dispose_depth -= 1;
        ctx.leave_block(func);
        return;
    }

    // The protected region includes assignment/initialization of the iteration
    // target: a setter or destructuring PutValue that throws must close the
    // iterator before propagating, just like an abrupt completion in the body.
    let spec_idx = func.handlers.len() as u16;
    func.handlers.push(crate::module::HandlerSpec::default());
    func.emit(Instruction::new(Opcode::TryBegin, spec_idx));
    ctx.handler_depth += 1;
    assign_for_target(left, func, ctx);
    ctx.push_loop(target_labels, true);
    compile_stmt(body, func, ctx, false);

    // Normal end-of-body and explicit `continue`: pop the protected-region
    // handler and jump back to the step. The iterator is NOT closed here — only
    // break/return/throw close it (ForIn/OfBodyEvaluation). Using TryEnd rather
    // than a finally dispatch means a body throw does not land here.
    let continue_target = func.here();
    func.emit_bare(Opcode::TryEnd);
    emit_jump(func, Opcode::Jump, start);

    // `break`: pop the handler, close the iterator (normal completion), then
    // exit. The explicit TryEnd keeps the handler stack consistent because the
    // VM auto-pops a handler only when dispatching an exception to finally. A
    // `for await` close must AWAIT `return()` — use `AsyncIterClose`.
    let break_target = func.here();
    func.emit_bare(Opcode::TryEnd);
    func.emit(Instruction::new(Opcode::LdaLocal, iter));
    func.emit_bare(if is_async {
        Opcode::AsyncIterClose
    } else {
        Opcode::IterClose
    });
    let break_exit = emit_placeholder(func, Opcode::Jump);

    // Finally (body threw): the VM enters with `completion = Some(Throw(thrown))`
    // and the thrown value is NOT on the operand stack. Close the iterator. The
    // close observes the pending throw and suppresses any error raised by
    // `return()` so the original exception wins (IteratorClose precedence) —
    // then `FinallyEnd` re-raises the original throw. A `for await` close
    // AWAITS `return()` first (`AsyncIterClose`), carrying the original Throw
    // completion so a rejected `return()` cannot override it.
    let finally_pc = func.here();
    func.emit(Instruction::new(Opcode::LdaLocal, iter));
    func.emit_bare(if is_async {
        Opcode::AsyncIterClose
    } else {
        Opcode::IterClose
    });
    func.emit_bare(Opcode::FinallyEnd);

    // Real loop exit. Reached by iterator exhaustion (jmp_end — handler never
    // pushed, iterator already [[Done]]) and by `break` via break_target (which
    // popped the handler and closed above). No instructions are emitted here.
    let end = func.here();
    patch(func, break_exit, end);
    patch(func, jmp_end, end);
    ctx.pop_loop(func, break_target, continue_target);
    ctx.handler_depth -= 1;
    func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
        catch_pc: None,
        finally_pc: Some(finally_pc),
    };

    // On normal/done exit the iterator is already exhausted, so no extra close.
    ctx.leave_block(func);
}

/// Lower `for (target in obj) body` over object/array string keys.
pub(crate) fn compile_for_in(
    left: &ForTarget,
    right: &Expr,
    body: &Stmt,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    target_labels: &[String],
) {
    func.emit_bare(Opcode::SetCompletionUndefined);
    // `for (let x in ...)` shares the per-iteration rationale documented on
    // `compile_for_of`: the head's lexical slot is renewed explicitly before
    // each iteration's binding init. Pre-allocate the head's lexical loop-
    // variable bindings (and entry-renew their cells).
    let for_head_lexical = collect_for_head_lexical(ForHeadLexical::ForTarget(left));
    ctx.enter_block_in_func(func, &for_head_lexical);
    // Same lexical-kind tagging as `compile_for_of`: a `for (let/const x in ...)`
    // declaration must start in the TDZ (and be immutable for `const`).
    if let ForTarget::Var(boxed) = left {
        if let Decl::Var {
            kind, declarations, ..
        } = boxed.as_ref()
        {
            let binding_kind = match kind {
                js_syntax::ast::stmt::VarKind::Let => crate::local::BindingKind::Let,
                js_syntax::ast::stmt::VarKind::Const
                | js_syntax::ast::stmt::VarKind::Using
                | js_syntax::ast::stmt::VarKind::AwaitUsing => crate::local::BindingKind::Const,
                js_syntax::ast::stmt::VarKind::Var => crate::local::BindingKind::Var,
            };
            for d in declarations {
                declare_pattern_names_kind(&d.name, func, ctx, binding_kind);
            }
        }
    }
    let object = fresh_temp(func, "forin-object");
    let src = fresh_temp(func, "forin-src");
    let idx = fresh_temp(func, "forin-idx");
    let len = fresh_temp(func, "forin-len");
    let key = fresh_temp(func, "forin-key");
    // Annex B (B.3.7) sloppy `for (var a = init in obj)`: the initializer runs
    // exactly once, BEFORE the enumerated expression is evaluated, assigning
    // over the hoisted `var` binding (which each enumerated key then replaces).
    if let ForTarget::Var(boxed) = left {
        if let Decl::Var { declarations, .. } = boxed.as_ref() {
            for d in declarations {
                if let Some(init) = &d.init {
                    compile_expr(init, func, ctx);
                    let mut names = Vec::new();
                    collect_pat_bindings(&d.name, &mut names);
                    for name in names {
                        let slot = ctx.declare_local(func, &name);
                        func.emit(Instruction::new(Opcode::StaLocal, slot));
                    }
                }
            }
        }
    }
    compile_expr(right, func, ctx);
    func.emit_bare(Opcode::Dup);
    func.emit(Instruction::new(Opcode::StaLocal, object));
    func.emit_bare(Opcode::ObjectKeys);
    func.emit(Instruction::new(Opcode::StaLocal, src));
    func.emit(Instruction::new(Opcode::LdaLocal, src));
    let k = ctx.constants.intern_str("length");
    func.emit(Instruction::new(Opcode::LdaConst, k));
    let ic = func.alloc_ic();
    func.emit(Instruction::new(Opcode::GetProp, ic));
    func.emit(Instruction::new(Opcode::StaLocal, len));
    let zero = ctx.constants.intern_int(0);
    func.emit(Instruction::new(Opcode::LdaConst, zero));
    func.emit(Instruction::new(Opcode::StaLocal, idx));
    let start = func.here();
    func.emit(Instruction::new(Opcode::LdaLocal, idx));
    func.emit(Instruction::new(Opcode::LdaLocal, len));
    func.emit_bare(Opcode::Ge);
    let jmp_end = emit_placeholder(func, Opcode::JumpIfTrue);
    func.emit(Instruction::new(Opcode::LdaLocal, src));
    func.emit(Instruction::new(Opcode::LdaLocal, idx));
    let ic = func.alloc_ic();
    func.emit(Instruction::new(Opcode::GetProp, ic));
    func.emit(Instruction::new(Opcode::StaLocal, key));
    // EnumerateObjectProperties snapshots candidate keys, but a property
    // deleted before its turn must not be yielded. Recheck the live object
    // (including its current prototype chain) immediately before binding.
    func.emit(Instruction::new(Opcode::LdaLocal, key));
    func.emit(Instruction::new(Opcode::LdaLocal, object));
    func.emit_bare(Opcode::In);
    let jmp_deleted = emit_placeholder(func, Opcode::JumpIfFalse);
    func.emit(Instruction::new(Opcode::LdaLocal, key));

    if for_target_is_using(left) {
        // `for (using x in ...)`: per-iteration disposable scope, disposed on
        // normal fall-through / continue / break / return / throw. for-in has no
        // iterator to close (the index scan just stops), so the disposal
        // sequences are the whole of the per-iteration close.
        let spec_idx = func.handlers.len() as u16;
        func.handlers.push(crate::module::HandlerSpec::default());
        ctx.dispose_depth += 1;
        func.emit(Instruction::new(Opcode::TryBegin, spec_idx));
        ctx.handler_depth += 1;
        func.emit_bare(Opcode::EnterDisposableScope);
        assign_for_target(left, func, ctx);

        ctx.push_loop(target_labels, true);
        compile_stmt(body, func, ctx, false);
        let continue_target = func.here();
        func.emit_bare(Opcode::TryEnd);
        func.emit_bare(Opcode::DisposeResources);
        // A deleted snapshot key never entered the per-iteration disposable
        // scope, so it must skip the close sequence and continue at the
        // shared index update.
        let update_target = func.here();
        patch(func, jmp_deleted, update_target);
        // Advance the index.
        let one = ctx.constants.intern_int(1);
        func.emit(Instruction::new(Opcode::LdaLocal, idx));
        func.emit(Instruction::new(Opcode::LdaConst, one));
        func.emit_bare(Opcode::Add);
        func.emit(Instruction::new(Opcode::StaLocal, idx));
        emit_jump(func, Opcode::Jump, start);

        let break_target = func.here();
        func.emit_bare(Opcode::TryEnd);
        func.emit_bare(Opcode::DisposeResources);
        let break_exit = emit_placeholder(func, Opcode::Jump);

        let finally_pc = func.here();
        func.emit_bare(Opcode::DisposeResources);
        func.emit_bare(Opcode::FinallyEnd);

        let end = func.here();
        patch(func, break_exit, end);
        patch(func, jmp_end, end);
        ctx.pop_loop(func, break_target, continue_target);
        ctx.handler_depth -= 1;
        func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
            catch_pc: None,
            finally_pc: Some(finally_pc),
        };
        ctx.dispose_depth -= 1;
        ctx.leave_block(func);
        return;
    }

    assign_for_target(left, func, ctx);
    ctx.push_loop(target_labels, true);
    compile_stmt(body, func, ctx, false);
    let update_target = func.here();
    patch(func, jmp_deleted, update_target);
    let one = ctx.constants.intern_int(1);
    func.emit(Instruction::new(Opcode::LdaLocal, idx));
    func.emit(Instruction::new(Opcode::LdaConst, one));
    func.emit_bare(Opcode::Add);
    func.emit(Instruction::new(Opcode::StaLocal, idx));
    emit_jump(func, Opcode::Jump, start);
    let end = func.here();
    ctx.pop_loop(func, end, update_target);
    patch(func, jmp_end, end);
    ctx.leave_block(func);
}
