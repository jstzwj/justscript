//! 语句编译域：块/语句分发/声明/函数声明提升/try/for-of/for-in 与 for 目标辅助（阶段 5 从原 compiler.rs 机械搬出）
//!
//! 阶段 10 寄存器化：控制流的条件值由 `JumpIf*`（读不消耗）消费，语句边界
//! 以 `free_to` 复位水位；循环临时（for-of 的 iter/step、for-in 的
//! object/src/len/idx/key、finally 的 saved completion）从 `fresh_temp` 局部
//! 全部改为**钉住寄存器**——跨 TryBegin/回边存活由 def-use 位图验证。
//!
//! `TryBegin` 的 handler spec 在回填时携带 `catch_reg`（try 入口水位处的首
//! 寄存器）：VM 把 thrown 值写入该寄存器后进 catch 体，`lower_pattern` 按
//! "值在 r[freereg-1] 被消费"契约直接吃掉它。finally-only handler 无 catch
//! 落点，`catch_reg` 填 0。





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
    func: &mut FuncEmitter,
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
        ctx.dispose_depth += 1;
        func.e2(Opcode::TryBegin, spec_idx, 0);
        ctx.handler_depth += 1;
        func.e0(Opcode::EnterDisposableScope);
        for item in items {
            match item {
                js_syntax::ast::ProgramItem::Stmt(s) => compile_stmt(s, func, ctx, top_level),
                js_syntax::ast::ProgramItem::Decl(d) => compile_decl(d, func, ctx, top_level),
            }
        }
        ctx.dispose_depth -= 1;
        ctx.handler_depth -= 1;
        func.e0(Opcode::TryEnd); // normal exit → pop the handler
        let dispose_pc = func.code.len();
        func.e0(Opcode::DisposeResources);
        func.e0(Opcode::FinallyEnd);
        func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
            catch_pc: None,
            finally_pc: Some(dispose_pc as u16),
            catch_reg: 0,
        };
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

pub(crate) fn compile_stmt(stmt: &Stmt, func: &mut FuncEmitter, ctx: &mut CompilerCtx, top_level: bool) {
    compile_stmt_with_labels(stmt, func, ctx, top_level, &[]);
}

pub(crate) fn compile_stmt_with_labels(
    stmt: &Stmt,
    func: &mut FuncEmitter,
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
            // compiled in discard form there (no value round-trip).
            if func.is_script_main {
                let base = func.freereg();
                compile_expr(expr, func, ctx);
                func.e1(Opcode::SetCompletionValue, func.freereg() - 1);
                func.free_to(base);
            } else {
                compile_expr_discard(expr, func, ctx);
            }
        }
        Stmt::Return { arg, .. } => {
            let base = func.freereg();
            let w;
            match arg {
                Some(e) => {
                    compile_expr(e, func, ctx);
                    w = func.freereg() - 1;
                    // AsyncGeneratorStart awaits the value of an explicit
                    // ReturnStatement expression. An absent expression (and
                    // implicit fall-through) returns undefined directly and
                    // therefore intentionally does not take this extra turn.
                    if func.is_async && func.is_generator {
                        func.e2(Opcode::AsyncGeneratorAwaitReturn, w, w);
                    }
                }
                None => {
                    w = base;
                    func.e1(Opcode::LdaUndefined, w);
                    func.produced(w);
                }
            }
            func.e1(Opcode::Return, w);
            func.free_to(base);
        }
        Stmt::Decl(d) => compile_decl(d, func, ctx, false),
        Stmt::If {
            test, cons, alt, ..
        } => {
            if func.is_script_main {
                func.e0(Opcode::SetCompletionUndefined);
            }
            let w = func.freereg();
            compile_expr(test, func, ctx);
            let jmp_false =
                emit_jump_placeholder(func, Opcode::JumpIfFalse, func.freereg() - 1);
            // JumpIf* reads without consuming, but the condition value is dead
            // after the branch — release the register before the bodies so
            // they allocate from `w` upward.
            func.free_to(w);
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
                func.e0(Opcode::SetCompletionUndefined);
            }
            let start = func.here();
            let w = func.freereg();
            compile_expr(test, func, ctx);
            let jmp_end =
                emit_jump_placeholder(func, Opcode::JumpIfFalse, func.freereg() - 1);
            func.free_to(w);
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
                func.e0(Opcode::SetCompletionUndefined);
            }
            let start = func.here();
            ctx.push_loop(target_labels, true);
            compile_stmt(body, func, ctx, false);
            let test_target = func.here();
            let w = func.freereg();
            compile_expr(test, func, ctx);
            func.e2(Opcode::JumpIfTrue, start, func.freereg() - 1);
            func.free_to(w);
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
                func.e0(Opcode::SetCompletionUndefined);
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
                func.e2(Opcode::TryBegin, spec_idx, 0);
                ctx.handler_depth += 1;
                func.e0(Opcode::EnterDisposableScope);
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
                    let w = func.freereg();
                    func.e2(Opcode::LdaLocal, w, slot);
                    func.produced(w);
                    func.e2(Opcode::RenewLocal, slot, kind.as_u8() as u16);
                    func.e2(Opcode::InitLocal, slot, w);
                    func.free_to(w);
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
                    let w = func.freereg();
                    compile_expr(t, func, ctx);
                    let j =
                        emit_jump_placeholder(func, Opcode::JumpIfFalse, func.freereg() - 1);
                    func.free_to(w);
                    Some(j)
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
                    let w = func.freereg();
                    func.e2(Opcode::LdaLocal, w, slot);
                    func.produced(w);
                    func.e2(Opcode::RenewLocal, slot, kind.as_u8() as u16);
                    func.e2(Opcode::InitLocal, slot, w);
                    func.free_to(w);
                }
            }
            if let Some(u) = update {
                // The update expression's value is grammatically discarded
                // (even in `<main>`): side-effect-only form.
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
                func.e0(Opcode::TryEnd);
                let dispose_pc = func.code.len();
                func.e0(Opcode::DisposeResources);
                func.e0(Opcode::FinallyEnd);
                func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
                    catch_pc: None,
                    finally_pc: Some(dispose_pc as u16),
                    catch_reg: 0,
                };
            }
            ctx.leave_block(func);
        }
        Stmt::Switch { disc, cases, .. } => {
            if func.is_script_main {
                func.e0(Opcode::SetCompletionUndefined);
            }
            // ECMA-262: a `switch` evaluates the discriminant in the OUTER
            // (lexically enclosing) environment, then creates ONE shared
            // CaseBlock environment for all case-clause lexical declarations,
            // THEN evaluates case expressions and bodies inside it. The
            // discriminant is pinned in a register (spanning the comparison
            // chain and the CaseBlock environment) — registers cross scope
            // frames freely, so no scratch local is needed.
            let disc_base = func.freereg();
            compile_expr(disc, func, ctx); // disc@r_disc_base (pinned)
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
            // discriminant stays in its pinned register (readable through the
            // block frame — registers are function-scoped).
            let mut case_jumps = Vec::new();
            let mut default_idx: Option<usize> = None;
            for (i, c) in cases.iter().enumerate() {
                if let Some(t) = &c.test {
                    let w = func.freereg();
                    compile_expr(t, func, ctx); // t@freereg-1
                    let w = func.freereg() - 1;
                    func.e3(Opcode::StrictEq, w, disc_base, w); // eq 覆写 t 槽
                    let j = emit_jump_placeholder(func, Opcode::JumpIfTrue, w);
                    func.free_to(w);
                    case_jumps.push((i, j));
                } else {
                    default_idx = Some(i);
                }
            }
            // No match: jump to default (or end).
            let jmp_default = emit_placeholder(func, Opcode::Jump);
            func.free_to(disc_base); // 比较链结束，discriminants 寄存器释放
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
            let base = func.freereg();
            compile_expr(arg, func, ctx);
            func.e1(Opcode::Throw, func.freereg() - 1);
            func.free_to(base);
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
            let base = func.freereg();
            compile_expr(obj, func, ctx);
            func.e1(Opcode::EnterWith, func.freereg() - 1);
            func.free_to(base);
            // WithStatement applies UpdateEmpty to the body's completion. An
            // empty body therefore produces undefined instead of inheriting a
            // preceding StatementList value.
            func.e0(Opcode::SetCompletionUndefined);

            // Restoring the lexical environment is unconditional. Model that
            // obligation as a finally-only protected region so throw, return,
            // break, and continue all remove the object Environment Record.
            // A control-flow jump whose target remains inside the with body
            // does not cross this handler and therefore keeps the environment.
            let spec_idx = func.handlers.len() as u16;
            func.handlers.push(crate::module::HandlerSpec::default());
            func.e2(Opcode::TryBegin, spec_idx, 0);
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
            func.e0(Opcode::TryEnd);
            func.e0(Opcode::LeaveWith);
            let jump_end = emit_placeholder(func, Opcode::Jump);

            let finally_pc = func.here();
            func.e0(Opcode::LeaveWith);
            func.e0(Opcode::FinallyEnd);
            let end = func.here();
            patch(func, jump_end, end);
            func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
                catch_pc: None,
                finally_pc: Some(finally_pc),
                catch_reg: 0,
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
    func: &mut FuncEmitter,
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
                // resource. `AddDisposableResource` reads the value in the
                // initializer-result register WITHOUT consuming it (a=src 读不
                // 消耗, b: 0=sync 1=async)，so `lower_pattern` still binds it.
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
                    let base = func.freereg();
                    if let Pat::Ident { name, .. } = &d.name {
                        compile_named_evaluation(init, name, func, ctx);
                    } else {
                        compile_expr(init, func, ctx);
                    }
                    let w = func.freereg() - 1; // value@r_w
                    if is_using {
                        func.e2(Opcode::AddDisposableResource, w, dispose_kind_operand);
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
                    let w = func.freereg();
                    func.e1(Opcode::LdaUndefined, w);
                    func.produced(w);
                    if is_using {
                        func.e2(Opcode::AddDisposableResource, w, dispose_kind_operand);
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
            let base = func.freereg();
            compile_class_definition(
                c.span,
                c.name.as_deref(),
                c.name.as_deref(),
                &c.body,
                c.superclass.as_deref(),
                func,
                ctx,
            );
            let w = func.freereg() - 1; // class value@r_w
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
                    func.e2(Opcode::InitGlobalLexical, idx, w);
                } else {
                    func.e2(Opcode::InitLocal, name_slot.unwrap(), w);
                }
            }
            func.free_to(w);
        }
        Decl::Import { .. } => {}
        Decl::Export { spec, .. } => match spec {
            ExportSpec::Named { .. } | ExportSpec::All { .. } | ExportSpec::ReExport { .. } => {}
            ExportSpec::Decl(inner) => compile_decl(inner, func, ctx, module_level),
            ExportSpec::Default(expr) => {
                let w = func.freereg();
                compile_named_evaluation(expr, "default", func, ctx);
                // The `*default*` export binding is lexical.
                let slot = ctx.declare_lexical(func, crate::module::DEFAULT_EXPORT_LOCAL);
                func.e2(Opcode::InitLocal, slot, w);
                func.free_to(w);
            }
            ExportSpec::DefaultDecl(inner) => compile_default_decl(inner, func, ctx, module_level),
        },
    }
    func.annotate_since(start_pc, decl.span());
}

pub(crate) fn compile_default_decl(
    decl: &Decl,
    func: &mut FuncEmitter,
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
                let w = func.freereg();
                func.e2(Opcode::LdaFunction, w, id as u16);
                func.produced(w);
                func.e2(Opcode::InitLocal, slot, w);
                func.free_to(w);
            }
        }
        Decl::Class(class) if class.name.is_none() => {
            let base = func.freereg();
            compile_class_definition(
                class.span,
                None,
                Some("default"),
                &class.body,
                class.superclass.as_deref(),
                func,
                ctx,
            );
            let w = func.freereg() - 1; // class@r_w
            let slot = ctx.declare_lexical(func, crate::module::DEFAULT_EXPORT_LOCAL);
            func.e2(Opcode::InitLocal, slot, w);
            func.free_to(base);
        }
        _ => compile_decl(decl, func, ctx, module_level),
    }
}

pub(crate) fn compile_function_decl(
    f: &FunctionDecl,
    parent: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
    module_level: bool,
) {
    if ctx.preinitialized_block_functions.remove(&f.span) {
        let scope = ctx.current_function_scope_idx();
        if ctx.scopes[scope].legacy_copies.remove(&f.span) {
            // Annex B.3.2 copies the current block binding at the original
            // declaration site, independently of ordinary name resolution.
            let name = f.name.as_deref().expect("named block declaration");
            let reg = parent.freereg();
            let slot = ctx.declare_lexical(parent, name);
            parent.e2(Opcode::LdaLocal, reg, slot);
            parent.produced(reg);
            if let Some(&var) = ctx.scopes[scope].locals.get(name) {
                parent.e2(Opcode::StaLocal, var, reg);
            } else if let Some(upvalue) = ctx.resolve_upvalue(name) {
                parent.e2(Opcode::StaUpvalue, upvalue, reg);
            } else {
                let idx = ctx.constants.intern_str(name);
                parent.e2(Opcode::SetGlobal, idx, reg);
            }
            parent.free_to(reg);
        }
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
            let w = parent.freereg();
            parent.e2(Opcode::LdaFunction, w, id as u16);
            parent.produced(w);
            // SetMutableBinding: function declarations are hoisted, so the
            // binding already exists in the function environment (a `Var` slot
            // pre-initialized to `undefined` by `build_locals`). The declaration
            // statement assigns the function value over it — SetMutableBinding,
            // not InitializeBinding (which is one-shot and would reject the
            // already-initialized slot).
            parent.e2(Opcode::StaLocal, slot, w);
            parent.free_to(w);
        }
    }
}

/// BlockDeclarationInstantiation creates mutable lexical functions even
/// for sloppy ordinary declarations. In duplicate groups the last wins.
pub(crate) fn compile_block_function_initializers(
    items: &[js_syntax::ast::ProgramItem],
    function: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    let mut initialized = std::collections::HashSet::new();
    for item in items {
        let declaration = match item {
            js_syntax::ast::ProgramItem::Stmt(statement) => {
                let Stmt::Decl(declaration) = unlabelled(statement) else {
                    continue;
                };
                declaration.as_ref()
            }
            js_syntax::ast::ProgramItem::Decl(declaration) => declaration,
            _ => continue,
        };
        let Decl::Function(declaration) = declaration else {
            continue;
        };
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
        let w = function.freereg();
        function.e2(Opcode::LdaFunction, w, id as u16);
        function.produced(w);
        let store = if initialized.insert(slot) { Opcode::InitLocal } else { Opcode::StaLocal };
        function.e2(store, slot, w);
        function.free_to(w);
        ctx.preinitialized_block_functions.insert(declaration.span);
    }
}

/// Compile a function body (a `Vec<Stmt>`).
pub(crate) fn compile_stmt_list_body(body: &[Stmt], func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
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
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    let items: Vec<_> = body
        .iter()
        .filter(|statement| {
            !matches!(unlabelled(statement), Stmt::Decl(declaration) if matches!(declaration.as_ref(), Decl::Function(_)))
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
/// Emits a `TryBegin` referencing a handler spec (catch_pc + finally_pc +
/// catch_reg, backpatched), the try body, a `TryEnd` on normal exit, the catch
/// clause, and (if present) a finally block ending in `FinallyEnd`.
///
/// 寄存器布局：`catch_reg` = try 入口水位（`try_entry`）。VM 派发异常时把
/// thrown 值写进 `r[try_entry]` 再跳 catch_pc，catch 体的 pattern 绑定按
/// "值在 r[freereg-1] 被消费"契约直接吃它（无 param 则编译期直接不呈现）。
/// finally 的 saved completion 钉在一个寄存器上（旧版为 fresh_temp 局部）。
pub(crate) fn compile_try(
    block: &js_syntax::ast::stmt::TryBlock,
    handler: Option<&js_syntax::ast::stmt::CatchClause>,
    finalizer: Option<&Vec<Stmt>>,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    // TryStatement always applies UpdateEmpty(..., undefined), unlike a plain
    // BlockStatement whose empty completion preserves the surrounding
    // StatementList value.
    func.e0(Opcode::SetCompletionUndefined);
    let spec_idx = func.handlers.len() as u16;
    func.handlers.push(crate::module::HandlerSpec::default());
    let try_entry = func.freereg();
    func.e2(Opcode::TryBegin, spec_idx, 0);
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
    func.e0(Opcode::TryEnd); // normal try exit → pop handler
    ctx.handler_depth -= 1;
    let jmp_past_catch = emit_placeholder(func, Opcode::Jump);
    ctx.leave_block(func);

    // Catch clause.
    let catch_pc = if handler.is_some() {
        let pc = func.here();
        if let Some(h) = handler {
            // CatchClauseEvaluation starts a fresh completion value; an empty
            // catch must not retain an expression evaluated before the throw.
            func.e0(Opcode::SetCompletionUndefined);
            // The thrown value is in `r[try_entry]` (VM wrote it via
            // catch_reg). CatchClauseEvaluation creates a parameter
            // Environment Record first, initializes the pattern in that
            // record, then evaluates the catch Block in a distinct nested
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
            ctx.scopes.last_mut().unwrap().simple_catch = matches!(&h.param, Some(Pat::Ident { .. }));
            if finalizer.is_some() {
                // Exception dispatch re-arms a finally-only handler while the
                // catch body executes.
                ctx.handler_depth += 1;
            }
            match &h.param {
                // 值在 r[freereg-1] 被消费：先把 thrown 呈现为"栈顶"。
                Some(p) => {
                    func.produced(try_entry);
                    lower_pattern(p, PatternMode::InitializeBinding, func, ctx);
                }
                // 无 param：旧栈机的 Pop 消失——值直接不呈现。
                None => {}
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
                func.e0(Opcode::TryEnd);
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
        // therefore carries the finalizer's own UpdateEmpty value. The saved
        // completion is pinned in a register (function-scoped — the finalizer's
        // block frame does not shadow it).
        // This boundary owns the incoming abrupt completion while the
        // finalizer executes. A break or continue leaving it must pop it.
        func.e0(Opcode::FinallyBegin);
        ctx.handler_depth += 1;
        let saved = func.freereg();
        func.e1(Opcode::LoadCompletionValue, saved);
        func.produced(saved);
        func.e0(Opcode::SetCompletionUndefined);
        let items: Vec<_> = fin
            .iter()
            .map(|s| js_syntax::ast::ProgramItem::Stmt(s.clone()))
            .collect();
        let mut fin_lexical = Vec::new();
        collect_scope_lexical(&items, &mut fin_lexical, true, ctx.current_strict());
        ctx.enter_block_in_func(func, &fin_lexical);
        compile_block(&items, func, ctx, false);
        func.e1(Opcode::SetCompletionValue, saved);
        func.free_to(saved);
        ctx.handler_depth -= 1;
        func.e0(Opcode::TryEnd);
        func.e0(Opcode::FinallyEnd);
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
        catch_reg: try_entry,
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
/// (`await using`). `None` for an ordinary (`let`/`const`/var`/pattern`) target,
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

/// Bind the per-iteration value. Contract: the iteration value sits in
/// `r[freereg-1]` on entry and is CONSUMED (freereg -= 1) by the pattern
/// lowering below.
pub(crate) fn assign_for_target(target: &ForTarget, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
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
            func.e2(Opcode::RenewLocal, slot, kind.as_u8() as u16);
        }
    }
    // A `for (using x of ...)` / `for (using x in ...)` target records the
    // iterated value in the per-iteration disposable scope (the caller must have
    // entered one) before binding it. `AddDisposableResource` reads the value in
    // r[freereg-1] without consuming it (a=src, b: 0=sync 1=async);
    // `lower_pattern` then binds it.
    if let Some(kind) = for_target_using_operand(target) {
        let w = func.freereg() - 1;
        func.e2(Opcode::AddDisposableResource, w, kind);
    }
    // Annex B web-compat (`for (f() in o)`): evaluate the call for its side
    // effects, discard the value, throw ReferenceError. Reached once per
    // iteration, before the first enumerated key would be bound.
    if let ForTarget::Call(expr) = target {
        let w = func.freereg();
        compile_expr(expr, func, ctx); // value@r_w（ callee 已运行）
        func.e1(Opcode::ThrowCallTarget, w);
        func.free_to(w);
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
///
/// 寄存器布局（钉住，跨回边/TryBegin 存活）：`iter@base`（GetIterator 覆写
/// iterable 槽）、`step@base+1`（IterStep 的 result|false，IterValue 的 value
/// 覆写同槽）。迭代值由 `assign_for_target` 消费 step 槽。
pub(crate) fn compile_for_of(
    left: &ForTarget,
    right: &Expr,
    body: &Stmt,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
    target_labels: &[String],
    is_async: bool,
) {
    func.e0(Opcode::SetCompletionUndefined);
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
    // ITER = GetIterator(right)  (async hint for `for await`)
    let base = func.freereg();
    compile_expr(right, func, ctx); // iterable@base
    let iter = base;
    func.e2(
        if is_async {
            Opcode::GetAsyncIterator
        } else {
            Opcode::GetIterator
        },
        iter,
        base,
    ); // iterator record 覆写 iterable 槽
    let step = func.reserve(1); // step@base+1（produced）

    let start = func.here();
    // IteratorStep: false means [[Done]] (no further next() calls). For
    // `for await` the step is `await iter.next()` then validate + read `done`.
    if is_async {
        func.e2(Opcode::AsyncIterNext, step, iter); // promise@step
        func.e2(Opcode::Await, step, step); // awaited result 覆写
        func.e3(Opcode::AsyncIterComplete, step, iter, step); // result|false 覆写
    } else {
        func.e2(Opcode::IterStep, step, iter); // result|false@step
    }
    // JumpIfFalse reads `step` without consuming it (false = exhausted).
    let jmp_end = emit_jump_placeholder(func, Opcode::JumpIfFalse, step);

    // target = IteratorValue(result)
    // IterValue new contract: (dst, record, result) — carries the iterator
    // record so a value-getter abrupt can mark `[[Done]]` true.
    func.e3(
        if is_async {
            Opcode::AsyncIterValue
        } else {
            Opcode::IterValue
        },
        step,
        iter,
        step,
    ); // value 覆写 step 槽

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
        func.e2(Opcode::TryBegin, spec_idx, 0);
        ctx.handler_depth += 1;
        func.e0(Opcode::EnterDisposableScope); // iteration scope
        assign_for_target(left, func, ctx); // value@step → AddDisposableResource + bind（消费）

        ctx.push_loop(target_labels, true);
        compile_stmt(body, func, ctx, false);

        // Normal end-of-body and explicit `continue`: pop the iteration handler
        // and dispose this iteration's resources (inner scopes already unwound
        // inline if crossed), then loop. TryEnd precedes DisposeResources so a
        // throwing disposer does not re-enter the still-active handler and hit an
        // already-popped scope.
        let continue_target = func.here();
        func.e0(Opcode::TryEnd);
        func.e0(Opcode::DisposeResources);
        emit_jump(func, Opcode::Jump, start);

        // `break`: pop the iteration handler, dispose this iteration's resources,
        // then close the iterator (resource disposal precedes IteratorClose per
        // spec).
        let break_target = func.here();
        func.e0(Opcode::TryEnd);
        func.e0(Opcode::DisposeResources);
        func.e1(
            if is_async {
                Opcode::AsyncIterClose
            } else {
                Opcode::IterClose
            },
            iter,
        );
        let break_exit = emit_placeholder(func, Opcode::Jump);

        // Finally (body threw / returned): the VM enters with a pending
        // completion; dispose this iteration's resources, close the iterator,
        // then `FinallyEnd` re-raises / completes the return.
        let finally_pc = func.here();
        func.e0(Opcode::DisposeResources);
        func.e1(
            if is_async {
                Opcode::AsyncIterClose
            } else {
                Opcode::IterClose
            },
            iter,
        );
        func.e0(Opcode::FinallyEnd);

        let end = func.here();
        patch(func, break_exit, end);
        patch(func, jmp_end, end);
        ctx.pop_loop(func, break_target, continue_target);
        ctx.handler_depth -= 1;
        func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
            catch_pc: None,
            finally_pc: Some(finally_pc),
            catch_reg: 0,
        };
        ctx.dispose_depth -= 1;
        func.free_to(base);
        ctx.leave_block(func);
        return;
    }

    // The protected region includes assignment/initialization of the iteration
    // target: a setter or destructuring PutValue that throws must close the
    // iterator before propagating, just like an abrupt completion in the body.
    let spec_idx = func.handlers.len() as u16;
    func.handlers.push(crate::module::HandlerSpec::default());
    func.e2(Opcode::TryBegin, spec_idx, 0);
    ctx.handler_depth += 1;
    assign_for_target(left, func, ctx); // 消费 value@step
    ctx.push_loop(target_labels, true);
    compile_stmt(body, func, ctx, false);

    // Normal end-of-body and explicit `continue`: pop the protected-region
    // handler and jump back to the step. The iterator is NOT closed here — only
    // break/return/throw close it (ForIn/OfBodyEvaluation). Using TryEnd rather
    // than a finally dispatch means a body throw does not land here.
    let continue_target = func.here();
    func.e0(Opcode::TryEnd);
    emit_jump(func, Opcode::Jump, start);

    // `break`: pop the handler, close the iterator (normal completion), then
    // exit. The explicit TryEnd keeps the handler stack consistent because the
    // VM auto-pops a handler only when dispatching an exception to finally. A
    // `for await` close must AWAIT `return()` — use `AsyncIterClose`.
    let break_target = func.here();
    func.e0(Opcode::TryEnd);
    func.e1(
        if is_async {
            Opcode::AsyncIterClose
        } else {
            Opcode::IterClose
        },
        iter,
    );
    let break_exit = emit_placeholder(func, Opcode::Jump);

    // Finally (body threw): the VM enters with `completion = Some(Throw(thrown))`
    // held in the frame (NOT in a register). Close the iterator. The close
    // observes the pending throw and suppresses any error raised by
    // `return()` so the original exception wins (IteratorClose precedence) —
    // then `FinallyEnd` re-raises the original throw. A `for await` close
    // AWAITS `return()` first (`AsyncIterClose`), carrying the original Throw
    // completion so a rejected `return()` cannot override it.
    let finally_pc = func.here();
    func.e1(
        if is_async {
            Opcode::AsyncIterClose
        } else {
            Opcode::IterClose
        },
        iter,
    );
    func.e0(Opcode::FinallyEnd);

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
        catch_reg: 0,
    };

    // On normal/done exit the iterator is already exhausted, so no extra close.
    func.free_to(base);
    ctx.leave_block(func);
}

/// Lower `for (target in obj) body` over object/array string keys.
///
/// 寄存器布局（钉住）：`object@base`（枚举对象，`in` 活性重检查用）、
/// `src@base+1`（ObjectKeys 快照数组）、`len@base+2`、`idx@base+3`、
/// `key@base+4`（每迭代的枚举键，交给 `assign_for_target` 消费）。比较与
/// `in` 的瞬时结果从 `freereg` 分配（key 被消费后复用其槽）。
pub(crate) fn compile_for_in(
    left: &ForTarget,
    right: &Expr,
    body: &Stmt,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
    target_labels: &[String],
) {
    func.e0(Opcode::SetCompletionUndefined);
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
    // Annex B.3.7 permits one var binding identifier with an initializer.
    // Assign it exactly once before the enumerable expression, even if the
    // loop body never runs. The binding may be a global or an eval binding.
    if let ForTarget::Var(decl) = left {
        if let Decl::Var { declarations, .. } = decl.as_ref() {
            for d in declarations {
                if let (Pat::Ident { name, .. }, Some(init)) = (&d.name, &d.init) {
                    let base = func.freereg();
                    let target = prepare_identifier_target(name, func, ctx);
                    compile_named_evaluation(init, name, func, ctx);
                    put_prepared_assignment(target, func, ctx);
                    func.free_to(base);
                }
            }
        }
    }
    // 先求枚举对象（值落 freereg 处），再钉住 [src..key] 区。
    let object_base = func.freereg();
    compile_expr(right, func, ctx); // 对象值@object_base
    let object = object_base;
    func.reserve(4);
    let src = object + 1;
    let len = object + 2;
    let idx = object + 3;
    let key = object + 4;
    func.e2(Opcode::ObjectKeys, src, object); // 快照数组 @src，包装后的接收者保留在 object
    let len_k = ctx.constants.intern_str("length");
    func.e3(Opcode::GetNamedProp, len, src, len_k); // len = src.length
    let zero = ctx.constants.intern_int(0);
    func.e2(Opcode::LdaConst, idx, zero);
    let start = func.here();
    // idx >= len → exhausted?
    let tmp = func.freereg();
    func.e3(Opcode::Ge, tmp, idx, len);
    func.produced(tmp);
    let jmp_end = emit_jump_placeholder(func, Opcode::JumpIfTrue, tmp);
    func.free_to(tmp);
    // key = src[idx]
    func.e3(Opcode::GetProp, key, src, idx);
    // EnumerateObjectProperties snapshots candidate keys, but a property
    // deleted before its turn must not be yielded. Recheck the live object
    // (including its current prototype chain) immediately before binding.
    let tmp = func.freereg();
    func.e3(Opcode::In, tmp, object, key);
    func.produced(tmp);
    let jmp_deleted = emit_jump_placeholder(func, Opcode::JumpIfFalse, tmp);
    func.free_to(tmp);
    // 此刻 key@freereg-1 呈现给 assign_for_target。

    if for_target_is_using(left) {
        // `for (using x in ...)`: per-iteration disposable scope, disposed on
        // normal fall-through / continue / break / return / throw. for-in has no
        // iterator to close (the index scan just stops), so the disposal
        // sequences are the whole of the per-iteration close.
        let spec_idx = func.handlers.len() as u16;
        func.handlers.push(crate::module::HandlerSpec::default());
        ctx.dispose_depth += 1;
        func.e2(Opcode::TryBegin, spec_idx, 0);
        ctx.handler_depth += 1;
        func.e0(Opcode::EnterDisposableScope);
        assign_for_target(left, func, ctx);

        ctx.push_loop(target_labels, true);
        compile_stmt(body, func, ctx, false);
        let continue_target = func.here();
        func.e0(Opcode::TryEnd);
        func.e0(Opcode::DisposeResources);
        // A deleted snapshot key never entered the per-iteration disposable
        // scope, so it must skip the close sequence and continue at the
        // shared index update.
        let update_target = func.here();
        patch(func, jmp_deleted, update_target);
        // Advance the index.
        let w = func.freereg();
        let one = ctx.constants.intern_int(1);
        func.e2(Opcode::LdaConst, w, one);
        func.produced(w); // 同普通分支：high_water 记录，防越界。
        func.e3(Opcode::Add, idx, idx, w);
        func.free_to(w);
        emit_jump(func, Opcode::Jump, start);

        let break_target = func.here();
        func.e0(Opcode::TryEnd);
        func.e0(Opcode::DisposeResources);
        let break_exit = emit_placeholder(func, Opcode::Jump);

        let finally_pc = func.here();
        func.e0(Opcode::DisposeResources);
        func.e0(Opcode::FinallyEnd);

        let end = func.here();
        patch(func, break_exit, end);
        patch(func, jmp_end, end);
        ctx.pop_loop(func, break_target, continue_target);
        ctx.handler_depth -= 1;
        func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
            catch_pc: None,
            finally_pc: Some(finally_pc),
            catch_reg: 0,
        };
        ctx.dispose_depth -= 1;
        func.free_to(object);
        ctx.leave_block(func);
        return;
    }

    assign_for_target(left, func, ctx);
    ctx.push_loop(target_labels, true);
    compile_stmt(body, func, ctx, false);
    let update_target = func.here();
    patch(func, jmp_deleted, update_target);
    let w = func.freereg();
    let one = ctx.constants.intern_int(1);
    func.e2(Opcode::LdaConst, w, one);
    func.produced(w); // high_water 记录（free_to 只回退指针）——漏标使
    // register_count 少 1，循环尾 LdaConst 越界（for-in try 体样本根因）。
    func.e3(Opcode::Add, idx, idx, w);
    func.free_to(w);
    emit_jump(func, Opcode::Jump, start);
    let end = func.here();
    ctx.pop_loop(func, end, update_target);
    patch(func, jmp_end, end);
    func.free_to(object);
    ctx.leave_block(func);
}
