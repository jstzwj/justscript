//! AST → bytecode compiler.
//!
//! Walks a [`Program`] and emits a [`BytecodeModule`]: one [`BytecodeFunction`]
//! for the top-level script (`<main>`, id 0) plus one nested function per
//! function declaration (ids 1, 2, ... in discovery order).
//!
//! Milestone-1 coverage: numeric / boolean / null / string literals, identifiers
//! (locals + `undefined` + globals), binary & unary operators, parenthesized
//! expressions, assignment, call expressions, `var`/`let`/`const` declarations,
//! `return`, `if`, `while`, blocks, expression statements, and function
//! declarations.

use crate::constant::ConstantPool;
use crate::module::{
    BytecodeFunction, BytecodeModule, EvalBinding, EvalBindingSource, EvalEnvironmentSite,
};
use crate::opcode::{Instruction, Opcode};
use js_diagnostics::{DiagResult, Diagnostic};
use js_syntax::ast::expr::{
    AssignTarget, CallArg, CallExpr, Expr, MemberExpr, MemberProp, ObjectPropKind, ObjectPropValue,
};
use js_syntax::ast::lit::Lit;
use js_syntax::ast::op::{BinOp, UpdateOp};
use js_syntax::ast::pat::Pat;
use js_syntax::ast::stmt::{Decl, ExportSpec, ForInit, ForTarget, ImportSpec, Stmt};
use js_syntax::ast::{AssignOp, FunctionDecl, Program};
use js_syntax::SourceFile;
use std::sync::Arc;

/// Compile a parsed [`Program`] into a [`BytecodeModule`].
pub fn compile_program(program: &Program) -> DiagResult<BytecodeModule> {
    compile_program_inner(
        program,
        None,
        Vec::new(),
        Vec::new(),
        false,
        false,
        true,
        false,
        false,
        false,
    )
}

/// Compile a program while retaining its source for runtime diagnostics.
pub fn compile_program_with_source(
    program: &Program,
    source: Arc<SourceFile>,
) -> DiagResult<BytecodeModule> {
    compile_program_inner(
        program,
        Some(source),
        Vec::new(),
        Vec::new(),
        false,
        false,
        true,
        false,
        false,
        false,
    )
}

/// Compile runtime eval code with the caller's active private-name
/// environment. The numeric class identities deliberately remain unchanged so
/// the temporary eval frame can reuse the caller's runtime brands.
pub fn compile_eval_program_with_source(
    program: &Program,
    source: Arc<SourceFile>,
    private_names: std::collections::HashMap<String, u32>,
    outer_bindings: Vec<String>,
    direct_eval: bool,
    caller_is_global: bool,
    caller_strict: bool,
    var_target_is_outer: bool,
    outer_has_with: bool,
) -> DiagResult<BytecodeModule> {
    let private_scopes = if private_names.is_empty() {
        Vec::new()
    } else {
        vec![private_names]
    };
    compile_program_inner(
        program,
        Some(source),
        private_scopes,
        outer_bindings,
        direct_eval,
        true,
        caller_is_global,
        caller_strict,
        var_target_is_outer,
        outer_has_with,
    )
}

fn compile_program_inner(
    program: &Program,
    source: Option<Arc<SourceFile>>,
    private_scopes: Vec<std::collections::HashMap<String, u32>>,
    outer_bindings: Vec<String>,
    direct_eval: bool,
    is_eval: bool,
    caller_is_global: bool,
    caller_strict: bool,
    var_target_is_outer: bool,
    outer_has_with: bool,
) -> DiagResult<BytecodeModule> {
    let is_module = program.kind == js_syntax::ast::ProgramKind::Module;
    // `<main>` strictness: module code; a `"use strict"` directive in the body;
    // OR a DIRECT eval inheriting the caller's strictness (ECMA-262 PerformEval
    // — indirect eval ignores the caller). The inherited flag matters because
    // `var x` in `eval("var x=7")` called from strict code must stay in the
    // eval scope (not leak to the caller's variable environment).
    let main_is_strict = is_module
        || (direct_eval && caller_strict)
        || program
            .body
            .iter()
            .map_while(|item| match item {
                js_syntax::ast::ProgramItem::Stmt(stmt) => stmt_directive(stmt),
                js_syntax::ast::ProgramItem::Decl(_) => None,
            })
            .any(|(value, escaped)| value == "use strict" && !escaped);
    let mut ctx = CompilerCtx {
        constants: ConstantPool::new(),
        functions: Vec::new(),
        errors: Vec::new(),
        loops: Vec::new(),
        labels: Vec::new(),
        with_depth: usize::from(outer_has_with),
        function_with_bases: vec![0],
        scopes: Vec::new(),
        private_scopes,
        is_module,
        // var/function target the global Object Record for a classic Script, an
        // indirect SLOPPY eval, or a direct sloppy eval in the global scope. A
        // strict eval (direct or indirect) keeps its var/function in the eval's
        // OWN declarative environment, so they neither collide with — nor leak
        // past — a same-named global lexical (`let x; eval('"use strict"; var
        // x;')` is legal). Script-level strictness does NOT divert vars (a
        // top-level `var` is still a global property in strict mode).
        // var/function target the global Object Record for: a classic Script; a
        // sloppy INDIRECT eval (runs in global scope); or a sloppy DIRECT eval
        // whose caller IS the global environment (var/function leak to the
        // global object). A sloppy direct eval whose caller is a function
        // targets that function's frame (outer_bindings); a STRICT eval (direct
        // or indirect) keeps var/function in its own declarative env. The
        // caller_is_global flag is NOT guessed from `outer_bindings`/
        // `func_index` (a no-locals function also has empty outer bindings, and
        // a Module `<main>` is func_index 0 too): the interpreter reads it from
        // the caller `CallFrame`'s `runs_in_global_scope` attribute, set from
        // the enclosing bytecode's `is_global_body` when that frame was pushed.
        is_global_body: !is_module
            && (!is_eval || (!main_is_strict && (!direct_eval || caller_is_global))),
        // Lexical declarations (let/const/class) target the realm's
        // global_lexical ONLY for a classic Script body. Both direct AND
        // indirect eval get their own declarative environment for lexicals
        // (ECMA-262 PerformEval: NewDeclarativeEnvironment in both branches), so
        // an eval's `const x` never lands in global_lexical — where it would
        // collide with a same-named top-level binding on a repeated eval.
        // var/function still target the global for Script + indirect eval (see
        // `is_global_body`).
        lexical_target_is_global: !is_module && !is_eval,
        global_declarations: crate::module::GlobalDeclarations::default(),
        module_function_initializers: Vec::new(),
        eval_function_initializers: Vec::new(),
        dynamic_import_requests: Vec::new(),
        strict_stack: Vec::new(),
        dispose_depth: 0,
        function_dispose_bases: vec![0],
        in_parameter_initializer: false,
        in_formal_parameter_initializer: false,
        eval_outer_var_names: std::collections::HashSet::new(),
        preinitialized_block_functions: std::collections::HashSet::new(),
        handler_depth: 0,
    };
    // Direct eval has a synthetic outer scope whose slot indices correspond to
    // the caller-provided binding cells. It is marked `is_function` so that, on
    // the unified scope chain, the eval `<main>` frame treats it as an enclosing
    // function whose locals it may capture as upvalues (a sloppy `eval`'s
    // `arguments = 10` must resolve to the caller's `arguments` cell). New
    // Strict eval declarations still bind into the eval `<main>` frame. Sloppy
    // direct eval declarations targeting the caller are omitted from this
    // static map and resolve through its runtime Environment Record.
    if !outer_bindings.is_empty() {
        let mut outer = Scope::function();
        for (index, name) in outer_bindings.into_iter().enumerate() {
            outer.locals.insert(name, index as u16);
        }
        ctx.scopes.push(outer);
    }
    if outer_has_with {
        ctx.scopes.push(Scope::with_marker());
    }
    ctx.scopes.push(Scope::function());
    ctx.scopes.last_mut().unwrap().is_main = true;
    ctx.scopes.last_mut().unwrap().has_direct_eval =
        program.body.iter().any(program_item_contains_direct_eval);
    // `<main>` strictness was computed above (before `is_global_body`, which
    // depends on it for the strict-eval var/function diversion).
    ctx.strict_stack.push(main_is_strict);
    let mut main = BytecodeFunction::new(program.span, "<main>", 0);
    main.is_strict = main_is_strict;
    main.is_simple_params = true;

    // Pre-pass: hoist `var`/function bindings, then pre-allocate the function's
    // direct top-level lexical bindings. Both run BEFORE the body compiles so
    // nested functions can capture textually-later bindings.
    {
        let mut hoisted = Vec::new();
        for item in &program.body {
            match item {
                js_syntax::ast::ProgramItem::Stmt(s) => {
                    collect_stmt_hoisted(s, &mut hoisted, main_is_strict, true)
                }
                js_syntax::ast::ProgramItem::Decl(d) => collect_decl_hoisted(d, &mut hoisted),
            }
        }
        let mut lexical = Vec::new();
        collect_scope_lexical(&program.body, &mut lexical, false, main_is_strict);
        // var/function target the global Object Record for a Script OR an
        // indirect eval (both run in the global scope); a direct eval or a
        // module/func body keeps the slot model.
        for n in &hoisted {
            if ctx.is_global_body {
                ctx.global_declarations.var_names.push(n.clone());
            } else if var_target_is_outer {
                ctx.eval_outer_var_names.insert(n.clone());
            } else {
                ctx.declare_local(&mut main, n);
            }
        }
        // Lexical declarations target global_lexical ONLY for a classic Script;
        // every eval (direct or indirect) gets its own declarative env, so its
        // lexicals bind in the eval `<main>` slot instead.
        for (n, kind) in &lexical {
            if ctx.lexical_target_is_global {
                ctx.global_declarations.lexical.push((n.clone(), *kind));
            } else {
                ctx.declare_lexical_with_kind(&mut main, n, *kind);
            }
        }
    }

    compile_block(&program.body, &mut main, &mut ctx, true);

    // Script/eval completion is VM control state, not an accidental operand-
    // stack residue. Empty completion maps to undefined at the host boundary.
    main.emit_bare_at(Opcode::LoadCompletionValue, program.span);
    main.emit_bare_at(Opcode::Return, program.span);

    main.upvalues = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|binding| binding.spec)
        .collect();
    main.upvalue_names = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|binding| binding.name.clone())
        .collect();

    if !ctx.errors.is_empty() {
        for diagnostic in &mut ctx.errors {
            diagnostic.classify(js_diagnostics::DiagnosticPhase::Compile, "JS-COMPILE");
        }
        return Err(ctx.errors);
    }
    Ok(BytecodeModule {
        source,
        constants: ctx.constants,
        main,
        functions: ctx.functions,
        module_function_initializers: ctx.module_function_initializers,
        eval_function_initializers: ctx.eval_function_initializers,
        dynamic_import_requests: ctx.dynamic_import_requests,
        global_declarations: ctx.global_declarations,
        is_module: program.kind == js_syntax::ast::ProgramKind::Module,
        is_global_body: ctx.is_global_body,
    })
}

/// VarDeclaredNames for an eval ScriptBody, including nested statement forms
/// but not nested functions. The VM uses this before compilation to perform
/// EvalDeclarationInstantiation in the caller's VariableEnvironment.
pub fn eval_var_declared_names(program: &Program) -> Vec<String> {
    let mut names = Vec::new();
    let strict = program.kind == js_syntax::ast::ProgramKind::Module
        || program
            .body
            .iter()
            .map_while(|item| match item {
                js_syntax::ast::ProgramItem::Stmt(statement) => stmt_directive(statement),
                js_syntax::ast::ProgramItem::Decl(_) => None,
            })
            .any(|(value, escaped)| value == "use strict" && !escaped);
    for item in &program.body {
        match item {
            js_syntax::ast::ProgramItem::Stmt(statement) => {
                collect_stmt_hoisted(statement, &mut names, strict, true)
            }
            js_syntax::ast::ProgramItem::Decl(declaration) => {
                collect_decl_hoisted(declaration, &mut names)
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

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
fn compile_block(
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
fn stmt_is_using_decl(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Decl(d) => decl_is_using_decl(d),
        _ => false,
    }
}

/// Whether a declaration is a `using`/`await using` declaration.
fn decl_is_using_decl(decl: &Decl) -> bool {
    matches!(
        decl,
        Decl::Var {
            kind: js_syntax::ast::stmt::VarKind::Using | js_syntax::ast::stmt::VarKind::AwaitUsing,
            ..
        }
    )
}

fn compile_stmt(stmt: &Stmt, func: &mut BytecodeFunction, ctx: &mut CompilerCtx, top_level: bool) {
    compile_stmt_with_labels(stmt, func, ctx, top_level, &[]);
}

fn compile_stmt_with_labels(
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
            compile_expr(expr, func, ctx);
            func.emit_bare(Opcode::SetCompletionValue);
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
            func.emit_bare(Opcode::SetCompletionUndefined);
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
            func.emit_bare(Opcode::SetCompletionUndefined);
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
            func.emit_bare(Opcode::SetCompletionUndefined);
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
            func.emit_bare(Opcode::SetCompletionUndefined);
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
                    compile_expr(e, func, ctx);
                    func.emit_bare(Opcode::Pop);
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
            // ForBodyEvaluation performs CreatePerIterationEnvironment once
            // before the FIRST test/body evaluation. The initializer's cell
            // remains captured by closures created in the init; test/body use
            // a fresh cell initialized from its value. Subsequent iterations
            // repeat the same copy below before evaluating the update.
            for &(slot, kind) in &lexical_slots {
                func.emit(Instruction::new(Opcode::LdaLocal, slot));
                func.emit(Instruction::new(
                    Opcode::RenewLocal,
                    crate::pack_renew_local(slot, kind),
                ));
                func.emit(Instruction::new(Opcode::InitLocal, slot));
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
            for &(slot, kind) in &lexical_slots {
                func.emit(Instruction::new(Opcode::LdaLocal, slot)); // [prev]
                func.emit(Instruction::new(
                    Opcode::RenewLocal,
                    crate::pack_renew_local(slot, kind),
                )); // [prev]
                func.emit(Instruction::new(Opcode::InitLocal, slot)); // []
            }
            if let Some(u) = update {
                compile_expr(u, func, ctx);
                func.emit_bare(Opcode::Pop);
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
            func.emit_bare(Opcode::SetCompletionUndefined);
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

fn is_iteration_statement(statement: &Stmt) -> bool {
    matches!(
        statement,
        Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For { .. }
            | Stmt::ForIn { .. }
            | Stmt::ForOf { .. }
    )
}

fn compile_decl(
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

fn compile_default_decl(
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

fn compile_function_decl(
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

fn is_lexical_block_function(function: &FunctionDecl, strict: bool) -> bool {
    strict || function.is_async || function.is_generator
}

/// BlockDeclarationInstantiation for block-level function declarations. The
/// lexical cells were preallocated and renewed by `enter_block_in_func`; this
/// creates each closure before evaluating any statement in the block, so a
/// textually earlier reference sees the initialized function binding.
fn compile_block_function_initializers(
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

/// The body shape for [`compile_function_value`]: a statement block, or an
/// arrow's concise expression body.
enum FunctionBody<'a> {
    Block(&'a [Stmt]),
    Expr(&'a Expr),
}

/// Compile a function (declaration, expression, or arrow) into a nested
/// [`BytecodeFunction`], returning its table id. Pushes/pops a lexical scope so
/// closure upvalues are resolved against the enclosing function.
fn compile_function_value(
    span: js_syntax::Span,
    name: Option<&str>,
    binding_name: Option<&str>,
    params: &[Pat],
    body: FunctionBody,
    is_arrow: bool,
    is_async: bool,
    is_generator: bool,
    _parent: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) -> u32 {
    // Reserve the table slot up front so deeply-nested functions get ids that
    // correctly index into the table (children compiled during the body land at
    // higher indices).
    let id = (ctx.functions.len() + 1) as u32;
    ctx.functions.push(BytecodeFunction::default());
    // `BytecodeFunction::name` is the ECMAScript-visible function name, not a
    // diagnostic label. An anonymous FunctionExpression has the empty string
    // here; inferred-name sites emit `SetFunctionName` later. Stack formatting
    // may choose its own `<anonymous>` placeholder without leaking it through
    // the observable `name` property.
    let fname = name.unwrap_or("").to_string();
    let mut nested = BytecodeFunction::new(span, fname.clone(), params.len() as u16);
    nested.function_length = expected_argument_count(params);
    nested.is_arrow = is_arrow;
    nested.is_async = is_async;
    nested.is_generator = is_generator;
    // Simple-parameter flag: drives generator prologue handling and the
    // mapped-`arguments` semantics (Agent 3 fills the object). Non-simple here
    // means any parameter is a pattern, has a default, or is a rest.
    nested.is_simple_params = params.iter().all(|p| matches!(p, Pat::Ident { .. }));
    // Strict mode: a function is strict when its body opens with a
    // `"use strict"` directive prologue, or when it is nested in an already-
    // strict context (modules are strict from the top). Arrow expression
    // bodies carry no directive prologue.
    let body_is_strict = match &body {
        FunctionBody::Block(stmts) => body_has_use_strict(stmts),
        FunctionBody::Expr(_) => false,
    };
    let this_strict = body_is_strict || ctx.current_strict();
    nested.is_strict = this_strict;
    let _ = is_arrow;

    let has_direct_eval = params.iter().any(pattern_contains_direct_eval)
        || match &body {
            FunctionBody::Block(stmts) => stmts.iter().any(stmt_contains_direct_eval),
            FunctionBody::Expr(expr) => expr_contains_direct_eval(expr),
        };
    let mut function_scope = Scope::function();
    function_scope.has_direct_eval = has_direct_eval;
    ctx.scopes.push(function_scope);
    if let Some(binding_name) = binding_name {
        let slot = nested.locals.alloc_fresh(binding_name);
        nested
            .locals
            .set_kind(slot, crate::local::BindingKind::FunctionName);
        nested.function_name_slot = Some(slot);
        let scope = ctx.scopes.last_mut().expect("function scope");
        scope.locals.insert(binding_name.to_string(), slot);
        scope.function_name_binding = Some((binding_name.to_string(), slot));
    }
    ctx.strict_stack.push(this_strict);
    ctx.function_with_bases.push(ctx.with_depth);
    // A nested function starts with a fresh dispose baseline: disposable scopes
    // of the enclosing function are not live on this frame, so a break/continue
    // inside it must not unwind them.
    ctx.function_dispose_bases.push(ctx.dispose_depth);
    // Parameters → slots 0..n, registered in the scope. Non-identifier params
    // get a scratch slot (the arg value) plus their inner bindings declared,
    // and are destructured at function entry below.
    let mut pattern_params: Vec<(u16, &Pat)> = Vec::new();
    for (i, p) in params.iter().enumerate() {
        match p {
            _ if !nested.is_simple_params => {
                // In a non-simple FormalParameters list every binding is
                // created uninitialized up front and initialized from its
                // positional argument in source order. Even a plain `y` that
                // follows `x = y` must therefore remain TDZ while x's default
                // runs. Slots [0, param_count) are argument scratches only.
                let scratch = i as u16;
                declare_pattern_names_kind(p, &mut nested, ctx, crate::local::BindingKind::Let);
                pattern_params.push((scratch, p));
            }
            Pat::Ident { name, .. } => {
                let slot = i as u16;
                nested.locals.bind_parameter(name, slot);
                ctx.scopes
                    .last_mut()
                    .unwrap()
                    .locals
                    .insert(name.clone(), slot);
            }
            _ => unreachable!("simple parameter list contains a pattern"),
        }
    }
    for parameter in params {
        collect_pattern_binding_names(
            parameter,
            &mut ctx.scopes.last_mut().unwrap().parameter_names,
        );
    }
    nested.param_count = params.len() as u16;

    let has_parameter_expressions = params.iter().any(parameter_has_expressions);
    if !has_parameter_expressions {
        if let FunctionBody::Block(stmts) = &body {
            preallocate_function_body_bindings(stmts, &mut nested, ctx, false);
        }
    }
    // Reserve an `arguments` local slot for non-arrow functions. The slot is
    // declared (so closures can capture it and so the binding resolves to a
    // local rather than a global), but no value is written here — Agent 3
    // populates the mapped arguments object at call entry. The slot is ALSO
    // recorded on `nested.arguments_object_slot` so the VM writes the exotic
    // object into the exact slot instead of re-resolving `"arguments"` by name.
    //
    // The implicit arguments object is suppressed — `arguments_object_slot`
    // stays `None` — when:
    //   - the function is an arrow (resolves `arguments` lexically);
    //   - the function has a PARAMETER literally named `arguments` (the
    //     identifier binds to that parameter — ES5 S13_A15);
    //   - the name resolves to an enclosing function's `arguments` upvalue
    //     (no own exotic object is created).
    //
    // A body-level `var arguments` does NOT suppress the object: hoisting
    // interned it into the same slot `declare_local` returns, so the exotic
    // object and the var share one binding (per spec, `var arguments` and the
    // implicit `arguments` are the same binding).
    declare_arguments_binding(&mut nested, is_arrow, ctx);
    capture_visible_environment(ctx);

    // Destructure pattern parameters at function entry: each scratch slot
    // holds the passed argument; spread its contents into the inner bindings.
    let previous_parameter_initializer = ctx.in_parameter_initializer;
    let previous_formal_parameter_initializer = ctx.in_formal_parameter_initializer;
    let parameter_binds_arguments = ctx
        .scopes
        .last()
        .is_some_and(|scope| scope.parameter_names.contains("arguments"));
    ctx.in_parameter_initializer = !is_arrow || parameter_binds_arguments;
    ctx.in_formal_parameter_initializer = true;
    lower_parameter_patterns(&pattern_params, &mut nested, ctx);
    ctx.in_parameter_initializer = previous_parameter_initializer;
    ctx.in_formal_parameter_initializer = previous_formal_parameter_initializer;
    // A parameter expression closes over the parameter Environment Record,
    // outside the function body's var/lexical environments. Install body
    // bindings only after compiling those expressions, using fresh slots when
    // a body `var` shadows a parameter binding.
    if has_parameter_expressions {
        if let FunctionBody::Block(stmts) = &body {
            preallocate_function_body_bindings(stmts, &mut nested, ctx, true);
        }
    }
    // FunctionDeclarationInstantiation creates direct body-level function
    // declarations after parameter initialization but before the first body
    // statement. Keep block-nested declarations on the ordinary statement
    // path: they have separate lexical/Annex-B semantics and may capture a
    // block cell that does not exist at function entry.
    if let FunctionBody::Block(stmts) = &body {
        compile_direct_function_initializers(stmts, &mut nested, ctx);
    }
    // Mark the end of the parameter prologue for generators: a `function*` call
    // runs `[0, prologue_end)` synchronously (parameter destructuring / defaults
    // must throw at the call site, e.g. `f(null)` where `f` destructures an
    // array), then suspends; the body runs lazily from `prologue_end` on the
    // first `.next()`. Only meaningful for `function*`.
    if is_generator && !pattern_params.is_empty() {
        nested.prologue_end = nested.code.len() as u32;
    }

    match &body {
        FunctionBody::Block(stmts) => {
            compile_function_stmt_list_body(stmts, &mut nested, ctx);
            nested.emit_bare(Opcode::LdaUndefined);
            nested.emit_bare(Opcode::Return);
        }
        FunctionBody::Expr(e) => {
            compile_expr(e, &mut nested, ctx);
            nested.emit_bare(Opcode::Return);
        }
    }

    // Copy resolved upvalue descriptors into the bytecode function.
    let upvalues = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|b| b.spec)
        .collect();
    nested.upvalues = upvalues;
    nested.upvalue_names = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|binding| binding.name.clone())
        .collect();
    nested.annotate_since(0, span);

    ctx.scopes.pop();
    ctx.strict_stack.pop();
    ctx.function_with_bases.pop();
    ctx.function_dispose_bases.pop();
    ctx.functions[id as usize - 1] = nested;
    id
}

fn compile_direct_function_initializers(
    body: &[Stmt],
    function: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    // Reverse scan implements the spec's last-declaration-wins rule for
    // duplicate names. Reversing the retained list restores source order for
    // distinct declarations before their entry-time assignments are emitted.
    let mut seen = std::collections::HashSet::new();
    let mut declarations = Vec::new();
    for statement in body.iter().rev() {
        let Stmt::Decl(declaration) = statement else {
            continue;
        };
        let Decl::Function(declaration) = declaration.as_ref() else {
            continue;
        };
        let Some(name) = declaration.name.as_deref() else {
            continue;
        };
        if seen.insert(name.to_string()) {
            declarations.push(declaration);
        }
    }
    declarations.reverse();

    for declaration in declarations {
        let id = compile_function_value(
            declaration.span,
            declaration.name.as_deref(),
            None,
            &declaration.params,
            FunctionBody::Block(&declaration.body),
            false,
            declaration.is_async,
            declaration.is_generator,
            function,
            ctx,
        );
        let name = declaration
            .name
            .as_deref()
            .expect("direct function declaration has a name");
        let slot = ctx.declare_local(function, name);
        function.emit(Instruction::new(Opcode::LdaFunction, id as u16));
        function.emit(Instruction::new(Opcode::StaLocal, slot));
    }
}

fn declare_arguments_binding(
    function: &mut BytecodeFunction,
    is_arrow: bool,
    ctx: &mut CompilerCtx,
) {
    let param_shadows_arguments = function
        .locals
        .param_names
        .iter()
        .any(|name| name == "arguments");
    if !is_arrow && !param_shadows_arguments {
        let slot = ctx.declare_local(function, "arguments");
        function.arguments_object_slot = Some(slot);
    }
}

/// `SetFunctionLength`: count leading parameters until the first initializer
/// or rest parameter. Destructuring without a top-level default still counts
/// as one formal parameter.
fn expected_argument_count(params: &[Pat]) -> u16 {
    params
        .iter()
        .take_while(|param| !matches!(param, Pat::Assignment { .. } | Pat::Rest { .. }))
        .count() as u16
}

/// Static-semantics HasParameterExpressions. A default initializer or a
/// computed object-binding key executes code while the parameter Environment
/// Record is active; nested patterns propagate that fact.
fn parameter_has_expressions(param: &Pat) -> bool {
    match param {
        Pat::Assignment { .. } => true,
        Pat::Array { elements, .. } => elements.iter().flatten().any(|element| match element {
            js_syntax::ast::pat::ArrayPatElement::Pat(pattern) => {
                parameter_has_expressions(pattern)
            }
            js_syntax::ast::pat::ArrayPatElement::Hole(_) => false,
        }),
        Pat::Object { properties, .. } => properties.iter().any(|property| match property {
            js_syntax::ast::pat::ObjectPatProp::KeyValue { key, value, .. } => {
                matches!(key, js_syntax::ast::pat::PropKey::Computed(_))
                    || parameter_has_expressions(value)
            }
            js_syntax::ast::pat::ObjectPatProp::Rest { arg, .. } => parameter_has_expressions(arg),
        }),
        Pat::Rest { arg, .. } => parameter_has_expressions(arg),
        Pat::Ident { .. } | Pat::Member(_) => false,
    }
}

/// Preallocate a function body's var/function and direct lexical bindings. For
/// functions with parameter expressions, body `var` bindings live in a fresh
/// declarative environment nested inside the parameter environment; distinct
/// frame slots model those records while retaining O(1) local access.
fn preallocate_function_body_bindings(
    body: &[Stmt],
    function: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    separate_from_parameters: bool,
) {
    let mut hoisted = Vec::new();
    collect_hoisted(body, &mut hoisted, ctx.current_strict());
    let mut seen = std::collections::HashSet::new();
    for name in hoisted {
        if !seen.insert(name.clone()) {
            continue;
        }
        if separate_from_parameters {
            let function_scope = ctx.current_function_scope_idx();
            let parameter_slot = ctx.scopes[function_scope]
                .locals
                .get(&name)
                .copied()
                .filter(|slot| {
                    !ctx.scopes[function_scope]
                        .function_name_binding
                        .as_ref()
                        .is_some_and(|(binding_name, binding_slot)| {
                            binding_name == &name && binding_slot == slot
                        })
                });
            let body_slot = function.locals.alloc_fresh(name.clone());
            function
                .locals
                .set_kind(body_slot, crate::local::BindingKind::Var);
            ctx.scopes[function_scope].locals.insert(name, body_slot);
            // FunctionDeclarationInstantiation copies a same-named parameter
            // value into the fresh body var binding before evaluating the body.
            if let Some(parameter_slot) = parameter_slot {
                function.emit(Instruction::new(Opcode::LdaLocal, parameter_slot));
                function.emit(Instruction::new(Opcode::StaLocal, body_slot));
            }
        } else {
            ctx.declare_local(function, &name);
        }
    }

    let items: Vec<js_syntax::ast::ProgramItem> = body
        .iter()
        .map(|statement| js_syntax::ast::ProgramItem::Stmt(statement.clone()))
        .collect();
    let mut lexical = Vec::new();
    collect_scope_lexical(&items, &mut lexical, false, ctx.current_strict());
    for (name, kind) in lexical {
        if separate_from_parameters {
            // HasParameterExpressions creates a distinct body lexical
            // environment outside the ParameterEnvironment. A body `let`
            // must therefore never reuse a same-named parameter/implicit
            // `arguments`/function-name slot. Parameter initializers were
            // compiled before this point and keep their original cells;
            // replacing the scope map here makes body code see the fresh one.
            ctx.declare_fresh_lexical_with_kind(function, &name, kind);
        } else {
            ctx.declare_lexical_with_kind(function, &name, kind);
        }
    }
}

struct CompiledClass {
    constructor: u32,
    instance_initializer: Option<u32>,
    static_initializer: Option<u32>,
    computed_keys: Vec<Expr>,
    private_scope: std::collections::HashMap<String, u32>,
}

/// Compile and emit ClassDefinitionEvaluation while the class's immutable name
/// environment is active. `binding_name` is the source-level BindingIdentifier;
/// `display_name` also includes inferred names for anonymous class expressions.
fn compile_class_definition(
    span: js_syntax::Span,
    binding_name: Option<&str>,
    display_name: Option<&str>,
    members: &[js_syntax::ast::expr::ClassMember],
    superclass: Option<&Expr>,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    // Every part of ClassDefinition is strict mode code, including heritage
    // and computed property-name expressions. Keep one strict region around
    // compilation AND emission so nested functions created in those
    // expressions inherit strictness just like methods and initializers do.
    let strict_depth_before_class = ctx.strict_stack.len();
    ctx.strict_stack.push(true);
    let inner_name_slot = binding_name.map(|name| {
        ctx.enter_block_in_func(
            func,
            &[(name.to_string(), crate::local::BindingKind::Const)],
        );
        ctx.declare_lexical_with_kind(func, name, crate::local::BindingKind::Const)
    });

    let class = compile_class_value(span, display_name, members, superclass, func, ctx);
    emit_class_value(class, superclass, inner_name_slot, func, ctx);

    if inner_name_slot.is_some() {
        ctx.leave_block(func);
    }
    ctx.strict_stack.pop();
    debug_assert_eq!(ctx.strict_stack.len(), strict_depth_before_class);
}

/// Compile a class into its constructor and hidden element initializers.
fn compile_class_value(
    span: js_syntax::Span,
    name: Option<&str>,
    members: &[js_syntax::ast::expr::ClassMember],
    superclass: Option<&Expr>,
    parent: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) -> CompiledClass {
    use js_syntax::ast::expr::{ClassMemberKind, ClassMemberValue};

    // Locate the user constructor, if any.
    let mut ctor_params: Vec<Pat> = Vec::new();
    let mut ctor_body: Vec<Stmt> = Vec::new();
    let mut has_constructor = false;
    for m in members {
        if !m.static_ && matches!(m.kind, ClassMemberKind::Constructor) {
            if let ClassMemberValue::Method(f) = &m.value {
                has_constructor = true;
                ctor_params = f.params.clone();
                ctor_body = f.body.clone();
            }
        }
    }

    // Reserve the constructor id before compiling any element. It is also the
    // stable class-definition component of every private brand in this class.
    let id = (ctx.functions.len() + 1) as u32;
    ctx.functions.push(BytecodeFunction::default());
    let private_names: std::collections::HashMap<_, _> = members
        .iter()
        .filter_map(|member| match &member.key {
            js_syntax::ast::pat::PropKey::Private(name) => Some((name.clone(), id)),
            _ => None,
        })
        .collect();
    ctx.private_scopes.push(private_names.clone());
    let mut computed_keys = Vec::new();
    let computed_indices: Vec<_> = members
        .iter()
        .map(|member| match &member.key {
            js_syntax::ast::pat::PropKey::Computed(expression) => {
                let index = computed_keys.len() as u16;
                computed_keys.push(expression.as_ref().clone());
                Some(index)
            }
            _ => None,
        })
        .collect();

    // Build the user-visible constructor body. Instance fields execute through
    // a separate initializer at the base/derived construction boundary.
    // `compile_class_definition` established the class-wide strict region.
    // `compile_function_value` reads it for method/accessor BytecodeFunctions;
    // the inline ctor and initializers also set `is_strict` explicitly.
    // An anonymous ClassExpression has an empty observable `name`; a binding
    // or NamedEvaluation site supplies its own name via `display_name`.
    let fname = name.unwrap_or("").to_string();
    let mut ctor = BytecodeFunction::new(span, fname, ctor_params.len() as u16);
    ctor.function_length = expected_argument_count(&ctor_params);
    // A class constructor (user-written or the implicit default) is only
    // invocable via `new`; §9.2.1 [[Call]] step 1 throws TypeError otherwise,
    // and a class body always executes in strict mode.
    ctor.is_class_constructor = true;
    ctor.is_strict = true;
    ctor.is_simple_params = ctor_params.iter().all(|p| matches!(p, Pat::Ident { .. }));
    ctx.scopes.push(Scope::function());
    ctx.function_dispose_bases.push(ctx.dispose_depth);
    let mut ctor_pattern_params: Vec<(u16, &Pat)> = Vec::new();
    for (i, p) in ctor_params.iter().enumerate() {
        match p {
            _ if !ctor.is_simple_params => {
                let scratch = i as u16;
                declare_pattern_names_kind(p, &mut ctor, ctx, crate::local::BindingKind::Let);
                ctor_pattern_params.push((scratch, p));
            }
            Pat::Ident { name, .. } => {
                let slot = i as u16;
                ctor.locals.bind_parameter(name, slot);
                ctx.scopes
                    .last_mut()
                    .unwrap()
                    .locals
                    .insert(name.clone(), slot);
            }
            _ => unreachable!("simple constructor parameter list contains a pattern"),
        }
    }
    for parameter in &ctor_params {
        collect_pattern_binding_names(
            parameter,
            &mut ctx.scopes.last_mut().unwrap().parameter_names,
        );
    }
    ctor.param_count = ctor_params.len() as u16;
    let ctor_has_parameter_expressions = ctor_params.iter().any(parameter_has_expressions);
    if !ctor_has_parameter_expressions {
        preallocate_function_body_bindings(&ctor_body, &mut ctor, ctx, false);
    }
    declare_arguments_binding(&mut ctor, false, ctx);
    capture_visible_environment(ctx);

    if superclass.is_some() && !has_constructor {
        ctor.emit_bare(Opcode::PrepareSuperCall);
        ctor.emit(Instruction::new(Opcode::CallSuper, u16::MAX));
        ctor.emit_bare(Opcode::Pop);
    }

    // Destructure pattern parameters at function entry, mirroring
    // `compile_function_value`. Each scratch slot holds the passed argument;
    // the shared walker spreads it into the inner bindings via
    // IteratorBindingInitialization (array patterns) / object property reads.
    let previous_parameter_initializer = ctx.in_parameter_initializer;
    let previous_formal_parameter_initializer = ctx.in_formal_parameter_initializer;
    ctx.in_parameter_initializer = true;
    ctx.in_formal_parameter_initializer = true;
    lower_parameter_patterns(&ctor_pattern_params, &mut ctor, ctx);
    ctx.in_parameter_initializer = previous_parameter_initializer;
    ctx.in_formal_parameter_initializer = previous_formal_parameter_initializer;
    if ctor_has_parameter_expressions {
        preallocate_function_body_bindings(&ctor_body, &mut ctor, ctx, true);
    }

    // User constructor body.
    compile_stmt_list_body(&ctor_body, &mut ctor, ctx);
    ctor.emit_bare_at(Opcode::LdaUndefined, span);
    ctor.emit_bare_at(Opcode::Return, span);
    ctor.annotate_since(0, span);

    let upvalues = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|b| b.spec)
        .collect();
    ctor.upvalues = upvalues;
    ctor.upvalue_names = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|binding| binding.name.clone())
        .collect();
    ctx.scopes.pop();
    ctx.function_dispose_bases.pop();
    ctx.functions[id as usize - 1] = ctor;

    let has_instance_fields = members
        .iter()
        .any(|member| !member.static_ && matches!(member.value, ClassMemberValue::Field(_)));
    let instance_initializer = has_instance_fields.then(|| {
        let initializer_id = (ctx.functions.len() + 1) as u32;
        ctx.functions.push(BytecodeFunction::default());
        let mut initializer = BytecodeFunction::new(span, "<class-instance-initializer>", 0);
        initializer.is_strict = true;
        ctx.scopes.push(Scope::function());
        ctx.function_dispose_bases.push(ctx.dispose_depth);
        capture_visible_environment(ctx);
        for (member_index, member) in members.iter().enumerate() {
            if member.static_ {
                continue;
            }
            if let ClassMemberValue::Field(field) = &member.value {
                match field {
                    Some(expression) => {
                        compile_expr(expression, &mut initializer, ctx);
                        emit_field_function_name(expression, member, &mut initializer, ctx);
                    }
                    None => initializer.emit_bare(Opcode::LdaUndefined),
                }
                initializer.emit_bare(Opcode::LdaThis);
                emit_class_element_definition(
                    member,
                    computed_indices[member_index],
                    &mut initializer,
                    ctx,
                    false,
                );
            }
        }
        initializer.emit_bare_at(Opcode::LdaUndefined, span);
        initializer.emit_bare_at(Opcode::Return, span);
        initializer.annotate_since(0, span);
        initializer.upvalues = ctx
            .scopes
            .last()
            .unwrap()
            .upvalues
            .iter()
            .map(|binding| binding.spec)
            .collect();
        initializer.upvalue_names = ctx
            .scopes
            .last()
            .unwrap()
            .upvalues
            .iter()
            .map(|binding| binding.name.clone())
            .collect();
        ctx.scopes.pop();
        ctx.function_dispose_bases.pop();
        ctx.functions[initializer_id as usize - 1] = initializer;
        initializer_id
    });

    let has_static_elements = members.iter().any(|member| {
        member.static_
            || matches!(member.value, ClassMemberValue::StaticBlock(_))
            || matches!(member.value, ClassMemberValue::Method(_))
                && (member.static_ || !matches!(member.kind, ClassMemberKind::Constructor))
    });
    let static_initializer = has_static_elements.then(|| {
        let initializer_id = (ctx.functions.len() + 1) as u32;
        ctx.functions.push(BytecodeFunction::default());
        let mut initializer = BytecodeFunction::new(span, "<class-static-initializer>", 0);
        initializer.is_strict = true;
        ctx.scopes.push(Scope::function());
        ctx.function_dispose_bases.push(ctx.dispose_depth);

        capture_visible_environment(ctx);

        let mut class_methods = Vec::new();
        let mut static_blocks = vec![None; members.len()];
        for (member_index, member) in members.iter().enumerate() {
            if !member.static_ && matches!(member.kind, ClassMemberKind::Constructor) {
                continue;
            }
            match &member.value {
                ClassMemberValue::Method(method) => {
                    // Accessors prefix their name with "get "/"set " for a
                    // static key (SetFunctionName for MethodDefinition accessors).
                    let method_name = match (&member.key, member.kind) {
                        (
                            js_syntax::ast::pat::PropKey::Ident(name)
                            | js_syntax::ast::pat::PropKey::String(name),
                            kind,
                        ) => Some(match kind {
                            ClassMemberKind::Get => format!("get {name}"),
                            ClassMemberKind::Set => format!("set {name}"),
                            _ => name.clone(),
                        }),
                        (js_syntax::ast::pat::PropKey::Private(name), _) => {
                            Some(format!("#{name}"))
                        }
                        _ => None,
                    };
                    let method_id = compile_function_value(
                        method.span,
                        method_name.as_deref(),
                        None,
                        &method.params,
                        FunctionBody::Block(&method.body),
                        false,
                        method.is_async,
                        method.is_generator,
                        &mut initializer,
                        ctx,
                    );
                    ctx.functions[method_id as usize - 1].is_method = true;
                    class_methods.push((member, computed_indices[member_index], method_id));
                }
                ClassMemberValue::StaticBlock(body) => {
                    static_blocks[member_index] = Some(compile_class_static_block(
                        member.span,
                        body,
                        &mut initializer,
                        ctx,
                    ));
                }
                _ => {}
            }
        }
        for (member, computed_key, method_id) in class_methods {
            initializer.emit(Instruction::new(Opcode::LdaFunction, method_id as u16));
            initializer.emit_bare(Opcode::LdaThis);
            if member.static_ {
                emit_class_element_definition(member, computed_key, &mut initializer, ctx, true);
            } else {
                emit_instance_method_definition(member, computed_key, &mut initializer, ctx);
            }
        }
        for (member_index, member) in members.iter().enumerate() {
            match &member.value {
                ClassMemberValue::Field(field) if member.static_ => {
                    match field {
                        Some(expression) => {
                            compile_expr(expression, &mut initializer, ctx);
                            emit_field_function_name(expression, member, &mut initializer, ctx);
                        }
                        None => initializer.emit_bare(Opcode::LdaUndefined),
                    }
                    initializer.emit_bare(Opcode::LdaThis);
                    emit_class_element_definition(
                        member,
                        computed_indices[member_index],
                        &mut initializer,
                        ctx,
                        false,
                    );
                }
                ClassMemberValue::StaticBlock(_) => {
                    let block_id = static_blocks[member_index]
                        .expect("every static block has a compiled body");
                    initializer.emit_bare(Opcode::LdaThis);
                    initializer.emit(Instruction::new(Opcode::LdaFunction, block_id as u16));
                    initializer.emit(Instruction::new(Opcode::CallMethod, 0));
                    initializer.emit_bare(Opcode::Pop);
                }
                _ => {}
            }
        }
        initializer.emit_bare_at(Opcode::LdaUndefined, span);
        initializer.emit_bare_at(Opcode::Return, span);
        initializer.annotate_since(0, span);
        initializer.upvalues = ctx
            .scopes
            .last()
            .unwrap()
            .upvalues
            .iter()
            .map(|binding| binding.spec)
            .collect();
        initializer.upvalue_names = ctx
            .scopes
            .last()
            .unwrap()
            .upvalues
            .iter()
            .map(|binding| binding.name.clone())
            .collect();
        ctx.scopes.pop();
        ctx.function_dispose_bases.pop();
        ctx.functions[initializer_id as usize - 1] = initializer;
        initializer_id
    });

    ctx.private_scopes.pop();
    let _ = parent;
    CompiledClass {
        constructor: id,
        instance_initializer,
        static_initializer,
        computed_keys,
        private_scope: private_names,
    }
}

fn emit_field_function_name(
    expression: &Expr,
    member: &js_syntax::ast::expr::ClassMember,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    let expression = match expression {
        Expr::Paren { expr, .. } => expr.as_ref(),
        expression => expression,
    };
    let anonymous = match expression {
        Expr::Function(function) => function.name.is_none(),
        Expr::Arrow(_) => true,
        Expr::Class(class) => class.name.is_none(),
        _ => false,
    };
    if !anonymous {
        return;
    }
    let name = match &member.key {
        js_syntax::ast::pat::PropKey::Ident(name) | js_syntax::ast::pat::PropKey::String(name) => {
            name.clone()
        }
        js_syntax::ast::pat::PropKey::Private(name) => format!("#{name}"),
        _ => return,
    };
    let name = ctx.constants.intern_str(name);
    func.emit(Instruction::new(Opcode::SetFunctionName, name));
}

fn emit_instance_method_definition(
    member: &js_syntax::ast::expr::ClassMember,
    computed_key: Option<u16>,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    use js_syntax::ast::expr::ClassMemberKind;
    if let js_syntax::ast::pat::PropKey::Private(name) = &member.key {
        let private = ctx.private_name_constant(name, member.span);
        let opcode = match member.kind {
            ClassMemberKind::Get => Opcode::DefinePrivateGetterTemplate,
            ClassMemberKind::Set => Opcode::DefinePrivateSetterTemplate,
            _ => Opcode::DefinePrivateMethodTemplate,
        };
        func.emit(Instruction::new(opcode, private));
        return;
    }

    let prototype = ctx.constants.intern_str("prototype");
    func.emit(Instruction::new(Opcode::LdaConst, prototype));
    func.emit_bare(Opcode::GetProp);
    emit_class_element_key(member, computed_key, func, ctx);
    func.emit_bare(match member.kind {
        ClassMemberKind::Get => Opcode::DefineGetter,
        ClassMemberKind::Set => Opcode::DefineSetter,
        _ => Opcode::DefineMethod,
    });
}

fn emit_class_element_definition(
    member: &js_syntax::ast::expr::ClassMember,
    computed_key: Option<u16>,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    method: bool,
) {
    use js_syntax::ast::expr::ClassMemberKind;
    if let js_syntax::ast::pat::PropKey::Private(name) = &member.key {
        let private = ctx.private_name_constant(name, member.span);
        let opcode = match member.kind {
            ClassMemberKind::Get => Opcode::DefinePrivateGetter,
            ClassMemberKind::Set => Opcode::DefinePrivateSetter,
            _ if method => Opcode::DefinePrivateMethod,
            _ => Opcode::DefinePrivate,
        };
        func.emit(Instruction::new(opcode, private));
    } else {
        emit_class_element_key(member, computed_key, func, ctx);
        func.emit_bare(match member.kind {
            ClassMemberKind::Get => Opcode::DefineGetter,
            ClassMemberKind::Set => Opcode::DefineSetter,
            _ if method => Opcode::DefineMethod,
            _ => Opcode::DefineDataProperty,
        });
    }
}

fn emit_class_element_key(
    member: &js_syntax::ast::expr::ClassMember,
    computed_key: Option<u16>,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    if let Some(index) = computed_key {
        func.emit(Instruction::new(Opcode::LoadClassFieldKey, index));
    } else {
        compile_prop_key_push(&member.key, member.computed, func, ctx);
    }
}

fn emit_class_value(
    class: CompiledClass,
    superclass: Option<&Expr>,
    inner_name_slot: Option<u16>,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    if let Some(superclass) = superclass {
        compile_expr(superclass, func, ctx);
    }
    func.emit(Instruction::new(
        Opcode::LdaFunction,
        class.constructor as u16,
    ));
    if let Some(initializer) = class.instance_initializer {
        func.emit(Instruction::new(Opcode::LdaFunction, initializer as u16));
        func.emit_bare(Opcode::SetClassInstanceInitializer);
    }
    if superclass.is_some() {
        func.emit_bare(Opcode::SetClassHeritage);
    }
    func.emit_bare(Opcode::ActivateClassPrivateEnvironment);
    ctx.private_scopes.push(class.private_scope);
    for expression in &class.computed_keys {
        // `DefineClassFieldKey` is stack-neutral on the class: it pops the key
        // AND the class, sets the field on the class, then pushes the class
        // back. So we must NOT `Dup` the class here — a `Dup` would leak one
        // extra class copy per computed key, desynchronizing the operand stack.
        // That leak was masked by stores that consume a single value, but it
        // desynchronizes any surrounding prepared Reference and can surface as
        // a spurious assignment error for `C = class { [k]... }`.
        compile_expr(expression, func, ctx);
        func.emit_bare(Opcode::DefineClassFieldKey);
    }
    ctx.private_scopes.pop();
    if let Some(slot) = inner_name_slot {
        // ClassDefinitionEvaluation initializes the immutable inner name only
        // after heritage and computed keys have been evaluated, but before
        // static fields and blocks run. Keep the class on the stack for both
        // the static initializer and the surrounding declaration/expression.
        func.emit_bare(Opcode::Dup);
        func.emit(Instruction::new(Opcode::InitLocal, slot));
    }
    if let Some(initializer) = class.static_initializer {
        func.emit_bare(Opcode::Dup);
        func.emit(Instruction::new(Opcode::LdaFunction, initializer as u16));
        func.emit(Instruction::new(Opcode::CallMethod, 0));
        func.emit_bare(Opcode::Pop);
    }
    func.emit_bare(Opcode::DeactivateClassPrivateEnvironment);
}

/// Compile one class static block as its own strict, method-like function.
/// Each block needs independent Variable and Lexical Environments; the hidden
/// class static initializer only sequences their calls with static fields.
fn compile_class_static_block(
    span: js_syntax::Span,
    body: &[Stmt],
    _parent: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) -> u32 {
    let id = (ctx.functions.len() + 1) as u32;
    ctx.functions.push(BytecodeFunction::default());
    let mut block = BytecodeFunction::new(span, "<class-static-block>", 0);
    block.is_strict = true;
    block.is_method = true;

    ctx.scopes.push(Scope::function());
    ctx.strict_stack.push(true);
    ctx.function_with_bases.push(ctx.with_depth);
    ctx.function_dispose_bases.push(ctx.dispose_depth);
    preallocate_function_body_bindings(body, &mut block, ctx, false);
    capture_visible_environment(ctx);

    compile_stmt_list_body(body, &mut block, ctx);
    block.emit_bare_at(Opcode::LdaUndefined, span);
    block.emit_bare_at(Opcode::Return, span);
    block.annotate_since(0, span);
    block.upvalues = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|binding| binding.spec)
        .collect();
    block.upvalue_names = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|binding| binding.name.clone())
        .collect();

    ctx.scopes.pop();
    ctx.strict_stack.pop();
    ctx.function_with_bases.pop();
    ctx.function_dispose_bases.pop();
    ctx.functions[id as usize - 1] = block;
    id
}

/// Compile a function body (a `Vec<Stmt>`).
fn compile_stmt_list_body(body: &[Stmt], func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    let items: Vec<_> = body
        .iter()
        .map(|s| js_syntax::ast::ProgramItem::Stmt(s.clone()))
        .collect();
    compile_block(&items, func, ctx, false);
}

/// Compile a function body after its direct FunctionDeclarations have already
/// been instantiated by `compile_direct_function_initializers`.
fn compile_function_stmt_list_body(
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
fn extract_literal_import_attributes(options: Option<&Expr>) -> Option<Vec<(String, String)>> {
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

fn compile_expr(expr: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    let start_pc = func.code.len();
    match expr {
        Expr::Lit(lit) => compile_lit(lit, func, ctx),
        Expr::Ident { name, .. } => load_ident(name, func, ctx),
        Expr::Paren { expr, .. } => compile_expr(expr, func, ctx),
        Expr::Unary { op, arg, .. } => match op {
            js_syntax::ast::op::UnaryOp::Delete => compile_delete(arg, func, ctx),
            js_syntax::ast::op::UnaryOp::Typeof => compile_typeof(arg, func, ctx),
            _ => {
                compile_expr(arg, func, ctx);
                func.emit_bare(
                    Opcode::for_unaryop(*op).expect("non-delete unary opcode must lower"),
                );
            }
        },
        Expr::Binary {
            op, left, right, ..
        } => {
            compile_expr(left, func, ctx);
            compile_expr(right, func, ctx);
            emit_binop(*op, func);
        }
        Expr::PrivateIn {
            name, right, span, ..
        } => {
            compile_expr(right, func, ctx);
            let private = ctx.private_name_constant(name, *span);
            func.emit(Instruction::new(Opcode::PrivateIn, private));
        }
        Expr::Logical {
            op, left, right, ..
        } => {
            // Short-circuit. `a && b`: if a falsy, result is a; else b.
            // JumpIf* pops the test, so Dup first to retain `a` as the result
            // on the taken branch.
            compile_expr(left, func, ctx);
            func.emit_bare(Opcode::Dup);
            if *op == BinOp::NullishCoal {
                let rhs = emit_placeholder(func, Opcode::JumpIfNullish);
                let done = emit_placeholder(func, Opcode::Jump);
                patch(func, rhs, func.here());
                func.emit_bare(Opcode::Pop);
                compile_expr(right, func, ctx);
                patch(func, done, func.here());
                func.annotate_since(start_pc, expr.span());
                return;
            }
            let jmp = match op {
                BinOp::And => emit_placeholder(func, Opcode::JumpIfFalse),
                BinOp::Or => emit_placeholder(func, Opcode::JumpIfTrue),
                _ => unreachable!("logical expression has a logical operator"),
            };
            // Fall-through (a had the "continue" truthiness): drop `a`, push `b`.
            func.emit_bare(Opcode::Pop);
            compile_expr(right, func, ctx);
            patch(func, jmp, func.here());
        }
        Expr::Update {
            op, prefix, arg, ..
        } => {
            compile_update(*op, *prefix, arg, func, ctx, expr.span());
        }
        Expr::TemplateLit {
            quasis,
            expressions,
            ..
        } => {
            // Concatenate: quasi0, then for each (expr, quasi_i) push + Add.
            let mut first = true;
            let mut exprs = expressions.iter();
            for (cooked, raw) in quasis {
                let text = cooked.clone().unwrap_or_else(|| raw.clone());
                let idx = ctx.constants.intern_str(text);
                func.emit(Instruction::new(Opcode::LdaConst, idx));
                if !first {
                    func.emit_bare(Opcode::Add);
                }
                first = false;
                if let Some(e) = exprs.next() {
                    compile_expr(e, func, ctx);
                    func.emit_bare(Opcode::ToString);
                    func.emit_bare(Opcode::Add);
                }
            }
        }
        Expr::TaggedTemplate { tag, template, .. } => {
            compile_tagged_template(tag, template, func, ctx);
        }
        Expr::Array { elements, .. } => {
            use js_syntax::ast::expr::ArrayExprElement;
            let has_spread = elements
                .iter()
                .flatten()
                .any(|e| matches!(e, ArrayExprElement::Spread(_)));
            let has_hole = elements.iter().any(|e| e.is_none());
            if !has_spread && !has_hole {
                // Fast path: fixed element count, no holes.
                let mut count = 0u16;
                for el in elements.iter().flatten() {
                    if let ArrayExprElement::Expr(e) = el {
                        compile_expr(e, func, ctx);
                        count += 1;
                    }
                }
                func.emit(Instruction::new(Opcode::NewArray, count));
                func.annotate_since(start_pc, expr.span());
                return;
            }
            if !has_spread {
                // Hole-aware path: array literals with elisions (`[,]`, `[1,,3]`)
                // must preserve holes — a hole is an absent own property, not
                // `undefined`. We build the array with NewArray(0), define each
                // present element at its proper index via SetProp, then set
                // `length` to the total slot count so trailing/interior holes
                // are reflected correctly (ECMA-262 13.2.4.1 ArrayAccumulation:
                // an elision increases the index without creating a property).
                func.emit(Instruction::new(Opcode::NewArray, 0));
                let arr_tmp = fresh_temp(func, "array-lit");
                func.emit(Instruction::new(Opcode::StaLocal, arr_tmp));
                for (i, el) in elements.iter().enumerate() {
                    if let Some(ArrayExprElement::Expr(e)) = el {
                        compile_expr(e, func, ctx);
                        func.emit(Instruction::new(Opcode::LdaLocal, arr_tmp));
                        let idx = ctx.constants.intern_int(i as i32);
                        func.emit(Instruction::new(Opcode::LdaConst, idx));
                        func.emit_bare(Opcode::SetProp);
                    }
                }
                // Set `length` to the total slot count (SetProp stack order is
                // [value, obj, key], so value goes on the stack first).
                let total = ctx.constants.intern_int(elements.len() as i32);
                func.emit(Instruction::new(Opcode::LdaConst, total));
                func.emit(Instruction::new(Opcode::LdaLocal, arr_tmp));
                let len_key = ctx.constants.intern_str("length");
                func.emit(Instruction::new(Opcode::LdaConst, len_key));
                func.emit_bare(Opcode::SetProp);
                func.emit(Instruction::new(Opcode::LdaLocal, arr_tmp));
                func.annotate_since(start_pc, expr.span());
                return;
            }
            // Spread path: build incrementally.
            func.emit(Instruction::new(Opcode::NewArray, 0));
            for el in elements.iter().flatten() {
                match el {
                    ArrayExprElement::Expr(e) => {
                        compile_expr(e, func, ctx);
                        func.emit_bare(Opcode::ArrayPush);
                    }
                    ArrayExprElement::Spread(src) => {
                        // Drive the iterator protocol via the frozen IterStep /
                        // IterValue opcodes (same as `for-of` and array patterns):
                        // stage the step result in a temp because JumpIfFalse
                        // pops, and feed `[iter, result]` to IterValue so a
                        // value-getter abrupt can mark `[[Done]]`. Stack on
                        // entry: [arr].
                        compile_expr(src, func, ctx); // [arr, src]
                        func.emit_bare(Opcode::GetIterator); // [arr, iter]
                        let it = func.locals.intern("<spread-it>");
                        let step = func.locals.intern("<spread-step>");
                        func.emit(Instruction::new(Opcode::StaLocal, it)); // [arr]
                        let ls = func.here();
                        func.emit(Instruction::new(Opcode::LdaLocal, it)); // [arr, iter]
                        func.emit_bare(Opcode::IterStep); // [arr, result | false]
                        func.emit(Instruction::new(Opcode::StaLocal, step)); // [arr]
                        func.emit(Instruction::new(Opcode::LdaLocal, step)); // [arr, r]
                        let le = emit_placeholder(func, Opcode::JumpIfFalse); // [arr] (done)
                        func.emit(Instruction::new(Opcode::LdaLocal, it)); // [arr, iter]
                        func.emit(Instruction::new(Opcode::LdaLocal, step)); // [arr, iter, result]
                        func.emit_bare(Opcode::IterValue); // [arr, value]
                        func.emit_bare(Opcode::ArrayPush); // [arr]
                        emit_jump(func, Opcode::Jump, ls);
                        patch(func, le, func.here()); // [arr]
                    }
                }
            }
        }
        Expr::Object { props, .. } => {
            func.emit_bare(Opcode::NewObject);
            for p in props {
                match &p.value {
                    ObjectPropValue::Spread(source) => {
                        // Frozen CopyDataProperties contract: [target, source,
                        // excluded] -> [target]. Object spread passes an empty
                        // exclusion list (object rest is the only caller with
                        // non-empty exclusions).
                        compile_expr(source, func, ctx); // [target, source]
                        func.emit(Instruction::new(Opcode::NewArray, 0)); // [target, source, []]
                        func.emit_bare(Opcode::CopyDataProperties); // [target]
                    }
                    ObjectPropValue::Expr(value) => {
                        let proto_setter = !p.computed
                            && !p.method
                            && !p.shorthand
                            && matches!(p.kind, js_syntax::ast::expr::ObjectPropKind::Init)
                            && matches!(
                                &p.key,
                                js_syntax::ast::pat::PropKey::Ident(name)
                                    | js_syntax::ast::pat::PropKey::String(name)
                                    if name == "__proto__"
                            );
                        if proto_setter {
                            // ProtoSetterDefinition is not a property write:
                            // it mutates the literal's [[Prototype]] when the
                            // RHS is Object/null and leaves no own "__proto__".
                            func.emit_bare(Opcode::Dup);
                            compile_expr(value, func, ctx);
                            func.emit_bare(Opcode::SetObjectPrototype);
                        } else if p.computed {
                            // KV order: a computed property name evaluates and
                            // ToPropertyKeys the key BEFORE the value
                            // (§13.2.5.5: ComputedPropertyName step 3 runs
                            // ToPropertyKey, then the value is evaluated). Stash
                            // the converted key in a temp via PrepareMemberRef,
                            // then CreateDataProperty reuses it (ToPropertyKey
                            // is idempotent, so the user conversion runs once).
                            let key_slot = fresh_temp(func, "objlit-key");
                            func.emit_bare(Opcode::Dup); // [obj, obj]
                            compile_prop_key_push(&p.key, true, func, ctx); // [obj, obj, key]
                            func.emit(Instruction::new(Opcode::PrepareMemberRef, key_slot));
                            // [obj, obj]
                            compile_expr(value, func, ctx); // [obj, obj, value]
                            func.emit_bare(Opcode::Swap); // [obj, value, obj]
                            func.emit(Instruction::new(Opcode::LdaLocal, key_slot));
                            // [obj, value, obj, key]
                            // A computed property key names an anonymous
                            // function value at runtime (SetFunctionName with
                            // the computed key, including Symbol `[desc]`).
                            func.emit_bare(Opcode::DefineObjectPropertyNamed); // [obj]
                        } else {
                            func.emit_bare(Opcode::Dup);
                            // NamedEvaluation for a property value that is an
                            // anonymous function/class/arrow (13.2.5.5 step 6.a).
                            let prop_name = static_prop_key_name(&p.key);
                            if let Some(name) = &prop_name {
                                compile_named_evaluation(value, name, func, ctx);
                            } else {
                                compile_expr(value, func, ctx);
                            }
                            func.emit_bare(Opcode::Swap);
                            compile_prop_key_push(&p.key, false, func, ctx);
                            func.emit_bare(Opcode::DefineDataProperty);
                        }
                    }
                    ObjectPropValue::Method(method) => {
                        // MethodDefinition assigns the accessor prefix to the
                        // function's name for static keys (SetFunctionName is
                        // "get " / "set " + key for accessors).
                        let raw_name = match &p.key {
                            js_syntax::ast::pat::PropKey::Ident(name)
                            | js_syntax::ast::pat::PropKey::String(name)
                            | js_syntax::ast::pat::PropKey::Private(name) => Some(name.as_str()),
                            _ => None,
                        };
                        let name = match (p.kind, raw_name) {
                            (js_syntax::ast::expr::ObjectPropKind::Get, Some(n)) => {
                                Some(format!("get {n}").into_boxed_str())
                            }
                            (js_syntax::ast::expr::ObjectPropKind::Set, Some(n)) => {
                                Some(format!("set {n}").into_boxed_str())
                            }
                            _ => raw_name.map(|s| s.into()),
                        };
                        let id = compile_function_value(
                            method.span,
                            name.as_deref(),
                            None,
                            &method.params,
                            FunctionBody::Block(&method.body),
                            false,
                            method.is_async,
                            method.is_generator,
                            func,
                            ctx,
                        );
                        ctx.functions[id as usize - 1].is_method = true;
                        func.emit_bare(Opcode::Dup);
                        func.emit(Instruction::new(Opcode::LdaFunction, id as u16));
                        func.emit_bare(Opcode::Swap);
                        compile_prop_key_push(&p.key, p.computed, func, ctx);
                        let opcode = match p.kind {
                            js_syntax::ast::expr::ObjectPropKind::Get => Opcode::DefineObjectGetter,
                            js_syntax::ast::expr::ObjectPropKind::Set => Opcode::DefineObjectSetter,
                            js_syntax::ast::expr::ObjectPropKind::Init => {
                                Opcode::DefineObjectMethod
                            }
                        };
                        func.emit_bare(opcode);
                    }
                }
            }
        }
        Expr::Member(m) => {
            if has_optional_chain(expr) {
                compile_optional_chain(expr, func, ctx);
            } else if matches!(m.object.as_ref(), Expr::Super(_)) {
                let target = prepare_assignment_target(&Pat::Member(m.clone()), func, ctx)
                    .expect("super member target must prepare");
                load_prepared_assignment(&target, func, ctx);
            } else {
                compile_expr(&m.object, func, ctx);
                if let MemberProp::Private(name) = &m.property {
                    let private = ctx.private_name_constant(name, m.span);
                    func.emit(Instruction::new(Opcode::GetPrivate, private));
                } else {
                    compile_member_key_push(&m.property, func, ctx);
                    func.emit_bare(Opcode::GetProp);
                }
            }
        }
        Expr::New(n) => {
            compile_expr(&n.callee, func, ctx);
            if n.args.iter().any(|arg| matches!(arg, CallArg::Spread(_))) {
                compile_argument_list(&n.args, func, ctx);
                func.emit_bare(Opcode::NewWithArgumentList);
                func.annotate_since(start_pc, expr.span());
                return;
            }
            let mut count = 0u16;
            for a in &n.args {
                match a {
                    CallArg::Expr(e) => compile_expr(e, func, ctx),
                    CallArg::Spread(_) => {
                        ctx.errors.push(Diagnostic::error(
                            expr.span(),
                            "spread in `new` is not supported yet",
                        ));
                        func.emit_bare(Opcode::LdaUndefined);
                    }
                }
                count += 1;
            }
            func.emit(Instruction::new(Opcode::New, count));
        }
        Expr::Conditional {
            test, cons, alt, ..
        } => {
            compile_expr(test, func, ctx);
            let jf = emit_placeholder(func, Opcode::JumpIfFalse);
            compile_expr(cons, func, ctx);
            let je = emit_placeholder(func, Opcode::Jump);
            patch(func, jf, func.here());
            compile_expr(alt, func, ctx);
            patch(func, je, func.here());
        }
        Expr::Sequence { exprs, .. } => {
            for (index, expression) in exprs.iter().enumerate() {
                compile_expr(expression, func, ctx);
                if index + 1 != exprs.len() {
                    func.emit_bare(Opcode::Pop);
                }
            }
            if exprs.is_empty() {
                func.emit_bare(Opcode::LdaUndefined);
            }
        }
        Expr::Assign {
            op, left, right, ..
        } => {
            // Annex B web-compat call target diverts BEFORE the logical-
            // assignment path (which requires a preparable target): same
            // evaluate-then-throw semantics as every other operator.
            if let AssignTarget::Call(call_expr) = left {
                compile_expr(call_expr, func, ctx);
                func.emit_bare(Opcode::Pop);
                func.emit_bare(Opcode::ThrowCallTarget);
                func.annotate_since(start_pc, expr.span());
                return;
            }
            if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
                compile_logical_assignment(*op, left, right, func, ctx);
                func.annotate_since(start_pc, expr.span());
                return;
            }
            match left {
                // Annex B web-compat (`f() = g()`): evaluate the call for its
                // side effects, then throw ReferenceError. The RHS is never
                // evaluated (the reference fails before assignment evaluation).
                AssignTarget::Call(call_expr) => {
                    compile_expr(call_expr, func, ctx);
                    func.emit_bare(Opcode::Pop);
                    func.emit_bare(Opcode::ThrowCallTarget);
                }
                AssignTarget::Ident {
                    name,
                    parenthesized,
                    ..
                } => {
                    if *op == AssignOp::Assign {
                        let target = prepare_assign_target(left, func, ctx)
                            .expect("identifier assignment target must prepare");
                        // NamedEvaluation: `f = function(){}` applies SetFunctionName
                        // with the identifier name (13.15.4 step 1.e, IsIdentifierRef
                        // is true for an identifier assignment target). A
                        // parenthesized target `(f) = …` is not an IdentifierRef,
                        // so no name is inferred.
                        if !*parenthesized {
                            compile_named_evaluation(right, name, func, ctx);
                        } else {
                            compile_expr(right, func, ctx);
                        }
                        func.emit_bare(Opcode::Dup);
                        put_prepared_assignment(target, func, ctx);
                    } else {
                        // Compound: resolve the Reference once, load, op=, then
                        // write through the same Environment Record.
                        let target = prepare_assign_target(left, func, ctx)
                            .expect("identifier assignment target must prepare");
                        load_prepared_assignment(&target, func, ctx);
                        compile_expr(right, func, ctx);
                        emit_binop(compound_to_binop(*op), func);
                        func.emit_bare(Opcode::Dup);
                        put_prepared_assignment(target, func, ctx);
                    }
                }
                AssignTarget::Member(m) => {
                    if *op == AssignOp::Assign {
                        // BKR: evaluate the Reference (object then key) BEFORE the
                        // RHS, then PutValue. The prepared-target machinery
                        // evaluates object/key into temporaries in spec order and
                        // reloads them for the put, so side effects run
                        // base → key(-expr) → RHS, with the base null-check and
                        // the key's ToPropertyKey firing at PutValue (after the
                        // RHS) — matching `a()[b()] = c()` ⇒ a,b,c,b.toString.
                        let _ = m;
                        let target = prepare_assign_target(left, func, ctx)
                            .expect("member assignment target must prepare");
                        compile_expr(right, func, ctx); // [v]
                        func.emit_bare(Opcode::Dup); // [v, v]
                        put_prepared_assignment(target, func, ctx); // [v]
                    } else {
                        let target = prepare_assign_target(left, func, ctx)
                            .expect("member assignment target must prepare");
                        load_prepared_assignment(&target, func, ctx);
                        compile_expr(right, func, ctx);
                        emit_binop(compound_to_binop(*op), func);
                        func.emit_bare(Opcode::Dup);
                        put_prepared_assignment(target, func, ctx);
                    }
                }
                AssignTarget::Pat(pattern) => {
                    if *op != AssignOp::Assign {
                        unreachable!("destructuring targets only permit simple assignment");
                    }
                    compile_expr(right, func, ctx);
                    // Assignment expressions preserve the RHS value while the
                    // pattern consumes a second copy.
                    func.emit_bare(Opcode::Dup);
                    lower_pattern(pattern, PatternMode::PutValue, func, ctx);
                }
            }
        }
        Expr::Call(call) => {
            if has_optional_chain(expr) {
                compile_optional_chain(expr, func, ctx);
                func.annotate_since(start_pc, expr.span());
                return;
            }
            // Method call `obj.m(args)` / `obj[k](args)`: keep `obj` as `this`.
            match transparent_callee(call.callee.as_ref()) {
                Expr::Super(_) => {
                    // GetNewTarget/GetSuperConstructor precede argument-list
                    // evaluation; IsConstructor/Construct follow it.
                    func.emit_bare(Opcode::PrepareSuperCall);
                    if call
                        .args
                        .iter()
                        .any(|arg| matches!(arg, CallArg::Spread(_)))
                    {
                        compile_argument_list(&call.args, func, ctx);
                        func.emit_bare(Opcode::CallSuperWithArgumentList);
                        func.annotate_since(start_pc, expr.span());
                        return;
                    }
                    let mut count = 0u16;
                    for argument in &call.args {
                        match argument {
                            CallArg::Expr(expression) => compile_expr(expression, func, ctx),
                            CallArg::Spread(_) => {
                                ctx.errors.push(Diagnostic::error(
                                    expr.span(),
                                    "spread arguments are not supported yet",
                                ));
                                func.emit_bare(Opcode::LdaUndefined);
                            }
                        }
                        count += 1;
                    }
                    func.emit(Instruction::new(Opcode::CallSuper, count));
                }
                Expr::Member(m) => {
                    if has_optional_chain(transparent_callee(call.callee.as_ref())) {
                        compile_optional_chain_as_callee(
                            transparent_callee(call.callee.as_ref()),
                            func,
                            ctx,
                        );
                    } else if matches!(m.object.as_ref(), Expr::Super(_)) {
                        let target = prepare_assignment_target(&Pat::Member(m.clone()), func, ctx)
                            .expect("super call target must prepare");
                        let receiver = prepared_super_receiver(&target);
                        // CallMethod needs the captured actualThis below the
                        // method value. The super get itself consumes another
                        // copy from the captured Reference.
                        func.emit(Instruction::new(Opcode::LdaLocal, receiver));
                        load_prepared_assignment(&target, func, ctx);
                    } else {
                        compile_expr(&m.object, func, ctx); // [obj]
                        func.emit_bare(Opcode::Dup); // [obj, obj]
                        if let MemberProp::Private(name) = &m.property {
                            let private = ctx.private_name_constant(name, m.span);
                            func.emit(Instruction::new(Opcode::GetPrivate, private));
                        } else {
                            compile_member_key_push(&m.property, func, ctx); // [obj, obj, key]
                            func.emit_bare(Opcode::GetProp); // [obj, method]
                        }
                    }
                    if call
                        .args
                        .iter()
                        .any(|arg| matches!(arg, CallArg::Spread(_)))
                    {
                        compile_argument_list(&call.args, func, ctx);
                        func.emit_bare(Opcode::CallMethodWithArgumentList);
                        func.annotate_since(start_pc, expr.span());
                        return;
                    }
                    let mut count = 0u16;
                    for a in &call.args {
                        if let CallArg::Expr(e) = a {
                            compile_expr(e, func, ctx);
                            count += 1;
                        } else {
                            ctx.errors.push(Diagnostic::error(
                                expr.span(),
                                "spread arguments are not supported yet",
                            ));
                            func.emit_bare(Opcode::LdaUndefined);
                            count += 1;
                        }
                    }
                    func.emit(Instruction::new(Opcode::CallMethod, count));
                }
                _ => compile_value_call(call, func, ctx),
            }
        }
        Expr::Function(f) => {
            let id = compile_function_value(
                f.span,
                f.name.as_deref(),
                f.name.as_deref(),
                &f.params,
                FunctionBody::Block(&f.body),
                false,
                f.is_async,
                f.is_generator,
                func,
                ctx,
            );
            func.emit(Instruction::new(Opcode::LdaFunction, id as u16));
        }
        Expr::Arrow(a) => {
            let body = match &a.body {
                js_syntax::ast::expr::ArrowBody::Block(stmts) => FunctionBody::Block(stmts),
                js_syntax::ast::expr::ArrowBody::Expr(e) => FunctionBody::Expr(e),
            };
            let id = compile_function_value(
                a.span, None, None, &a.params, body, true, a.is_async, false, func, ctx,
            );
            func.emit(Instruction::new(Opcode::LdaFunction, id as u16));
        }
        Expr::Class(c) => {
            compile_class_definition(
                c.span,
                c.name.as_deref(),
                c.name.as_deref(),
                &c.body,
                c.superclass.as_deref(),
                func,
                ctx,
            );
        }
        Expr::This { .. } => func.emit_bare(Opcode::LdaThis),
        Expr::NewTarget(_) => func.emit_bare(Opcode::LdaNewTarget),
        Expr::Yield { arg, delegate, .. } => {
            // Push the operand (undefined only for plain `yield`), then let the
            // VM suspend directly or enter the persistent delegation machine.
            match arg {
                Some(e) => compile_expr(e, func, ctx),
                None => func.emit_bare(Opcode::LdaUndefined),
            }
            func.emit_bare(if *delegate {
                Opcode::YieldStar
            } else {
                Opcode::Yield
            });
        }
        Expr::Await { arg, .. } => {
            compile_expr(arg, func, ctx);
            func.emit_bare(Opcode::Await);
        }
        Expr::ImportCall {
            source,
            phase,
            options,
            ..
        } => {
            // Resolve the static ModuleRequest (specifier + phase + attributes)
            // when the source is a string literal, and record it so the host can
            // preload the correct typed record. The `DynamicImport` opcode
            // carries the request INDEX (not the specifier) so two imports of the
            // same specifier with different attributes resolve to distinct Module
            // Records — the full ModuleRequest is the identity (TC39). A
            // non-literal source has no static request; the sentinel index
            // `u16::MAX` asks the host to resolve its runtime string value.
            let request_index = match source.as_ref() {
                Expr::Lit(Lit::String(_, specifier, _, _)) => {
                    let attributes = extract_literal_import_attributes(options.as_deref());
                    if options.is_none() || attributes.is_some() {
                        let request = crate::module::DynamicModuleRequest {
                            specifier: specifier.as_str().to_string(),
                            phase: *phase,
                            attributes: attributes.unwrap_or_default(),
                        };
                        ctx.intern_dynamic_import_request(request)
                    } else {
                        u16::MAX
                    }
                }
                _ => u16::MAX,
            };
            // Evaluate both expressions in source order. The opcode performs
            // ToString(specifier) and then validates/reads the already-evaluated
            // options object, so every abrupt after promise creation rejects
            // that Promise rather than throwing synchronously.
            compile_expr(source, func, ctx);
            if let Some(opts) = options.as_deref() {
                compile_expr(opts, func, ctx);
            } else {
                func.emit_bare(Opcode::LdaUndefined);
            }
            let opcode = match phase {
                js_syntax::ImportPhase::Eval => Opcode::DynamicImport,
                js_syntax::ImportPhase::Source => Opcode::DynamicImportSource,
                js_syntax::ImportPhase::Defer => Opcode::DynamicImportDefer,
            };
            func.emit(Instruction::new(opcode, request_index));
        }
        Expr::ImportMeta(_) => func.emit_bare(Opcode::GetImportMeta),
        Expr::Regex { pattern, flags, .. } => {
            // Length-prefix the exact UTF-16 payload: a sentinel cannot
            // represent arbitrary RegExp source because U+0000 (and lone
            // surrogates) are valid pattern code units.
            let mut combined = format!("{}:", pattern.len())
                .encode_utf16()
                .collect::<Vec<_>>();
            combined.extend_from_slice(pattern.code_units());
            combined.extend(flags.encode_utf16());
            let idx = ctx
                .constants
                .intern_str(js_syntax::Utf16String::from_code_units(combined));
            func.emit(Instruction::new(Opcode::NewRegex, idx));
        }
        _ => {
            ctx.errors.push(Diagnostic::error(
                expr.span(),
                "this expression kind is not supported yet",
            ));
            func.emit_bare(Opcode::LdaUndefined);
        }
    }
    func.annotate_since(start_pc, expr.span());
}

/// Compile a non-property CallExpression. Kept outside `compile_expr` so the
/// latter's recursive stack frame does not retain all call-lowering locals at
/// every expression depth (deep class/initializer trees otherwise approach the
/// default Rust test-thread stack limit).
fn compile_value_call(call: &CallExpr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    // A call through an Object Environment Record created by `with` uses
    // WithBaseObject() as its `this` value. Preserve that Environment Reference
    // rather than compiling the identifier as a plain value and calling with
    // undefined. Direct eval keeps its dedicated path below.
    let dynamic_name = match transparent_callee(call.callee.as_ref()) {
        Expr::Ident { name, .. } if name != "eval" => {
            let reference = ctx.resolve_var(name);
            ctx.uses_object_environment_name(&reference)
                .then_some(name.as_str())
        }
        _ => None,
    };
    if let Some(name) = dynamic_name {
        let name = ctx.constants.intern_str(name);
        func.emit(Instruction::new(Opcode::GetNameForCall, name));
    } else {
        compile_expr(&call.callee, func, ctx);
    }

    if call
        .args
        .iter()
        .any(|arg| matches!(arg, CallArg::Spread(_)))
    {
        compile_argument_list(&call.args, func, ctx);
        let opcode = if dynamic_name.is_some() {
            Opcode::CallMethodWithArgumentList
        } else if matches!(
            call.callee.as_ref(),
            Expr::Ident { name, .. } if name == "eval"
        ) {
            Opcode::CallDirectEvalWithArgumentList
        } else {
            Opcode::CallWithArgumentList
        };
        if opcode == Opcode::CallDirectEvalWithArgumentList {
            record_direct_eval_environment(func, ctx);
        }
        func.emit_bare(opcode);
        return;
    }

    let mut count = 0u16;
    for argument in &call.args {
        match argument {
            CallArg::Expr(expression) => compile_expr(expression, func, ctx),
            CallArg::Spread(_) => {
                ctx.errors.push(Diagnostic::error(
                    call.span,
                    "spread arguments are not supported yet",
                ));
                func.emit_bare(Opcode::LdaUndefined);
            }
        }
        count += 1;
    }
    let opcode = if dynamic_name.is_some() {
        Opcode::CallMethod
    } else if matches!(
        call.callee.as_ref(),
        Expr::Ident { name, .. } if name == "eval"
    ) {
        Opcode::CallDirectEval
    } else {
        Opcode::Call
    };
    if opcode == Opcode::CallDirectEval {
        record_direct_eval_environment(func, ctx);
    }
    func.emit(Instruction::new(opcode, count));
}

fn transparent_callee(expression: &Expr) -> &Expr {
    match expression {
        Expr::Paren { expr, .. } => transparent_callee(expr),
        _ => expression,
    }
}

fn has_optional_chain(expression: &Expr) -> bool {
    match expression {
        Expr::Member(member) => member.optional || has_optional_chain(member.object.as_ref()),
        Expr::Call(call) => call.optional || has_optional_chain(call.callee.as_ref()),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptionalChainStack {
    Value,
    Reference,
}

fn compile_optional_chain(expression: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    compile_optional_chain_with_reference(expression, func, ctx, false);
}

fn compile_optional_chain_as_callee(
    expression: &Expr,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    compile_optional_chain_with_reference(expression, func, ctx, true);
}

fn compile_optional_chain_with_reference(
    expression: &Expr,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    preserve_reference: bool,
) {
    let mut nullish_jumps: Vec<(u16, usize)> = Vec::new();
    let stack = compile_optional_chain_node(expression, func, ctx, &mut nullish_jumps);
    if stack == OptionalChainStack::Reference && !preserve_reference {
        // A MemberExpression leaves its base below the value so an enclosing
        // CallExpression can preserve `this`. A chain used as a value discards
        // that Reference base.
        func.emit_bare(Opcode::Swap);
        func.emit_bare(Opcode::Pop);
    }
    let completed = emit_placeholder(func, Opcode::Jump);
    let mut exits = Vec::new();
    for (jump, stack_values) in nullish_jumps {
        patch(func, jump, func.here());
        for _ in 0..stack_values {
            func.emit_bare(Opcode::Pop);
        }
        if preserve_reference {
            func.emit_bare(Opcode::LdaUndefined);
        }
        func.emit_bare(Opcode::LdaUndefined);
        exits.push(emit_placeholder(func, Opcode::Jump));
    }
    let end = func.here();
    patch(func, completed, end);
    for exit in exits {
        patch(func, exit, end);
    }
}

fn compile_optional_chain_node(
    expression: &Expr,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    nullish_jumps: &mut Vec<(u16, usize)>,
) -> OptionalChainStack {
    match expression {
        Expr::Member(member) => {
            if matches!(member.object.as_ref(), Expr::Super(_)) {
                let target = prepare_assignment_target(
                    &Pat::Member(Box::new(member.as_ref().clone())),
                    func,
                    ctx,
                )
                .expect("super optional-chain target must prepare");
                let receiver = prepared_super_receiver(&target);
                func.emit(Instruction::new(Opcode::LdaLocal, receiver));
                load_prepared_assignment(&target, func, ctx);
                return OptionalChainStack::Reference;
            }

            let object_stack = if has_optional_chain(member.object.as_ref()) {
                compile_optional_chain_node(member.object.as_ref(), func, ctx, nullish_jumps)
            } else {
                compile_expr(member.object.as_ref(), func, ctx);
                OptionalChainStack::Value
            };
            if object_stack == OptionalChainStack::Reference {
                func.emit_bare(Opcode::Swap);
                func.emit_bare(Opcode::Pop);
            }
            if member.optional {
                func.emit_bare(Opcode::Dup);
                nullish_jumps.push((emit_placeholder(func, Opcode::JumpIfNullish), 1));
            }

            // Retain the base below the property value. This is the Reference
            // record needed if the next chain node is a call.
            func.emit_bare(Opcode::Dup);
            if let MemberProp::Private(name) = &member.property {
                let private = ctx.private_name_constant(name, member.span);
                func.emit(Instruction::new(Opcode::GetPrivate, private));
            } else {
                compile_member_key_push(&member.property, func, ctx);
                func.emit_bare(Opcode::GetProp);
            }
            OptionalChainStack::Reference
        }
        Expr::Call(call) => {
            let callee_stack = if has_optional_chain(call.callee.as_ref()) {
                compile_optional_chain_node(call.callee.as_ref(), func, ctx, nullish_jumps)
            } else if let Expr::Member(member) = transparent_callee(call.callee.as_ref()) {
                compile_optional_chain_node(
                    &Expr::Member(Box::new(member.as_ref().clone())),
                    func,
                    ctx,
                    nullish_jumps,
                )
            } else {
                compile_expr(call.callee.as_ref(), func, ctx);
                OptionalChainStack::Value
            };

            if call.optional {
                func.emit_bare(Opcode::Dup);
                let stack_values = if callee_stack == OptionalChainStack::Reference {
                    2
                } else {
                    1
                };
                nullish_jumps.push((emit_placeholder(func, Opcode::JumpIfNullish), stack_values));
            }

            let spread = call
                .args
                .iter()
                .any(|argument| matches!(argument, CallArg::Spread(_)));
            if spread {
                compile_argument_list(&call.args, func, ctx);
                let opcode = if callee_stack == OptionalChainStack::Reference {
                    Opcode::CallMethodWithArgumentList
                } else if !call.optional
                    && matches!(call.callee.as_ref(), Expr::Ident { name, .. } if name == "eval")
                {
                    record_direct_eval_environment(func, ctx);
                    Opcode::CallDirectEvalWithArgumentList
                } else {
                    Opcode::CallWithArgumentList
                };
                func.emit_bare(opcode);
            } else {
                for argument in &call.args {
                    match argument {
                        CallArg::Expr(expression) => compile_expr(expression, func, ctx),
                        CallArg::Spread(_) => unreachable!("spread was handled above"),
                    }
                }
                let opcode = if callee_stack == OptionalChainStack::Reference {
                    Opcode::CallMethod
                } else if !call.optional
                    && matches!(call.callee.as_ref(), Expr::Ident { name, .. } if name == "eval")
                {
                    record_direct_eval_environment(func, ctx);
                    Opcode::CallDirectEval
                } else {
                    Opcode::Call
                };
                func.emit(Instruction::new(opcode, call.args.len() as u16));
            }
            OptionalChainStack::Value
        }
        _ => {
            compile_expr(expression, func, ctx);
            OptionalChainStack::Value
        }
    }
}

/// Compile the specification's NamedEvaluation operation. The transparent
/// parenthesis recursion is significant for `export default (function() {})`.
fn compile_named_evaluation(
    expr: &Expr,
    inferred_name: &str,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    match expr {
        Expr::Paren { expr, .. } => compile_named_evaluation(expr, inferred_name, func, ctx),
        Expr::Function(function) if function.name.is_none() => {
            let id = compile_function_value(
                function.span,
                Some(inferred_name),
                None,
                &function.params,
                FunctionBody::Block(&function.body),
                false,
                function.is_async,
                function.is_generator,
                func,
                ctx,
            );
            func.emit(Instruction::new(Opcode::LdaFunction, id as u16));
        }
        Expr::Arrow(arrow) => {
            let body = match &arrow.body {
                js_syntax::ast::expr::ArrowBody::Block(statements) => {
                    FunctionBody::Block(statements)
                }
                js_syntax::ast::expr::ArrowBody::Expr(expression) => FunctionBody::Expr(expression),
            };
            let id = compile_function_value(
                arrow.span,
                Some(inferred_name),
                None,
                &arrow.params,
                body,
                true,
                arrow.is_async,
                false,
                func,
                ctx,
            );
            func.emit(Instruction::new(Opcode::LdaFunction, id as u16));
        }
        Expr::Class(class) if class.name.is_none() => {
            compile_class_definition(
                class.span,
                None,
                Some(inferred_name),
                &class.body,
                class.superclass.as_deref(),
                func,
                ctx,
            );
        }
        _ => compile_expr(expr, func, ctx),
    }
}

/// `typeof` is the one identifier operation that does not call GetValue for an
/// unresolvable reference. Encode that distinction directly in bytecode.
fn compile_typeof(arg: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    if let Expr::Paren { expr, .. } = arg {
        compile_typeof(expr, func, ctx);
        return;
    }
    if let Expr::Ident { name, .. } = arg {
        let reference = ctx.resolve_var(name);
        if ctx.uses_dynamic_name(&reference) {
            let name = ctx.constants.intern_str(name);
            func.emit(Instruction::new(Opcode::TypeofName, name));
            return;
        }
        if name != "undefined" && matches!(reference, VarRef::Global) {
            let name = ctx.constants.intern_str(name);
            func.emit(Instruction::new(Opcode::TypeofGlobal, name));
            return;
        }
    }
    compile_expr(arg, func, ctx);
    func.emit_bare(Opcode::Typeof);
}

fn compile_lit(lit: &Lit, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    match lit {
        Lit::Null(_) => func.emit_bare(Opcode::LdaNull),
        Lit::Boolean(_, b) => func.emit_bare(if *b {
            Opcode::LdaTrue
        } else {
            Opcode::LdaFalse
        }),
        Lit::Number(_, n, _) => {
            // Integral literals that fit in i32 take the integer fast path;
            // everything else is stored as a float.
            let idx = if n.fract() == 0.0
                && n.is_finite()
                && *n >= i32::MIN as f64
                && *n <= i32::MAX as f64
            {
                ctx.constants.intern_int(*n as i32)
            } else {
                ctx.constants.intern_num(*n)
            };
            func.emit(Instruction::new(Opcode::LdaConst, idx));
        }
        Lit::String(_, s, _, _) => {
            let idx = ctx.constants.intern_str(s);
            func.emit(Instruction::new(Opcode::LdaConst, idx));
        }
        Lit::BigInt(_, raw) => {
            let idx = ctx.constants.intern_bigint(raw);
            func.emit(Instruction::new(Opcode::LdaConst, idx));
        }
        Lit::TemplateString { cooked, raw, .. } => {
            let value = cooked.as_ref().unwrap_or(raw);
            let idx = ctx.constants.intern_str(value);
            func.emit(Instruction::new(Opcode::LdaConst, idx));
        }
        Lit::Regex { span, .. } => {
            ctx.errors.push(Diagnostic::error(
                *span,
                "this literal kind is not supported yet",
            ));
            func.emit_bare(Opcode::LdaUndefined);
        }
    }
}

fn compile_tagged_template(
    tag: &Expr,
    template: &Expr,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    let method_call = match tag {
        Expr::Member(member) if matches!(member.object.as_ref(), Expr::Super(_)) => {
            let target = prepare_assignment_target(&Pat::Member(member.clone()), func, ctx)
                .expect("super tagged-template target must prepare");
            let receiver = prepared_super_receiver(&target);
            func.emit(Instruction::new(Opcode::LdaLocal, receiver));
            load_prepared_assignment(&target, func, ctx);
            true
        }
        Expr::Member(member) => {
            compile_expr(&member.object, func, ctx);
            func.emit_bare(Opcode::Dup);
            if let MemberProp::Private(name) = &member.property {
                let private = ctx.private_name_constant(name, member.span);
                func.emit(Instruction::new(Opcode::GetPrivate, private));
            } else {
                compile_member_key_push(&member.property, func, ctx);
                func.emit_bare(Opcode::GetProp);
            }
            true
        }
        _ => {
            compile_expr(tag, func, ctx);
            false
        }
    };

    let (cooked, raw, expressions) = match template {
        Expr::Lit(Lit::TemplateString { cooked, raw, .. }) => {
            (vec![cooked.clone()], vec![raw.clone()], &[][..])
        }
        Expr::TemplateLit {
            quasis,
            expressions,
            ..
        } => (
            quasis.iter().map(|(cooked, _)| cooked.clone()).collect(),
            quasis.iter().map(|(_, raw)| raw.clone()).collect(),
            expressions.as_slice(),
        ),
        _ => {
            ctx.errors.push(Diagnostic::error(
                template.span(),
                "tagged template operand is not a template literal",
            ));
            func.emit_bare(Opcode::LdaUndefined);
            return;
        }
    };
    let site = func.template_sites.len() as u16;
    func.template_sites
        .push(crate::module::TemplateSite { cooked, raw });
    func.emit(Instruction::new(Opcode::GetTemplateObject, site));
    for expression in expressions {
        compile_expr(expression, func, ctx);
    }
    let argc = expressions.len() as u16 + 1;
    func.emit(Instruction::new(
        if method_call {
            Opcode::CallMethod
        } else {
            Opcode::Call
        },
        argc,
    ));
}

fn compile_argument_list(
    arguments: &[CallArg],
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    func.emit(Instruction::new(Opcode::NewArray, 0));
    for argument in arguments {
        match argument {
            CallArg::Expr(expression) => {
                compile_expr(expression, func, ctx);
                func.emit_bare(Opcode::ArrayPush);
            }
            CallArg::Spread(expression) => {
                // Spread consumes an iterable via the iterator protocol. We
                // append each value to the argument array; on completion the
                // iterator is exhausted (IterStep returned false), so no extra
                // close is needed on the normal path.
                compile_expr(expression, func, ctx);
                func.emit_bare(Opcode::GetIterator);
                let iterator = fresh_temp(func, "argument-iterator");
                let step = fresh_temp(func, "spread-step");
                func.emit(Instruction::new(Opcode::StaLocal, iterator));
                let next = func.here();
                func.emit(Instruction::new(Opcode::LdaLocal, iterator));
                func.emit_bare(Opcode::IterStep); // [arr, result | false]
                func.emit(Instruction::new(Opcode::StaLocal, step)); // [arr]
                func.emit(Instruction::new(Opcode::LdaLocal, step)); // [arr, result | false]
                                                                     // JumpIfFalse pops its operand; reload the saved result below.
                let completed = emit_placeholder(func, Opcode::JumpIfFalse); // [arr]
                                                                             // IterValue new contract: [iterRecord, result] -> [value].
                func.emit(Instruction::new(Opcode::LdaLocal, iterator)); // [arr, iterRecord]
                func.emit(Instruction::new(Opcode::LdaLocal, step)); // [arr, iterRecord, result]
                func.emit_bare(Opcode::IterValue); // [arr, value]
                func.emit_bare(Opcode::ArrayPush); // [arr]
                emit_jump(func, Opcode::Jump, next);
                patch(func, completed, func.here()); // [arr]
            }
        }
    }
}

/// Emit the opcode(s) for a binary operator. Negated comparisons are lowered as
/// the positive comparison followed by a logical `!`.
fn emit_binop(op: BinOp, func: &mut BytecodeFunction) {
    use BinOp::*;
    match op {
        Add => func.emit_bare(Opcode::Add),
        Sub => func.emit_bare(Opcode::Sub),
        Mul => func.emit_bare(Opcode::Mul),
        Div => func.emit_bare(Opcode::Div),
        Mod => func.emit_bare(Opcode::Mod),
        Exp => func.emit_bare(Opcode::Exp),
        Eq => func.emit_bare(Opcode::Eq),
        NotEq => {
            func.emit_bare(Opcode::Eq);
            func.emit_bare(Opcode::Not);
        }
        StrictEq => func.emit_bare(Opcode::StrictEq),
        StrictNotEq => {
            func.emit_bare(Opcode::StrictEq);
            func.emit_bare(Opcode::Not);
        }
        Lt => func.emit_bare(Opcode::Lt),
        Le => func.emit_bare(Opcode::Le),
        Gt => func.emit_bare(Opcode::Gt),
        Ge => func.emit_bare(Opcode::Ge),
        BitAnd => func.emit_bare(Opcode::BitAnd),
        BitOr => func.emit_bare(Opcode::BitOr),
        BitXor => func.emit_bare(Opcode::BitXor),
        Shl => func.emit_bare(Opcode::Shl),
        Shr => func.emit_bare(Opcode::Shr),
        Ushr => func.emit_bare(Opcode::Ushr),
        Instanceof => func.emit_bare(Opcode::Instanceof),
        In => func.emit_bare(Opcode::In),
        // These normally arrive as `Expr::Logical` and are lowered with
        // control flow. Keep explicit opcodes here so malformed AST input can
        // never silently acquire arithmetic semantics.
        And => func.emit_bare(Opcode::LogicalAnd),
        Or => func.emit_bare(Opcode::LogicalOr),
        NullishCoal => func.emit_bare(Opcode::NullishCoal),
    }
}

/// Lower `delete` according to the kind of Reference produced by its operand.
/// A property reference needs both base and key; an environment binding is not
/// configurable; an unresolvable/global reference is handled without first
/// performing `GetValue`, and a non-reference expression evaluates only for
/// side effects before producing `true`.
fn compile_delete(arg: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    match arg {
        // Parentheses preserve the Reference produced by their operand. In
        // particular, `delete (missing)` must not perform GetValue first and
        // turn an unresolvable sloppy reference into a ReferenceError.
        Expr::Paren { expr, .. } => compile_delete(expr, func, ctx),
        Expr::Member(member) => {
            if matches!(member.object.as_ref(), Expr::Super(_)) {
                let target = prepare_assignment_target(&Pat::Member(member.clone()), func, ctx)
                    .expect("deleted super target must prepare");
                emit_prepared_super_reference(&target, func);
                func.emit_bare(Opcode::DeleteSuperProp);
            } else {
                compile_expr(&member.object, func, ctx);
                compile_member_key_push(&member.property, func, ctx);
                func.emit_bare(if ctx.current_strict() {
                    Opcode::DeletePropStrict
                } else {
                    Opcode::DeleteProp
                });
            }
        }
        Expr::Ident { name, .. } => match ctx.resolve_var(name) {
            _ if ctx.var_target_is_eval_outer() && ctx.eval_outer_var_names.contains(name) => {
                let name = ctx.constants.intern_str(name);
                func.emit(Instruction::new(Opcode::DeleteGlobal, name));
            }
            reference if ctx.uses_dynamic_name(&reference) => {
                let name = ctx.constants.intern_str(name);
                func.emit(Instruction::new(Opcode::DeleteName, name));
            }
            VarRef::Local { .. } | VarRef::Upvalue(_) | VarRef::GlobalLexical => {
                func.emit_bare(Opcode::LdaFalse)
            }
            VarRef::Global => {
                let name = ctx.constants.intern_str(name);
                func.emit(Instruction::new(Opcode::DeleteGlobal, name));
            }
        },
        _ => {
            compile_expr(arg, func, ctx);
            func.emit_bare(Opcode::Pop);
            func.emit_bare(Opcode::LdaTrue);
        }
    }
}

// ---- helpers -------------------------------------------------------------

/// How a variable reference resolves within the current function.
///
/// `Local` carries the scope-chain index (`scope_idx`) where the binding was
/// found, in addition to its frame slot. This distinguishes a binding that
/// lives in the current FUNCTION frame (a `var`/parameter/hoisted name, which
/// `with`-scope may shadow — dynamic lookup) from one that lives in a BLOCK
/// frame (a `let`/`const`/`using`/catch-param, lexically bound and immune to
/// `with`). `uses_dynamic_name` consults `scope_idx` for that decision.
enum VarRef {
    Local {
        slot: u16,
        scope_idx: usize,
    },
    Upvalue(u16),
    /// A top-level `let`/`const`/`class` of THIS Script: lives in the realm's
    /// `global_lexical` (GlobalEnvironmentRecord's Declarative sub-record), not
    /// the global object. Cross-Script lexical bindings (established by an
    /// earlier Script) are unknown at compile time and resolve to `Global`;
    /// `GetGlobal` consults `global_lexical` at runtime so they still resolve.
    GlobalLexical,
    Global,
}

/// Compile `try { B } catch(e?) { C } finally? { F }`.
///
/// Emits a `TryBegin` referencing a handler spec (catch_pc + finally_pc,
/// backpatched), the try body, a `TryEnd` on normal exit, the catch clause,
/// and (if present) a finally block ending in `FinallyEnd`.
fn compile_try(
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
fn for_target_pat(left: &ForTarget) -> &Pat {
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
fn for_target_using_operand(target: &ForTarget) -> Option<u16> {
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
fn for_target_is_using(target: &ForTarget) -> bool {
    for_target_using_operand(target).is_some()
}

fn assign_for_target(target: &ForTarget, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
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
fn compile_for_of(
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
fn compile_for_in(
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
    func.emit_bare(Opcode::GetProp);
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
    func.emit_bare(Opcode::GetProp);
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

/// Declare every identifier in a binding pattern, tagging the allocated slot
/// with `kind`. `var` declarations and hoisted names stay `Var`; a `let`/`const`
/// declarator re-tags its slots so the runtime starts them in the TDZ. A slot
/// already interned as `Let`/`Const` keeps the lexical flavor (a `var`-hoist
/// touching a lexical name is a parser/early error, not encountered here).
fn declare_pattern_names_kind(
    pat: &Pat,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    kind: crate::local::BindingKind,
) {
    let retag = |func: &mut BytecodeFunction, slot: u16| {
        // A `var x` sharing a parameter's name must not downgrade the Parameter
        // slot to Var: `build_locals` seeds Parameter slots with the argument
        // value but Var slots with undefined, so the var declaration would
        // clobber the parameter (S10.2.1_A5.2). Let/const still retag normally.
        let existing = func.locals.kinds().get(slot as usize).copied();
        let downgrades_param = matches!(existing, Some(crate::local::BindingKind::Parameter))
            && matches!(kind, crate::local::BindingKind::Var);
        if !downgrades_param {
            func.locals.set_kind(slot, kind);
        }
    };
    match pat {
        Pat::Ident { name, .. } => {
            // `var` is FUNCTION-scoped (it ignores block/loop/switch/try
            // boundaries): a `var` whose nearest enclosing FUNCTION scope is
            // `<main>` belongs to the realm's GlobalEnvironmentRecord —
            // INCLUDING a `var` declared inside a top-level block/loop
            // (`if (x) { var y }` makes `y` a global property). Only a `var`
            // inside a nested function targets that function's slot.
            // `var_target_is_script_global` captures this without the old
            // `scopes.len() == 1` test, which wrongly sent block-level vars into
            // a `<main>` slot (leaving `globalThis.y` undefined).
            if matches!(kind, crate::local::BindingKind::Var) && ctx.var_target_is_script_global() {
                return;
            }
            if matches!(kind, crate::local::BindingKind::Var) && ctx.var_target_is_eval_outer() {
                return;
            }
            // Lexical bindings (let/const/using/await-using/class) ARE block-
            // scoped. One DIRECTLY at the global-body Script top level belongs to
            // `global_lexical` (Declarative sub-record) — skip the slot so
            // `resolve_var` returns `GlobalLexical`. A lexical inside any block/
            // loop/for-head/nested function keeps the slot model: it binds in the
            // CURRENT frame, reusing the pre-pass slot so a forward-capturing
            // closure and the declarator share one cell.
            if !matches!(kind, crate::local::BindingKind::Var)
                && ctx.lexical_target_is_global
                && ctx.scopes.len() == 1
            {
                return;
            }
            let slot = if matches!(kind, crate::local::BindingKind::Var) {
                ctx.declare_local(func, name)
            } else {
                ctx.declare_lexical_with_kind(func, name, kind)
            };
            retag(func, slot);
        }
        Pat::Array { elements, .. } => {
            for el in elements.iter().flatten() {
                if let js_syntax::ast::pat::ArrayPatElement::Pat(p) = el {
                    declare_pattern_names_kind(p, func, ctx, kind);
                }
            }
        }
        Pat::Object { properties, .. } => {
            for prop in properties {
                match prop {
                    js_syntax::ast::pat::ObjectPatProp::KeyValue { value, .. } => {
                        declare_pattern_names_kind(value, func, ctx, kind)
                    }
                    js_syntax::ast::pat::ObjectPatProp::Rest { arg, .. } => {
                        declare_pattern_names_kind(arg, func, ctx, kind)
                    }
                }
            }
        }
        Pat::Rest { arg, .. } => declare_pattern_names_kind(arg, func, ctx, kind),
        // A default-initializer wrapper (`x = init`) binds the SAME name as its
        // inner leaf, inheriting the enclosing declaration's kind — `const [a = 5]`
        // binds `a` as `Const`, not `Var`. Recursing through the wrong (Var)
        // helper here would re-tag the slot as `Var`, corrupting the entry-renew
        // cell flavor and the runtime's TDZ/immutability enforcement.
        Pat::Assignment { left, .. } => declare_pattern_names_kind(left, func, ctx, kind),
        // A member target (`[a.b] = x`) introduces no binding names.
        Pat::Member(_) => {}
    }
}

fn collect_pattern_binding_names(pattern: &Pat, names: &mut std::collections::HashSet<String>) {
    match pattern {
        Pat::Ident { name, .. } => {
            names.insert(name.clone());
        }
        Pat::Array { elements, .. } => {
            for element in elements.iter().flatten() {
                if let js_syntax::ast::pat::ArrayPatElement::Pat(pattern) = element {
                    collect_pattern_binding_names(pattern, names);
                }
            }
        }
        Pat::Object { properties, .. } => {
            for property in properties {
                match property {
                    js_syntax::ast::pat::ObjectPatProp::KeyValue { value, .. } => {
                        collect_pattern_binding_names(value, names)
                    }
                    js_syntax::ast::pat::ObjectPatProp::Rest { arg, .. } => {
                        collect_pattern_binding_names(arg, names)
                    }
                }
            }
        }
        Pat::Rest { arg, .. } | Pat::Assignment { left: arg, .. } => {
            collect_pattern_binding_names(arg, names)
        }
        Pat::Member(_) => {}
    }
}

/// Bind the value on top of the operand stack into `pat`, consuming it.
/// Supports identifier, nested array/object patterns, and defaults (`x = d`).
/// Rest elements/properties are collected into a fresh array (basic).
/// The two leaf-storage modes of the unified pattern walker.
///
/// - `InitializeBinding` corresponds to ECMA-262 `BindingInitialization` /
///   `IteratorBindingInitialization`: the binding cell already exists (created
///   by the declaration / parameter / catch hoisting), and we write into it.
/// - `PutValue` corresponds to `DestructuringAssignmentEvaluation` and
///   `KeyedDestructuringAssignmentEvaluation`: leaves are real References that
///   must be evaluated before and stored after the source value is obtained.
///
/// Everything else — array iterator protocol, object property reads, default
/// initializers, rest, computed-key evaluation order, NamedEvaluation — is
/// shared. Only `store_leaf_value` branches on `mode`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum PatternMode {
    InitializeBinding,
    PutValue,
}

/// Emit FunctionDeclarationInstantiation's positional parameter prologue.
/// Ordinary formals read their scratch slot; a rest formal creates a fresh
/// current-realm Array from the invocation's remaining arguments before the
/// shared binding-pattern walker initializes its inner binding.
fn lower_parameter_patterns(
    parameters: &[(u16, &Pat)],
    function: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    for (scratch, pattern) in parameters {
        if let Pat::Rest { arg, .. } = pattern {
            function.emit(Instruction::new(Opcode::LdaRestArgs, *scratch));
            lower_pattern(arg, PatternMode::InitializeBinding, function, ctx);
        } else {
            function.emit(Instruction::new(Opcode::LdaLocal, *scratch));
            lower_pattern(pattern, PatternMode::InitializeBinding, function, ctx);
        }
    }
}

/// The unified recursive pattern walker. The value to bind/assign is on top of
/// the stack on entry; the walker consumes it.
fn lower_pattern(pat: &Pat, mode: PatternMode, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    match pat {
        // --- leaves -------------------------------------------------------
        Pat::Ident { name, .. } => store_leaf_value(name, mode, None, func, ctx),
        Pat::Member(_) => {
            // PutValue path: evaluate the Reference now (the value is already on
            // the stack above any reference temporaries). For binding mode this
            // is a parser error and never reached.
            let prepared = prepare_assignment_target(pat, func, ctx)
                .expect("member assignment target must prepare");
            put_prepared_assignment(prepared, func, ctx);
        }
        // --- default / rest wrappers -------------------------------------
        Pat::Assignment { left, right, .. } => {
            // `value === undefined ? default : value`
            func.emit_bare(Opcode::Dup);
            func.emit_bare(Opcode::LdaUndefined);
            func.emit_bare(Opcode::StrictEq);
            let keep = emit_placeholder(func, Opcode::JumpIfFalse);
            func.emit_bare(Opcode::Pop);
            // NamedEvaluation: anonymous function/class/arrow defaults take the
            // inferred binding name from the outer pattern, not the literal.
            if let Some(inferred) = pattern_leaf_name(left) {
                compile_named_evaluation(right, &inferred, func, ctx);
            } else {
                compile_expr(right, func, ctx);
            }
            patch(func, keep, func.here());
            lower_pattern(left, mode, func, ctx);
        }
        Pat::Rest { arg, .. } => {
            // A bare rest wrapper (rare; usually nested inside an Array). Hand
            // the value straight through to the inner pattern.
            lower_pattern(arg, mode, func, ctx);
        }
        // --- array pattern: full iterator protocol -----------------------
        Pat::Array { elements, .. } => lower_array_pattern(elements, mode, func, ctx),
        // --- object pattern ----------------------------------------------
        Pat::Object { properties, .. } => lower_object_pattern(properties, mode, func, ctx),
    }
}

/// Determine the inferred name to apply to an anonymous default initializer.
/// For `{ a = () => {} }` the function-name source is the binding `a`; for a
/// member target (`{ a: b.c = () => {} }`) the AssignmentElement rule names
/// only IdentifierReference targets — a member expression is not an identifier
/// ref, so the function stays anonymous (name ""), hence None here. Nested
/// patterns (array/object) have no leaf name of their own.
fn pattern_leaf_name(pat: &Pat) -> Option<String> {
    match pat {
        Pat::Ident { name, .. } => Some(name.clone()),
        Pat::Assignment { left, .. } | Pat::Rest { arg: left, .. } => pattern_leaf_name(left),
        // Member/private targets are not IdentifierReferences: the initializer
        // remains anonymous per the AssignmentElement IsIdentifierRef gate.
        Pat::Member(_) => None,
        Pat::Array { .. } | Pat::Object { .. } => None,
    }
}

/// The static string form of an object property key, for NamedEvaluation of
/// anonymous default initializers. Returns None for computed keys (no static
/// name) and for private keys (private names are not string property keys for
/// SetFunctionName purposes — they receive a private-name-based name that the
/// VM derives, so we don't pre-synthesize one here).
fn static_prop_key_name(key: &js_syntax::ast::pat::PropKey) -> Option<String> {
    use js_syntax::ast::pat::PropKey;
    match key {
        PropKey::Ident(s) | PropKey::String(s) => Some(s.clone()),
        PropKey::Number(n) => Some(number_to_property_key_string(*n)),
        PropKey::Private(_) | PropKey::Computed(_) => None,
    }
}

/// Format a numeric property key the way Number::toString would for an
/// integer index (matching the compiler's existing numeric-key handling in
/// `compile_prop_key_push`, which interns integral values as Int constants).
fn number_to_property_key_string(n: f64) -> String {
    if n.fract() == 0.0 && n.is_finite() && n.abs() < 1e21 {
        // Whole numbers print without a decimal point.
        if n >= 0.0 {
            format!("{}", n as i64)
        } else {
            format!("{}", n as i64)
        }
    } else {
        format!("{}", n)
    }
}

/// Write the value on top of the stack into a leaf target.
///
/// `ident_name` and `prepared` are mutually exclusive: an identifier leaf has a
/// name, a member/private/super leaf has a prepared Reference. In
/// `InitializeBinding` mode only identifiers are valid (member targets in a
/// binding pattern are a parser error and never reach here).
fn store_leaf_value(
    ident_name: &str,
    mode: PatternMode,
    prepared: Option<PreparedAssignmentTarget>,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    match mode {
        PatternMode::InitializeBinding => {
            // InitializeBoundName: write the already-created binding cell. This
            // path preserves TDZ/immutability and never does `with`-style
            // environment lookup.
            store_binding_ident(ident_name, func, ctx);
        }
        PatternMode::PutValue => {
            if let Some(target) = prepared {
                put_prepared_assignment(target, func, ctx);
            } else {
                // PutValue on an unqualified identifier reference.
                store_ident(ident_name, func, ctx);
            }
        }
    }
}

/// A Reference Record lowered into stable temporary slots. Destructuring must
/// evaluate a non-pattern target before reading the source property/iterator,
/// while PutValue happens afterwards.
#[derive(Clone)]
enum PreparedAssignmentTarget {
    Ident(String),
    DynamicIdent {
        reference: u16,
    },
    Private {
        object: u16,
        private_name: u16,
    },
    Property {
        object: u16,
        key: u16,
    },
    /// A captured Super Reference. `receiver` is resolved before the computed
    /// key expression; `base` is snapped afterwards but before ToPropertyKey.
    Super {
        base: u16,
        receiver: u16,
        key: u16,
    },
}

fn prepared_super_receiver(target: &PreparedAssignmentTarget) -> u16 {
    match target {
        PreparedAssignmentTarget::Super { receiver, .. } => *receiver,
        _ => unreachable!("expected a prepared super Reference"),
    }
}

/// Push the captured `[base, receiver, key]` components of a Super Reference.
fn emit_prepared_super_reference(target: &PreparedAssignmentTarget, func: &mut BytecodeFunction) {
    match target {
        PreparedAssignmentTarget::Super {
            base,
            receiver,
            key,
        } => {
            func.emit(Instruction::new(Opcode::LdaLocal, *base));
            func.emit(Instruction::new(Opcode::LdaLocal, *receiver));
            func.emit(Instruction::new(Opcode::LdaLocal, *key));
        }
        _ => unreachable!("expected a prepared super Reference"),
    }
}

fn fresh_temp(func: &mut BytecodeFunction, purpose: &str) -> u16 {
    let next = func.locals.slot_count();
    func.locals.intern(format!("<{purpose}-{next}>"))
}

/// Whether a pattern's DestructuringAssignmentTarget is a non-pattern Reference
/// (member, private, super, or identifier). Per ECMA-262 13.15.5.5 step 1, such
/// a target's Reference is evaluated *before* the iterator is stepped.
/// Assignment/Rest wrappers are transparent (their inner target decides).
fn target_is_reference(pat: &Pat) -> bool {
    match pat {
        Pat::Ident { .. } | Pat::Member(_) => true,
        Pat::Assignment { left, .. } | Pat::Rest { arg: left, .. } => target_is_reference(left),
        Pat::Array { .. } | Pat::Object { .. } => false,
    }
}

/// Evaluate the Reference part of a destructuring leaf without fetching or
/// writing its value. This implements the ordering required by
/// Keyed/IteratorDestructuringAssignmentEvaluation.
fn prepare_assignment_target(
    pat: &Pat,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) -> Option<PreparedAssignmentTarget> {
    match pat {
        Pat::Ident { name, .. } => Some(prepare_identifier_target(name, func, ctx)),
        Pat::Assignment { left, .. } | Pat::Rest { arg: left, .. } => {
            prepare_assignment_target(left, func, ctx)
        }
        Pat::Member(member) => {
            if matches!(member.object.as_ref(), Expr::Super(_)) {
                let receiver = fresh_temp(func, "super-ref-receiver");
                // SuperProperty evaluation obtains actualThis before the key
                // expression. In a derived constructor this is the TDZ check:
                // a missing `super()` throws before any key side effect.
                func.emit_bare(Opcode::LdaThis);
                func.emit(Instruction::new(Opcode::StaLocal, receiver));

                let key = fresh_temp(func, "destr-ref-super-key");
                compile_member_key_push(&member.property, func, ctx);
                func.emit(Instruction::new(Opcode::StaLocal, key));

                // MakeSuperPropertyReference calls GetSuperBase after the key
                // expression, but GetValue/PutValue call ToPropertyKey later.
                // Snapshot the base at precisely that boundary.
                let base = fresh_temp(func, "super-ref-base");
                func.emit_bare(Opcode::LdaSuperBase);
                func.emit(Instruction::new(Opcode::StaLocal, base));
                return Some(PreparedAssignmentTarget::Super {
                    base,
                    receiver,
                    key,
                });
            }
            let object = fresh_temp(func, "destr-ref-object");
            compile_expr(&member.object, func, ctx);
            func.emit(Instruction::new(Opcode::StaLocal, object));
            if let MemberProp::Private(name) = &member.property {
                let private_name = ctx.private_name_constant(name, member.span);
                Some(PreparedAssignmentTarget::Private {
                    object,
                    private_name,
                })
            } else {
                let key = fresh_temp(func, "destr-ref-key");
                compile_member_key_push(&member.property, func, ctx);
                func.emit(Instruction::new(Opcode::StaLocal, key));
                Some(PreparedAssignmentTarget::Property { object, key })
            }
        }
        Pat::Array { .. } | Pat::Object { .. } => None,
    }
}

fn put_prepared_assignment(
    target: PreparedAssignmentTarget,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    match target {
        PreparedAssignmentTarget::Ident(name) => store_ident(&name, func, ctx),
        PreparedAssignmentTarget::DynamicIdent { reference } => {
            func.emit(Instruction::new(Opcode::PutNameRef, reference));
        }
        PreparedAssignmentTarget::Private {
            object,
            private_name,
        } => {
            func.emit(Instruction::new(Opcode::LdaLocal, object));
            func.emit(Instruction::new(Opcode::SetPrivate, private_name));
        }
        PreparedAssignmentTarget::Property { object, key } => {
            // `SetProp` pops `[value, object, key]`, null-checks the base and
            // ToPropertyKeys the key. For a destructuring/assignment put the key
            // temp holds the RAW property-key expression value, so this is the
            // point at which the user conversion runs (PutValue timing). For a
            // compound put the temp was already converted by the preceding
            // `GetMemberRef`; ToPropertyKey is idempotent on a String/Symbol, so
            // the user conversion still runs exactly once.
            func.emit(Instruction::new(Opcode::LdaLocal, object));
            func.emit(Instruction::new(Opcode::LdaLocal, key));
            func.emit_bare(if ctx.current_strict() {
                Opcode::SetPropStrict
            } else {
                Opcode::SetProp
            });
        }
        PreparedAssignmentTarget::Super {
            base,
            receiver,
            key,
        } => {
            func.emit(Instruction::new(Opcode::LdaLocal, base));
            func.emit(Instruction::new(Opcode::LdaLocal, receiver));
            func.emit(Instruction::new(Opcode::LdaLocal, key));
            func.emit_bare(Opcode::SetSuperProp);
        }
    }
}

fn prepare_assign_target(
    target: &AssignTarget,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) -> Option<PreparedAssignmentTarget> {
    match target {
        AssignTarget::Ident { name, .. } => Some(prepare_identifier_target(name, func, ctx)),
        AssignTarget::Member(member) => {
            prepare_assignment_target(&Pat::Member(member.clone()), func, ctx)
        }
        AssignTarget::Pat(_) | AssignTarget::Call(_) => None,
    }
}

fn load_prepared_assignment(
    target: &PreparedAssignmentTarget,
    func: &mut BytecodeFunction,
    _ctx: &mut CompilerCtx,
) {
    match target {
        PreparedAssignmentTarget::Ident(name) => load_ident(name, func, _ctx),
        PreparedAssignmentTarget::DynamicIdent { reference } => {
            func.emit(Instruction::new(Opcode::GetNameRef, *reference));
        }
        PreparedAssignmentTarget::Private {
            object,
            private_name,
        } => {
            func.emit(Instruction::new(Opcode::LdaLocal, *object));
            func.emit(Instruction::new(Opcode::GetPrivate, *private_name));
        }
        PreparedAssignmentTarget::Property { object, key } => {
            func.emit(Instruction::new(Opcode::LdaLocal, *object));
            func.emit(Instruction::new(Opcode::LdaLocal, *key));
            func.emit(Instruction::new(Opcode::GetMemberRef, *key));
        }
        PreparedAssignmentTarget::Super {
            base,
            receiver,
            key,
        } => {
            func.emit(Instruction::new(Opcode::LdaLocal, *base));
            func.emit(Instruction::new(Opcode::LdaLocal, *receiver));
            func.emit(Instruction::new(Opcode::LdaLocal, *key));
            func.emit(Instruction::new(Opcode::GetSuperProp, *key));
        }
    }
}

fn prepare_identifier_target(
    name: &str,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) -> PreparedAssignmentTarget {
    let resolved = ctx.resolve_var(name);
    // A statically-known local/upvalue/global-lexical already encodes a stable
    // declarative Reference in its bytecode operand. Runtime retention is only
    // needed when an object/dynamic Environment Record participates, or for a
    // Global Object Record whose property can disappear between GetValue and
    // PutValue.
    if !ctx.uses_dynamic_name(&resolved)
        && (!matches!(resolved, VarRef::Global) || ctx.is_declared_global_object_binding(name))
    {
        return PreparedAssignmentTarget::Ident(name.to_string());
    }
    let reference = fresh_temp(func, "name-ref");
    let name = ctx.constants.intern_str(name);
    func.emit(Instruction::new(Opcode::LdaConst, name));
    func.emit(Instruction::new(
        if ctx.current_strict() {
            Opcode::PrepareNameRefStrict
        } else {
            Opcode::PrepareNameRef
        },
        reference,
    ));
    PreparedAssignmentTarget::DynamicIdent { reference }
}

fn assignment_target_name(target: &AssignTarget) -> Option<String> {
    match target {
        AssignTarget::Ident { name, .. } => Some(name.clone()),
        AssignTarget::Member(member) => match &member.property {
            MemberProp::Ident(name) => Some(name.clone()),
            MemberProp::Private(name) => Some(format!("#{name}")),
            MemberProp::Computed(_) => None,
        },
        AssignTarget::Pat(_) | AssignTarget::Call(_) => None,
    }
}

fn compile_logical_assignment(
    op: AssignOp,
    left: &AssignTarget,
    right: &Expr,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    let Some(target) = prepare_assign_target(left, func, ctx) else {
        ctx.errors.push(Diagnostic::error(
            right.span(),
            "logical assignment requires a simple assignment target",
        ));
        func.emit_bare(Opcode::LdaUndefined);
        return;
    };
    load_prepared_assignment(&target, func, ctx);
    func.emit_bare(Opcode::Dup);

    let short_circuit = match op {
        AssignOp::And => Some(emit_placeholder(func, Opcode::JumpIfFalse)),
        AssignOp::Or => Some(emit_placeholder(func, Opcode::JumpIfTrue)),
        AssignOp::Nullish => None,
        _ => unreachable!("non-logical assignment passed to logical lowering"),
    };
    let nullish_rhs = if op == AssignOp::Nullish {
        Some(emit_placeholder(func, Opcode::JumpIfNullish))
    } else {
        None
    };
    let non_nullish_end = nullish_rhs.map(|_| emit_placeholder(func, Opcode::Jump));
    let rhs_start = func.here();
    if let Some(jump) = nullish_rhs {
        patch(func, jump, rhs_start);
    }
    func.emit_bare(Opcode::Pop);
    if let Some(name) = assignment_target_name(left) {
        compile_named_evaluation(right, &name, func, ctx);
    } else {
        compile_expr(right, func, ctx);
    }
    func.emit_bare(Opcode::Dup);
    put_prepared_assignment(target, func, ctx);
    let end = func.here();
    if let Some(jump) = short_circuit {
        patch(func, jump, end);
    }
    if let Some(jump) = non_nullish_end {
        patch(func, jump, end);
    }
}

/// Lower an array destructuring pattern against the iterable on top of the
/// stack. Implements ECMA-262 `IteratorBindingInitialization` /
/// `IteratorDestructuringAssignmentEvaluation` over a real Iterator Record.
///
/// Bytecode shape (consumes the iterable from the stack, leaves nothing):
///
/// ```text
///   GetIterator            ; [iterRecord]
///   StaLocal iter          ; []
///   TryBegin H             ; protected region covers every element + rest
///   <for each element>
///       LdaLocal iter; IterStep   ; [result | false]
///       JumpIfFalse exh    ; consumed; exhausted -> bind undefined for remaining
///       (hole? Pop; continue without IterValue)
///       LdaLocal iter; LdaLocal step; IterValue  ; [value]
///                          ; [iterRecord, result] -> [value]
///       (default? NamedEvaluation when undefined)
///       lower_pattern(element, mode)
///   <rest element>
///       LdaLocal iter; IterCollect   ; [array]
///       lower_pattern(rest_arg, mode)
///   LdaLocal iter; IterClose         ; normal-completion close
///   TryEnd
///   Jump end
/// H:                      ; abrupt completion: thrown value is on the stack
///   LdaLocal iter; IterClose         ; completion-aware close (no-op if done)
///   Throw                 ; re-raise the original exception
/// exh:                    ; iterator exhausted before this element
///   LdaUndefined
///   lower_pattern(element, mode)
///   ... (remaining non-rest elements all bind undefined without stepping)
/// end:
/// ```
///
/// The close scope is emitted once and covers both normal and abrupt exits,
/// matching the spec's IteratorClose / IfAbruptCloseIterator requirements.
fn lower_array_pattern(
    elements: &[Option<js_syntax::ast::pat::ArrayPatElement>],
    mode: PatternMode,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    use js_syntax::ast::pat::ArrayPatElement;

    let iter = fresh_temp(func, "destr-iterator");
    let step = fresh_temp(func, "destr-step");
    func.emit_bare(Opcode::GetIterator); // [iterRecord]
    func.emit(Instruction::new(Opcode::StaLocal, iter)); // []

    // One handler protecting the whole element loop + rest. catch_pc closes
    // the iterator and rethrows; the normal path closes via IterClose before
    // TryEnd. finally_pc is None (FinallyEnd is not used here).
    let spec_idx = func.handlers.len() as u16;
    func.handlers.push(crate::module::HandlerSpec::default());
    func.emit(Instruction::new(Opcode::TryBegin, spec_idx));

    // Only the final element may be a rest.
    let rest_position = match elements.last() {
        Some(Some(ArrayPatElement::Pat(Pat::Rest { .. }))) => Some(elements.len() - 1),
        _ => None,
    };

    // For each non-rest element we may detect exhaustion at runtime. On
    // exhaustion, every remaining non-rest element (this one included) must
    // bind `undefined` WITHOUT another IterStep.
    //
    // We record, for each element, the placeholder for `JumpIfFalse exh_i`
    // (taken when IterStep reports exhaustion). The handler targets are
    // materialized after the loop.
    let n = elements.len();
    let mut exh_branch: Vec<Option<u16>> = vec![None; n];
    // The live and exhausted continuations are mutually exclusive at runtime,
    // but both must compile against the same Reference evaluated before
    // IteratorStep. In particular, re-evaluating a member target in the
    // exhaustion ladder can repeat side effects or call a base expression that
    // changed itself during the first evaluation.
    let mut prepared_targets: Vec<Option<PreparedAssignmentTarget>> = vec![None; n];
    let mut prepared_ready: Vec<Option<u16>> = vec![None; n];

    for (i, element) in elements.iter().enumerate() {
        // Trailing rest consumes the remainder (IterCollect drives the
        // iterator to completion; no prior IterStep needed).
        if Some(i) == rest_position {
            let arg = match element {
                Some(ArrayPatElement::Pat(Pat::Rest { arg, .. })) => arg,
                _ => unreachable!("rest_position only set for a trailing Rest"),
            };
            // ECMA-262 13.15.5.5 AssignmentRestElement step 1: a non-pattern
            // DestructuringAssignmentTarget's Reference is evaluated *before*
            // the iterator is consumed (so a throw from a computed key, or a
            // `yield` in a generator, raises before IterCollect runs).
            let prepared = if mode == PatternMode::PutValue && target_is_reference(arg) {
                prepare_assignment_target(arg, func, ctx)
            } else {
                None
            };
            func.emit(Instruction::new(Opcode::LdaLocal, iter));
            func.emit_bare(Opcode::IterCollect); // [array]
            lower_pattern_value(arg, prepared, mode, None, func, ctx);
            continue;
        }

        let is_hole = matches!(element, None | Some(ArrayPatElement::Hole(_)));
        // ECMA-262 13.15.5.5 AssignmentElement step 1: a non-pattern
        // DestructuringAssignmentTarget's Reference is evaluated *before*
        // IteratorStepValue (the spec note: "Left to right evaluation order is
        // maintained by evaluating a DestructuringAssignmentTarget that is not a
        // destructuring pattern prior to accessing the iterator"). For member /
        // private / super targets this means the base and (computed) key are
        // evaluated before `next()` runs, so a throw from the key raises before
        // the iterator is stepped (and the subsequent IteratorClose observes the
        // pending throw). `prepare_assignment_target` returns None for nested
        // array/object patterns (no Reference to evaluate) and for binding mode.
        let inner_opt = if is_hole {
            None
        } else {
            Some(match element {
                Some(ArrayPatElement::Pat(p)) => p,
                _ => unreachable!("non-hole element must be Pat"),
            })
        };
        let prepared = if mode == PatternMode::PutValue {
            inner_opt.and_then(|inner| {
                if target_is_reference(inner) {
                    prepare_assignment_target(inner, func, ctx)
                } else {
                    None
                }
            })
        } else {
            None
        };
        prepared_targets[i] = prepared.clone();
        if prepared.is_some() {
            let ready = fresh_temp(func, "destr-ref-ready");
            func.emit_bare(Opcode::LdaTrue);
            func.emit(Instruction::new(Opcode::StaLocal, ready));
            prepared_ready[i] = Some(ready);
        }
        // IteratorStep. On `false` (exhausted) jump to this element's handler.
        // JumpIfFalse pops its operand, so stage the step result in a temp local
        // and reload it for IterValue on the live branch. This keeps every
        // exhaustion-handler entry at stack depth 0, matching the fall-through
        // ladder below.
        func.emit(Instruction::new(Opcode::LdaLocal, iter)); // [iter]
        func.emit_bare(Opcode::IterStep); // [result | false]
        func.emit(Instruction::new(Opcode::StaLocal, step)); // []
        func.emit(Instruction::new(Opcode::LdaLocal, step)); // [result | false]
        exh_branch[i] = Some(emit_placeholder(func, Opcode::JumpIfFalse)); // []
        if is_hole {
            // Step only; do NOT IterValue. The reloaded result was consumed by
            // the branch; nothing remains on the stack.
        } else {
            let inner = inner_opt.expect("non-hole element has inner pat");
            // IterValue new contract: [iterRecord, result] -> [value]. The
            // handler carries the iterator record so an abrupt completion from
            // the `value` getter can mark `[[Done]]` true.
            func.emit(Instruction::new(Opcode::LdaLocal, iter)); // [iterRecord]
            func.emit(Instruction::new(Opcode::LdaLocal, step)); // [iterRecord, result]
            func.emit_bare(Opcode::IterValue); // [value]
                                               // Pass the prepared Reference through so PutValue reuses it instead
                                               // of re-evaluating the target. For nested patterns / binding mode
                                               // `prepared` is None and this falls back to the shared walker.
            lower_pattern_value(inner, prepared, mode, None, func, ctx);
        }
    }

    // Normal completion: close the iterator and exit the protected region.
    func.emit(Instruction::new(Opcode::LdaLocal, iter));
    func.emit_bare(Opcode::IterClose); // []
    func.emit_bare(Opcode::TryEnd); // pop handler
    let skip_exh_and_catch = emit_placeholder(func, Opcode::Jump);

    // Per-position exhaustion handlers, emitted as a continuation ladder:
    // handler `i` binds `undefined` for element `i` (when it's a real
    // binding) and then falls through to handler `i+1`. The last handler
    // jumps to the close tail. This guarantees that exhausting at element `i`
    // binds `undefined` for every remaining non-rest element exactly once,
    // with no further IterStep (the iterator is already [[Done]]).
    let mut handler_starts: Vec<u16> = vec![0; n];
    // First emit the finally (abrupt) handler so its PC is fixed. The VM enters
    // it with `completion = Some(Throw(thrown))` and the thrown value off the stack,
    // so `IterClose` observes the pending throw and suppresses any error from
    // `return()` (IteratorClose precedence); `FinallyEnd` then re-raises.
    let finally_pc = func.here();
    func.emit(Instruction::new(Opcode::LdaLocal, iter));
    func.emit_bare(Opcode::IterClose);
    func.emit_bare(Opcode::FinallyEnd);

    // We emit one handler per position in order; each handler falls through
    // to the next, so only the last needs an explicit jump to the close.
    let mut tail_jump_to_close: Option<u16> = None;
    for pos in 0..n {
        // The previous handler's "fall through" is actually a Jump we patch
        // to land here (continuation). Holes/rest have no jump slot.
        handler_starts[pos] = func.here();
        // If this is the rest position, binding undefined is wrong: the rest
        // should collect [] (IterCollect on a done iterator yields []). But
        // since exhaustion can only be detected at a stepping element before
        // the rest, and the rest handler here is only reached via fall-through
        // from a prior exhaustion, the correct behavior is to bind [] for the
        // rest. IterCollect on a [[Done]] iterator produces an empty array.
        if Some(pos) == rest_position {
            let arg = match &elements[pos] {
                Some(ArrayPatElement::Pat(Pat::Rest { arg, .. })) => arg,
                _ => unreachable!(),
            };
            func.emit(Instruction::new(Opcode::LdaLocal, iter));
            func.emit_bare(Opcode::IterCollect); // [array]
            lower_pattern(arg, mode, func, ctx);
        } else {
            let is_hole = matches!(&elements[pos], None | Some(ArrayPatElement::Hole(_)));
            if !is_hole {
                let inner = match &elements[pos] {
                    Some(ArrayPatElement::Pat(p)) => p,
                    _ => unreachable!(),
                };
                if let (Some(prepared), Some(ready)) =
                    (prepared_targets[pos].clone(), prepared_ready[pos])
                {
                    // This continuation is shared by two paths. A direct
                    // exhaustion jump from this element has already evaluated
                    // its Reference; fallthrough from an earlier exhausted
                    // element skipped the main-loop preparation instructions.
                    // Distinguish those cases so every Reference is evaluated
                    // exactly once and before its own default initializer.
                    func.emit(Instruction::new(Opcode::LdaLocal, ready));
                    let prepare_here = emit_placeholder(func, Opcode::JumpIfFalse);

                    func.emit_bare(Opcode::LdaUndefined);
                    lower_pattern_value(inner, Some(prepared), mode, None, func, ctx);
                    let next = emit_placeholder(func, Opcode::Jump);

                    patch(func, prepare_here, func.here());
                    let prepared_here = prepare_assignment_target(inner, func, ctx);
                    func.emit_bare(Opcode::LdaUndefined);
                    lower_pattern_value(inner, prepared_here, mode, None, func, ctx);
                    patch(func, next, func.here());
                } else {
                    func.emit_bare(Opcode::LdaUndefined);
                    lower_pattern_value(inner, None, mode, None, func, ctx);
                }
            }
            // Holes bind nothing.
        }
        // The previous handler's tail jump (if any) targets the NEXT handler,
        // which is the next iteration's handler_starts. We emit an explicit
        // jump only between non-adjacent handlers; since handlers are emitted
        // back-to-back, fall-through suffices and no jump is needed except
        // from the last handler to the close.
        let _ = tail_jump_to_close.take();
    }
    // After the last handler, jump to the close tail.
    tail_jump_to_close = Some(emit_placeholder(func, Opcode::Jump));

    let real_close_pc = func.here();
    // Reached only via the exhaustion ladder, which jumps out of the protected
    // element loop — pop the handler here so it does not leak past the pattern.
    // IterClose is a documented no-op on a [[Done]] iterator; emitted for
    // symmetry / safety.
    func.emit_bare(Opcode::TryEnd);
    func.emit(Instruction::new(Opcode::LdaLocal, iter));
    func.emit_bare(Opcode::IterClose);
    let end_pc = func.here();

    // Patch: skip the exhaustion+catch region on normal completion.
    patch(func, skip_exh_and_catch, end_pc);
    // Patch the last handler's tail jump to the close.
    if let Some(jmp) = tail_jump_to_close {
        patch(func, jmp, real_close_pc);
    }
    // Patch the per-element exhaustion detection jumps to their handlers.
    // (Holes have no JumpIfFalse slot only if they didn't step — but they DO
    // step in the main loop, so every non-rest element has a slot.)
    for (i, ph) in exh_branch.iter().enumerate() {
        if let Some(p) = ph {
            patch(func, *p, handler_starts[i]);
        }
    }

    func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
        catch_pc: None,
        finally_pc: Some(finally_pc),
    };
}

/// Lower an object destructuring pattern against the source on top of the
/// stack. Implements the object half of BindingInitialization /
/// DestructuringAssignmentEvaluation, including computed-key evaluation order
/// and rest via CopyDataProperties with an explicit exclusion list.
fn lower_object_pattern(
    properties: &[js_syntax::ast::pat::ObjectPatProp],
    mode: PatternMode,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    use js_syntax::ast::pat::ObjectPatProp;

    // RequireObjectCoercible: null/undefined must throw TypeError before any
    // property access. Each (nested) object pattern checks its own source, so a
    // nested object pattern over a nullish value (e.g. `[{x}] = [null]` or
    // `{a: {b}} = {a: null}`) raises rather than silently binding undefined.
    let source = fresh_temp(func, "destr-object");
    func.emit_bare(Opcode::RequireObjectCoercible); // [src] (throws if nullish)
    func.emit(Instruction::new(Opcode::StaLocal, source)); // []

    // In PutValue mode we must evaluate each non-rest target Reference BEFORE
    // reading its property, then PutValue AFTER. `prepare_assignment_target`
    // handles that ordering; for binding mode it is a no-op for nested
    // patterns (returns None) and identifiers resolve to existing cells.

    // Track whether a rest appears. Per spec, rest must be the final property
    // and CopyDataProperties excludes every key selected by earlier props.
    let has_rest = properties
        .iter()
        .any(|p| matches!(p, ObjectPatProp::Rest { .. }));
    // Accumulate evaluated Property Keys for the exclusion list. Each entry is
    // pushed once even for duplicate/computed keys (computed keys are evaluated
    // exactly once and the resulting key reused).
    let excluded_slot = if has_rest {
        let s = fresh_temp(func, "destr-excluded");
        func.emit(Instruction::new(Opcode::NewArray, 0));
        func.emit(Instruction::new(Opcode::StaLocal, s));
        Some(s)
    } else {
        None
    };

    for property in properties {
        match property {
            ObjectPatProp::KeyValue { key, value, .. } => {
                // PropertyName evaluation precedes Reference evaluation, and
                // the key is added to the exclusion list (once) for rest.
                let property_key = fresh_temp(func, "destr-property-key");
                // Evaluation of a computed PropertyName includes
                // ToPropertyKey. Complete that conversion before evaluating
                // the assignment target Reference, but retain the target's own
                // raw computed key until its later PutValue.
                func.emit(Instruction::new(Opcode::LdaLocal, source));
                compile_prop_key_push(key, false, func, ctx);
                func.emit(Instruction::new(Opcode::PrepareMemberRef, property_key));
                func.emit_bare(Opcode::Pop);

                // In PutValue mode, prepare the target Reference now (before
                // the GetProp read). For binding mode this returns None for
                // nested patterns and Some(Ident) for plain identifiers.
                let prepared = if mode == PatternMode::PutValue {
                    prepare_assignment_target(value, func, ctx)
                } else {
                    None
                };

                func.emit(Instruction::new(Opcode::LdaLocal, source));
                func.emit(Instruction::new(Opcode::LdaLocal, property_key));
                func.emit_bare(Opcode::GetProp); // [value]

                if let Some(slot) = excluded_slot {
                    func.emit(Instruction::new(Opcode::LdaLocal, slot));
                    func.emit(Instruction::new(Opcode::LdaLocal, property_key));
                    func.emit_bare(Opcode::ArrayPush); // leaves [value, slot]
                    func.emit_bare(Opcode::Pop); // drop the slot, leaving [value]
                }

                // NamedEvaluation: anonymous default initializers in an
                // object pattern take their inferred name from the ASSIGNMENT
                // TARGET binding (`{ x: arrow = () => {} }` names the arrow
                // `arrow`), per the AssignmentElement rule: when the Initializer
                // is IsAnonymousFunctionDefinition and the target is an
                // IdentifierReference, SetFunctionName(rhsValue,
                // GetReferencedName(lref)) — the referenced name, NOT the
                // property key. Computed keys have no static name.
                let inferred = pattern_leaf_name(value);
                lower_pattern_value(value, prepared, mode, inferred.as_deref(), func, ctx);
            }
            ObjectPatProp::Rest { arg, .. } => {
                // CopyDataProperties: [target, source, excluded] -> [target].
                // Target is the rest leaf's Reference (or a fresh binding cell
                // in binding mode). Build the value via the runtime helper.
                let prepared = if mode == PatternMode::PutValue {
                    prepare_assignment_target(arg, func, ctx)
                } else {
                    None
                };
                let target_obj = fresh_temp(func, "destr-rest-target");
                func.emit_bare(Opcode::NewObject);
                func.emit(Instruction::new(Opcode::StaLocal, target_obj));
                func.emit(Instruction::new(Opcode::LdaLocal, target_obj)); // [target]
                func.emit(Instruction::new(Opcode::LdaLocal, source)); // [target, source]
                if let Some(slot) = excluded_slot {
                    func.emit(Instruction::new(Opcode::LdaLocal, slot)); // [target, source, excluded]
                } else {
                    func.emit(Instruction::new(Opcode::NewArray, 0)); // empty exclusion
                }
                func.emit_bare(Opcode::CopyDataProperties); // [target]
                                                            // For an identifier leaf we want to write the result object
                                                            // into the binding/reference; for a nested pattern we recurse.
                lower_pattern_value(arg, prepared, mode, None, func, ctx);
            }
        }
    }
}

/// Consume the value on top of the stack and write it into `pat` according to
/// `mode`, honoring default initializers and NamedEvaluation. This is the
/// object/keyed counterpart of `lower_pattern`'s leaf dispatch, used after a
/// property read so that the (possibly prepared) target is filled in the
/// correct order.
///
/// `key_inferred_name` is the property-key-derived name to apply to anonymous
/// default initializers (None when the key is computed or this is not an
/// object-property context). For nested defaults we fall back to the leaf's
/// own name per the array-pattern rule.
fn lower_pattern_value(
    pat: &Pat,
    prepared: Option<PreparedAssignmentTarget>,
    mode: PatternMode,
    key_inferred_name: Option<&str>,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    match pat {
        Pat::Assignment { left, right, .. } => {
            // Default: value === undefined ? initializer : value
            func.emit_bare(Opcode::Dup);
            func.emit_bare(Opcode::LdaUndefined);
            func.emit_bare(Opcode::StrictEq);
            let keep = emit_placeholder(func, Opcode::JumpIfFalse);
            func.emit_bare(Opcode::Pop);
            // NamedEvaluation precedence: the object property key wins over a
            // nested leaf name. Within a nested array default the leaf name
            // is used instead (handled by lower_pattern's Assignment arm).
            let inferred = key_inferred_name
                .map(|s| s.to_string())
                .or_else(|| pattern_leaf_name(left));
            if let Some(inferred) = inferred {
                compile_named_evaluation(right, &inferred, func, ctx);
            } else {
                compile_expr(right, func, ctx);
            }
            patch(func, keep, func.here());
            // Once the default is applied the property-key name no longer
            // applies to nested defaults inside `left`.
            lower_pattern_value(left, prepared, mode, None, func, ctx);
        }
        Pat::Ident { name, .. } => {
            store_leaf_value(name, mode, prepared, func, ctx);
        }
        Pat::Member(_) => {
            // Prepared Reference already evaluated; just PutValue.
            if let Some(target) = prepared {
                put_prepared_assignment(target, func, ctx);
            } else {
                // A bare member leaf reached lower_pattern_value without a
                // prepared target only in binding mode, which is illegal.
                let prepared = prepare_assignment_target(pat, func, ctx)
                    .expect("member assignment target must prepare");
                put_prepared_assignment(prepared, func, ctx);
            }
        }
        // Nested array/object patterns fall back to the shared walker, which
        // consumes the value and applies the full sub-pattern.
        _ => lower_pattern(pat, mode, func, ctx),
    }
}

/// Walk a binding pattern and push every identifier leaf into `out`. Shared by
/// the hoisted-binding and lexical-binding collectors and by `declare_pattern_
/// names`/`collect_for_lexical_slots`.
fn collect_pat_bindings(pat: &Pat, out: &mut Vec<String>) {
    match pat {
        Pat::Ident { name, .. } => out.push(name.clone()),
        Pat::Array { elements, .. } => {
            for el in elements.iter().flatten() {
                if let js_syntax::ast::pat::ArrayPatElement::Pat(p) = el {
                    collect_pat_bindings(p, out);
                }
            }
        }
        Pat::Object { properties, .. } => {
            for prop in properties {
                match prop {
                    js_syntax::ast::pat::ObjectPatProp::KeyValue { value, .. } => {
                        collect_pat_bindings(value, out)
                    }
                    js_syntax::ast::pat::ObjectPatProp::Rest { arg, .. } => {
                        collect_pat_bindings(arg, out)
                    }
                }
            }
        }
        Pat::Rest { arg, .. } => collect_pat_bindings(arg, out),
        Pat::Assignment { left, .. } => collect_pat_bindings(left, out),
        Pat::Member(_) => {}
    }
}

/// Pre-pass for function entry: collect the names that HOIST to the function
/// scope — `var` declarations and function declarations — recursing through
/// nested blocks/loops/try/switch/labeled/with bodies (NOT into nested
/// functions, which own their own scopes; a function declaration pushes its own
/// name but does not recurse into its body). Lexical (`let`/`const`/`using`/
/// `await using`/`class`) declarations are skipped here — they are gathered
/// per-scope by [`collect_scope_lexical`] instead. Catch parameters are
/// block-scoped and also skipped here.
fn collect_hoisted(body: &[Stmt], out: &mut Vec<String>, strict: bool) {
    for s in body {
        collect_stmt_hoisted(s, out, strict, true);
    }
}

fn collect_stmt_hoisted(stmt: &Stmt, out: &mut Vec<String>, strict: bool, direct: bool) {
    match stmt {
        Stmt::Block { body, .. } => {
            for statement in body {
                collect_stmt_hoisted(statement, out, strict, false);
            }
        }
        Stmt::Decl(d) => match d.as_ref() {
            Decl::Function(function) if direct || !is_lexical_block_function(function, strict) => {
                collect_decl_hoisted(d, out)
            }
            Decl::Function(_) => {}
            _ => collect_decl_hoisted(d, out),
        },
        Stmt::If { cons, alt, .. } => {
            collect_stmt_hoisted(cons, out, strict, false);
            if let Some(a) = alt {
                collect_stmt_hoisted(a, out, strict, false);
            }
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => {
            collect_stmt_hoisted(body, out, strict, false)
        }
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(d)) = init {
                collect_decl_hoisted(d, out);
            }
            collect_stmt_hoisted(body, out, strict, false);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            if let ForTarget::Var(d) = left {
                collect_decl_hoisted(d, out);
            }
            collect_stmt_hoisted(body, out, strict, false);
        }
        Stmt::Switch { cases, .. } => {
            for c in cases {
                for statement in &c.body {
                    collect_stmt_hoisted(statement, out, strict, false);
                }
            }
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
            ..
        } => {
            for statement in &block.body {
                collect_stmt_hoisted(statement, out, strict, false);
            }
            if let Some(h) = handler {
                // Catch param is block-scoped — not hoisted.
                for statement in &h.body {
                    collect_stmt_hoisted(statement, out, strict, false);
                }
            }
            if let Some(f) = finalizer {
                for statement in f {
                    collect_stmt_hoisted(statement, out, strict, false);
                }
            }
        }
        Stmt::Labeled { body, .. } | Stmt::With { body, .. } => {
            collect_stmt_hoisted(body, out, strict, false)
        }
        // Expression statements, return, throw, break, continue, etc. introduce
        // no hoisted bindings; nested functions are separate scopes.
        _ => {}
    }
}

fn collect_decl_hoisted(decl: &Decl, out: &mut Vec<String>) {
    match decl {
        Decl::Var {
            kind, declarations, ..
        } => {
            // Only `var` hoists; let/const/using/await-using are lexical.
            if matches!(kind, js_syntax::ast::stmt::VarKind::Var) {
                for d in declarations {
                    collect_pat_bindings(&d.name, out);
                }
            }
        }
        Decl::Function(f) => {
            if let Some(n) = &f.name {
                out.push(n.clone());
            }
        }
        // Class declarations are lexical (handled by collect_scope_lexical).
        Decl::Class(_) | Decl::Import { .. } => {}
        // `export` re-exports the named declarations that follow. Recurse so a
        // `export var x` / `export function f` / `export default function f`
        // contributes `x`/`f` to the hoist set (these are the bindings a nested
        // function in the same module must be able to capture). An ANONYMOUS
        // default function/class contributes no hoisted name (it binds the
        // synthetic lexical `*default*` local instead).
        Decl::Export { spec, .. } => match spec {
            ExportSpec::Decl(inner) => collect_decl_hoisted(inner, out),
            ExportSpec::DefaultDecl(inner) => match inner.as_ref() {
                Decl::Function(f) => {
                    if let Some(n) = &f.name {
                        out.push(n.clone());
                    }
                }
                _ => {}
            },
            ExportSpec::Named { .. }
            | ExportSpec::All { .. }
            | ExportSpec::ReExport { .. }
            | ExportSpec::Default(_) => {}
        },
    }
}

/// Pre-pass for a single scope (function top level OR a block): collect the
/// LEXICAL binding names declared DIRECTLY in `stmts` — `let`/`const`/`using`/
/// `await using`/`class` declarations and import bindings. ONE LEVEL ONLY: do
/// NOT recurse into nested blocks, loops, try, switch, or nested functions
/// (those own their own scopes and pre-allocate independently). Catch
/// parameters are handled by the catch's own block pre-allocation. Function
/// declarations are NOT lexical here (the engine treats them as function-scoped
/// — see `collect_hoisted`).
///
/// Returns `(name, kind)` pairs so a block's entry-renew knows each binding's
/// flavor (`let` mutable-TDZ vs. `const`/`using`/`await using` immutable-TDZ)
/// and can mint the correct fresh cell. `class` declarations are `Let`-like;
/// `using`/`await using` are `Const`-like (immutable after initialization).
fn collect_scope_lexical(
    items: &[js_syntax::ast::ProgramItem],
    out: &mut Vec<(String, crate::local::BindingKind)>,
    include_block_functions: bool,
    strict: bool,
) {
    for item in items {
        match item {
            js_syntax::ast::ProgramItem::Stmt(s) => {
                collect_stmt_scope_lexical(s, out, include_block_functions, strict)
            }
            js_syntax::ast::ProgramItem::Decl(d) => {
                collect_decl_scope_lexical(d, out, include_block_functions, strict)
            }
        }
    }
}

fn collect_stmt_scope_lexical(
    stmt: &Stmt,
    out: &mut Vec<(String, crate::local::BindingKind)>,
    include_block_functions: bool,
    strict: bool,
) {
    // Only a bare declaration statement contributes lexical bindings at this
    // level. Block/loop/try bodies are NOT recursed (their own scopes own those
    // bindings).
    if let Stmt::Decl(d) = stmt {
        collect_decl_scope_lexical(d, out, include_block_functions, strict);
    }
}

/// Map a source-level `VarKind` to the runtime cell flavor its binding needs at
/// instantiation time. `using`/`await using` are immutable post-initialization
/// (assigning throws TypeError, exactly like `const`), so they map to `Const`.
fn var_kind_binding_kind(kind: js_syntax::ast::stmt::VarKind) -> Option<crate::local::BindingKind> {
    use js_syntax::ast::stmt::VarKind;
    match kind {
        VarKind::Let => Some(crate::local::BindingKind::Let),
        VarKind::Const | VarKind::Using | VarKind::AwaitUsing => {
            Some(crate::local::BindingKind::Const)
        }
        VarKind::Var => None,
    }
}

fn collect_decl_scope_lexical(
    decl: &Decl,
    out: &mut Vec<(String, crate::local::BindingKind)>,
    include_block_functions: bool,
    strict: bool,
) {
    match decl {
        Decl::Var {
            kind, declarations, ..
        } => {
            if let Some(binding_kind) = var_kind_binding_kind(*kind) {
                for d in declarations {
                    let mut names = Vec::new();
                    collect_pat_bindings(&d.name, &mut names);
                    for n in names {
                        out.push((n, binding_kind));
                    }
                }
            }
        }
        Decl::Class(c) => {
            if let Some(n) = &c.name {
                out.push((n.clone(), crate::local::BindingKind::Let));
            }
        }
        Decl::Import { spec, .. } => match spec {
            ImportSpec::Bare { .. } => {}
            // Import bindings are mutable (`let`-like) and initialized at
            // module-link time, so a TDZ `Let` cell matches their semantics.
            ImportSpec::Namespace { ns, .. } => {
                out.push((ns.clone(), crate::local::BindingKind::Let))
            }
            ImportSpec::Named { items, .. } => {
                out.extend(
                    items
                        .iter()
                        .map(|item| (item.local.clone(), crate::local::BindingKind::Let)),
                );
            }
            ImportSpec::Default {
                local,
                namespace,
                named,
                ..
            } => {
                out.push((local.clone(), crate::local::BindingKind::Let));
                out.extend(
                    namespace
                        .iter()
                        .map(|n| (n.clone(), crate::local::BindingKind::Let)),
                );
                out.extend(
                    named
                        .iter()
                        .map(|item| (item.local.clone(), crate::local::BindingKind::Let)),
                );
            }
        },
        Decl::Export { spec, .. } => match spec {
            ExportSpec::Decl(inner) => {
                collect_decl_scope_lexical(inner, out, include_block_functions, strict)
            }
            ExportSpec::Default(_) => out.push((
                crate::module::DEFAULT_EXPORT_LOCAL.to_string(),
                crate::local::BindingKind::Let,
            )),
            ExportSpec::DefaultDecl(inner) => match inner.as_ref() {
                Decl::Function(function) if function.name.is_none() => out.push((
                    crate::module::DEFAULT_EXPORT_LOCAL.to_string(),
                    crate::local::BindingKind::Let,
                )),
                Decl::Class(class) if class.name.is_none() => out.push((
                    crate::module::DEFAULT_EXPORT_LOCAL.to_string(),
                    crate::local::BindingKind::Let,
                )),
                inner => collect_decl_scope_lexical(inner, out, include_block_functions, strict),
            },
            ExportSpec::Named { .. } | ExportSpec::All { .. } | ExportSpec::ReExport { .. } => {}
        },
        Decl::Function(function)
            if include_block_functions && is_lexical_block_function(function, strict) =>
        {
            if let Some(name) = &function.name {
                out.push((name.clone(), crate::local::BindingKind::Let));
            }
        }
        Decl::Function(_) => {}
    }
}

/// Collect the lexical `(name, kind)` pairs introduced by a `for`/`for-of`/
/// `for-in` head's declaration (the loop's own lexical scope), for block
/// pre-allocation and entry-renew. Returns an empty vec for `var` heads
/// (function-scoped) or pattern targets.
fn collect_for_head_lexical(
    for_init_or_target: ForHeadLexical,
) -> Vec<(String, crate::local::BindingKind)> {
    let mut out = Vec::new();
    match for_init_or_target {
        ForHeadLexical::ForInit(Some(ForInit::Var(d))) => {
            if let Decl::Var {
                kind, declarations, ..
            } = d.as_ref()
            {
                if let Some(binding_kind) = var_kind_binding_kind(*kind) {
                    for dd in declarations {
                        let mut names = Vec::new();
                        collect_pat_bindings(&dd.name, &mut names);
                        for n in names {
                            out.push((n, binding_kind));
                        }
                    }
                }
            }
        }
        ForHeadLexical::ForTarget(ForTarget::Var(d)) => {
            if let Decl::Var {
                kind, declarations, ..
            } = d.as_ref()
            {
                if let Some(binding_kind) = var_kind_binding_kind(*kind) {
                    for dd in declarations {
                        let mut names = Vec::new();
                        collect_pat_bindings(&dd.name, &mut names);
                        for n in names {
                            out.push((n, binding_kind));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// Discriminated argument for [`collect_for_head_lexical`]: a C-style `for`
/// init or a `for-of`/`for-in` target.
enum ForHeadLexical<'a> {
    ForInit(Option<&'a ForInit>),
    ForTarget(&'a ForTarget),
}

/// Collect the `(slot, kind)` pairs for the lexical bindings introduced by a
/// `for (let/const ...; ...)` initializer, for per-iteration fresh-binding.
///
/// Walks the declarator pattern's identifier leaves, resolves each to its
/// already-interned slot (the init's `compile_decl` ran first), and keeps only
/// `Let`/`Const` ones — `var` loop variables are function-scoped and reused
/// across iterations, so they do not get a fresh cell.
fn collect_for_lexical_slots(
    decl: &Decl,
    ctx: &mut CompilerCtx,
) -> Vec<(u16, crate::local::BindingKind)> {
    use crate::local::BindingKind;
    let mut out = Vec::new();
    let Decl::Var {
        kind, declarations, ..
    } = decl
    else {
        return out;
    };
    let target_kind = match kind {
        js_syntax::ast::stmt::VarKind::Let => BindingKind::Let,
        js_syntax::ast::stmt::VarKind::Const
        | js_syntax::ast::stmt::VarKind::Using
        | js_syntax::ast::stmt::VarKind::AwaitUsing => BindingKind::Const,
        // `for (var ...)` — no per-iteration fresh binding.
        js_syntax::ast::stmt::VarKind::Var => return out,
    };
    let mut names: Vec<String> = Vec::new();
    for d in declarations {
        collect_pat_bindings(&d.name, &mut names);
    }
    for name in names {
        if let VarRef::Local { slot, .. } = ctx.resolve_var(&name) {
            out.push((slot, target_kind));
        }
    }
    out
}

/// Push a member property key onto the stack as a Value (string for `.x`,
/// evaluated expr for `[e]`).
fn compile_member_key_push(prop: &MemberProp, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    match prop {
        MemberProp::Ident(n) | MemberProp::Private(n) => {
            let idx = ctx.constants.intern_str(n);
            func.emit(Instruction::new(Opcode::LdaConst, idx));
        }
        MemberProp::Computed(e) => compile_expr(e, func, ctx),
    }
}

/// Push an object-literal property key (string for ident/string/number, or the
/// evaluated computed expr).
fn compile_prop_key_push(
    key: &js_syntax::ast::pat::PropKey,
    computed: bool,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    use js_syntax::ast::pat::PropKey;
    match key {
        PropKey::Ident(n) | PropKey::String(n) | PropKey::Private(n) => {
            let idx = ctx.constants.intern_str(n);
            func.emit(Instruction::new(Opcode::LdaConst, idx));
        }
        PropKey::Number(n) => {
            let idx = if n.fract() == 0.0
                && n.is_finite()
                && *n >= i32::MIN as f64
                && *n <= i32::MAX as f64
            {
                ctx.constants.intern_int(*n as i32)
            } else {
                ctx.constants.intern_num(*n)
            };
            func.emit(Instruction::new(Opcode::LdaConst, idx));
        }
        PropKey::Computed(e) => {
            let _ = computed;
            compile_expr(e, func, ctx);
        }
    }
}

fn load_ident(name: &str, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    if name == "undefined" {
        func.emit_bare(Opcode::LdaUndefined);
        return;
    }
    let reference = ctx.resolve_var(name);
    if ctx.uses_dynamic_name(&reference) {
        let idx = ctx.constants.intern_str(name);
        func.emit(Instruction::new(Opcode::GetName, idx));
        return;
    }
    match reference {
        VarRef::Local { slot, .. } => func.emit(Instruction::new(Opcode::LdaLocal, slot)),
        VarRef::Upvalue(idx) => func.emit(Instruction::new(Opcode::LdaUpvalue, idx)),
        VarRef::GlobalLexical => {
            let idx = ctx.constants.intern_str(name);
            func.emit(Instruction::new(Opcode::GetGlobalLexical, idx));
        }
        VarRef::Global => {
            let idx = ctx.constants.intern_str(name);
            let opcode = if ctx.is_declared_global_object_binding(name) {
                Opcode::GetGlobalObject
            } else {
                Opcode::GetGlobal
            };
            func.emit(Instruction::new(opcode, idx));
        }
    }
}

/// Read a `"use strict"`-style directive from a statement, if it is a leading
/// expression statement whose sole expression is a string literal. Mirrors the
/// `directive` prologue rule of ECMA-262 §11.1.1 (used only to detect strict
/// mode; not a general directive consumer).
fn stmt_directive(stmt: &Stmt) -> Option<(&str, bool)> {
    match stmt {
        Stmt::Expr { expr, .. } => match expr.as_ref() {
            Expr::Lit(Lit::String(_, value, _, escaped)) => Some((value.as_str(), *escaped)),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a function-body statement list opens with a `"use strict"` directive
/// prologue. Only a `Block` body can carry directives (arrow expression bodies
/// cannot); callers pass the block's statements.
fn body_has_use_strict(stmts: &[Stmt]) -> bool {
    stmts
        .iter()
        .map_while(stmt_directive)
        .any(|(value, escaped)| value == "use strict" && !escaped)
}

fn program_item_contains_direct_eval(item: &js_syntax::ast::ProgramItem) -> bool {
    match item {
        js_syntax::ast::ProgramItem::Stmt(stmt) => stmt_contains_direct_eval(stmt),
        js_syntax::ast::ProgramItem::Decl(decl) => decl_contains_direct_eval(decl),
    }
}

fn stmt_contains_direct_eval(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Block { body, .. } => body.iter().any(stmt_contains_direct_eval),
        Stmt::Expr { expr, .. } | Stmt::Throw { arg: expr, .. } => expr_contains_direct_eval(expr),
        Stmt::Decl(decl) => decl_contains_direct_eval(decl),
        Stmt::If {
            test, cons, alt, ..
        } => {
            expr_contains_direct_eval(test)
                || stmt_contains_direct_eval(cons)
                || alt.as_deref().is_some_and(stmt_contains_direct_eval)
        }
        Stmt::Switch { disc, cases, .. } => {
            expr_contains_direct_eval(disc)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_contains_direct_eval)
                        || case.body.iter().any(stmt_contains_direct_eval)
                })
        }
        Stmt::Return { arg, .. } => arg.as_deref().is_some_and(expr_contains_direct_eval),
        Stmt::Try {
            block,
            handler,
            finalizer,
            ..
        } => {
            block.body.iter().any(stmt_contains_direct_eval)
                || handler.as_ref().is_some_and(|handler| {
                    handler
                        .param
                        .as_ref()
                        .is_some_and(pattern_contains_direct_eval)
                        || handler.body.iter().any(stmt_contains_direct_eval)
                })
                || finalizer
                    .as_ref()
                    .is_some_and(|body| body.iter().any(stmt_contains_direct_eval))
        }
        Stmt::While { test, body, .. } | Stmt::DoWhile { test, body, .. } => {
            expr_contains_direct_eval(test) || stmt_contains_direct_eval(body)
        }
        Stmt::For {
            init,
            test,
            update,
            body,
            ..
        } => {
            init.as_ref().is_some_and(|init| match init {
                ForInit::Var(decl) => decl_contains_direct_eval(decl),
                ForInit::Expr(expr) => expr_contains_direct_eval(expr),
            }) || test.as_deref().is_some_and(expr_contains_direct_eval)
                || update.as_deref().is_some_and(expr_contains_direct_eval)
                || stmt_contains_direct_eval(body)
        }
        Stmt::ForIn {
            left, right, body, ..
        }
        | Stmt::ForOf {
            left, right, body, ..
        } => {
            let left_has_eval = match left {
                ForTarget::Var(decl) => decl_contains_direct_eval(decl),
                ForTarget::Pat(pattern) => pattern_contains_direct_eval(pattern),
                ForTarget::Call(expr) => expr_contains_direct_eval(expr),
            };
            left_has_eval || expr_contains_direct_eval(right) || stmt_contains_direct_eval(body)
        }
        Stmt::Labeled { body, .. } => stmt_contains_direct_eval(body),
        Stmt::With { obj, body, .. } => {
            expr_contains_direct_eval(obj) || stmt_contains_direct_eval(body)
        }
        Stmt::Empty(_) | Stmt::Debugger(_) | Stmt::Break { .. } | Stmt::Continue { .. } => false,
    }
}

fn decl_contains_direct_eval(decl: &Decl) -> bool {
    match decl {
        Decl::Var { declarations, .. } => declarations.iter().any(|declaration| {
            pattern_contains_direct_eval(&declaration.name)
                || declaration
                    .init
                    .as_ref()
                    .is_some_and(expr_contains_direct_eval)
        }),
        // Nested function bodies are scanned when their own function scope is
        // compiled, not as part of the enclosing VariableEnvironment.
        Decl::Function(_) | Decl::Import { .. } => false,
        Decl::Class(class) => class_outer_contains_direct_eval(class),
        Decl::Export { spec, .. } => match spec {
            ExportSpec::Default(expr) => expr_contains_direct_eval(expr),
            ExportSpec::DefaultDecl(decl) | ExportSpec::Decl(decl) => {
                decl_contains_direct_eval(decl)
            }
            ExportSpec::Named { .. } | ExportSpec::All { .. } | ExportSpec::ReExport { .. } => {
                false
            }
        },
    }
}

fn class_outer_contains_direct_eval(class: &js_syntax::ast::expr::Class) -> bool {
    class
        .superclass
        .as_deref()
        .is_some_and(expr_contains_direct_eval)
        || class.decorators.iter().any(expr_contains_direct_eval)
        || class.body.iter().any(|member| {
            member.decorators.iter().any(expr_contains_direct_eval)
                || prop_key_contains_direct_eval(&member.key)
        })
}

fn prop_key_contains_direct_eval(key: &js_syntax::ast::pat::PropKey) -> bool {
    matches!(key, js_syntax::ast::pat::PropKey::Computed(expr) if expr_contains_direct_eval(expr))
}

fn pattern_contains_direct_eval(pattern: &Pat) -> bool {
    match pattern {
        Pat::Ident { .. } => false,
        Pat::Array { elements, .. } => elements.iter().flatten().any(|element| match element {
            js_syntax::ast::pat::ArrayPatElement::Pat(pattern) => {
                pattern_contains_direct_eval(pattern)
            }
            js_syntax::ast::pat::ArrayPatElement::Hole(_) => false,
        }),
        Pat::Object { properties, .. } => properties.iter().any(|property| match property {
            js_syntax::ast::pat::ObjectPatProp::KeyValue { key, value, .. } => {
                prop_key_contains_direct_eval(key) || pattern_contains_direct_eval(value)
            }
            js_syntax::ast::pat::ObjectPatProp::Rest { arg, .. } => {
                pattern_contains_direct_eval(arg)
            }
        }),
        Pat::Rest { arg, .. } => pattern_contains_direct_eval(arg),
        Pat::Assignment { left, right, .. } => {
            pattern_contains_direct_eval(left) || expr_contains_direct_eval(right)
        }
        Pat::Member(member) => member_contains_direct_eval(member),
    }
}

fn member_contains_direct_eval(member: &MemberExpr) -> bool {
    expr_contains_direct_eval(&member.object)
        || matches!(&member.property, MemberProp::Computed(expr) if expr_contains_direct_eval(expr))
}

fn assign_target_contains_direct_eval(target: &AssignTarget) -> bool {
    match target {
        AssignTarget::Ident { .. } => false,
        AssignTarget::Member(member) => member_contains_direct_eval(member),
        AssignTarget::Pat(pattern) => pattern_contains_direct_eval(pattern),
        AssignTarget::Call(expr) => expr_contains_direct_eval(expr),
    }
}

fn expr_contains_direct_eval(expr: &Expr) -> bool {
    match expr {
        Expr::Call(call) => {
            matches!(call.callee.as_ref(), Expr::Ident { name, .. } if name == "eval")
                || expr_contains_direct_eval(&call.callee)
                || call.args.iter().any(|arg| match arg {
                    CallArg::Expr(expr) | CallArg::Spread(expr) => expr_contains_direct_eval(expr),
                })
        }
        Expr::Paren { expr, .. }
        | Expr::Unary { arg: expr, .. }
        | Expr::Update { arg: expr, .. }
        | Expr::Spread { arg: expr, .. }
        | Expr::Await { arg: expr, .. }
        | Expr::PrivateIn { right: expr, .. } => expr_contains_direct_eval(expr),
        Expr::Yield { arg, .. } => arg.as_deref().is_some_and(expr_contains_direct_eval),
        Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
            expr_contains_direct_eval(left) || expr_contains_direct_eval(right)
        }
        Expr::Conditional {
            test, cons, alt, ..
        } => {
            expr_contains_direct_eval(test)
                || expr_contains_direct_eval(cons)
                || expr_contains_direct_eval(alt)
        }
        Expr::Assign { left, right, .. } => {
            assign_target_contains_direct_eval(left) || expr_contains_direct_eval(right)
        }
        Expr::Sequence { exprs, .. } => exprs.iter().any(expr_contains_direct_eval),
        Expr::Member(member) => member_contains_direct_eval(member),
        Expr::New(new) => {
            expr_contains_direct_eval(&new.callee)
                || new.args.iter().any(|arg| match arg {
                    CallArg::Expr(expr) | CallArg::Spread(expr) => expr_contains_direct_eval(expr),
                })
        }
        Expr::TaggedTemplate { tag, template, .. } => {
            expr_contains_direct_eval(tag) || expr_contains_direct_eval(template)
        }
        Expr::TemplateLit { expressions, .. } => expressions.iter().any(expr_contains_direct_eval),
        Expr::Array { elements, .. } => elements.iter().flatten().any(|element| match element {
            js_syntax::ast::expr::ArrayExprElement::Expr(expr)
            | js_syntax::ast::expr::ArrayExprElement::Spread(expr) => {
                expr_contains_direct_eval(expr)
            }
        }),
        Expr::Object { props, .. } => props.iter().any(|property| {
            prop_key_contains_direct_eval(&property.key)
                || match &property.value {
                    ObjectPropValue::Expr(expr) | ObjectPropValue::Spread(expr) => {
                        expr_contains_direct_eval(expr)
                    }
                    ObjectPropValue::Method(_) => false,
                }
        }),
        Expr::Class(class) => class_outer_contains_direct_eval(class),
        Expr::ImportCall {
            source, options, ..
        } => {
            expr_contains_direct_eval(source)
                || options.as_deref().is_some_and(expr_contains_direct_eval)
        }
        Expr::Function(_) | Expr::Arrow(_) => false,
        Expr::This(_)
        | Expr::Super(_)
        | Expr::NewTarget(_)
        | Expr::Ident { .. }
        | Expr::Lit(_)
        | Expr::Regex { .. }
        | Expr::ImportMeta(_) => false,
    }
}

fn store_ident(name: &str, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    let reference = ctx.resolve_var(name);
    if ctx.uses_dynamic_name(&reference) {
        let idx = ctx.constants.intern_str(name);
        func.emit(Instruction::new(
            if ctx.current_strict() {
                Opcode::SetNameStrict
            } else {
                Opcode::SetName
            },
            idx,
        ));
        return;
    }
    match reference {
        VarRef::Local { slot, .. } => func.emit(Instruction::new(Opcode::StaLocal, slot)),
        VarRef::Upvalue(idx) => func.emit(Instruction::new(Opcode::StaUpvalue, idx)),
        VarRef::GlobalLexical => {
            let idx = ctx.constants.intern_str(name);
            func.emit(Instruction::new(Opcode::SetGlobalLexical, idx));
        }
        VarRef::Global => {
            let idx = ctx.constants.intern_str(name);
            // Strict-mode PutValue on an unresolved reference must throw
            // ReferenceError rather than create a global property (module code
            // is always strict). Route through `SetName`, whose handler
            // (`set_static_name`) enforces the strict check. Sloppy mode keeps
            // `SetGlobal` to preserve legacy global-property creation.
            if ctx.is_declared_global_object_binding(name) {
                func.emit(Instruction::new(Opcode::SetGlobalObject, idx));
            } else if ctx.current_strict() {
                func.emit(Instruction::new(Opcode::SetNameStrict, idx));
            } else {
                func.emit(Instruction::new(Opcode::SetGlobal, idx));
            }
        }
    }
}

/// BindingInitialization targets the binding created by the declaration; it
/// does not perform object Environment Record name resolution. Emits the
/// `InitializeBinding` opcodes (`InitLocal`/`InitUpvalue`), which write through
/// a TDZ slot exactly once — this is the path that finalizes a `let`/`const`
/// initializer and a destructuring binding pattern.
fn store_binding_ident(name: &str, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    match ctx.resolve_var(name) {
        VarRef::Local { slot, .. } => {
            let kind = func
                .locals
                .kinds()
                .get(slot as usize)
                .copied()
                .unwrap_or(crate::local::BindingKind::Var);
            // Entry-renew model: the slot's fresh TDZ cell was already minted
            // at scope ENTRY (by `enter_block_in_func`'s entry-renew, or at
            // frame build for function/module-top-level lexical bindings, which
            // are TDZ-uninitialized via `build_locals`). The declaration therefore
            // only needs to write the value into the existing cell — no
            // declaration-time `RenewLocal`. Emitting a renew HERE would break
            // the forward-closure invariant: a closure created textually BEFORE
            // the declarator already captured the slot's cell, and a renew now
            // would swap in a DIFFERENT cell, leaving the closure holding the
            // stale TDZ one. Per-iteration fresh cells for `for`/`for-in`/`for-of`
            // are emitted explicitly at the loop back-edge / iteration entry
            // (see `compile_for_of`/`compile_for_in`/C-style `for`).
            //
            // Var/Parameter: SetMutableBinding — the hoisted binding already
            // exists in the function environment, pre-initialized to undefined
            // (`Var`) or the argument (`Parameter`) by `build_locals`, so the
            // declaration assigns over it. Let/Const: InitializeBinding — the
            // slot is TDZ-uninitialized until this declaration runs (one-shot).
            match kind {
                crate::local::BindingKind::Var
                | crate::local::BindingKind::Parameter
                | crate::local::BindingKind::FunctionName => {
                    func.emit(Instruction::new(Opcode::StaLocal, slot));
                }
                crate::local::BindingKind::Let | crate::local::BindingKind::Const => {
                    func.emit(Instruction::new(Opcode::InitLocal, slot));
                }
            }
        }
        VarRef::Upvalue(idx) => {
            if ctx.var_target_is_eval_outer() && ctx.eval_outer_var_names.contains(name) {
                func.emit(Instruction::new(Opcode::StaUpvalue, idx));
            } else {
                func.emit(Instruction::new(Opcode::InitUpvalue, idx));
            }
        }
        VarRef::GlobalLexical => {
            let idx = ctx.constants.intern_str(name);
            func.emit(Instruction::new(Opcode::InitGlobalLexical, idx));
        }
        VarRef::Global => {
            let idx = ctx.constants.intern_str(name);
            func.emit(Instruction::new(Opcode::SetGlobal, idx));
        }
    }
}

/// Whether an update/assignment operand is a `CallExpression` target
/// (Annex B web-compat): a call, a tagged template, or either parenthesized.
fn expr_is_call_target(expr: &Expr) -> bool {
    match expr {
        Expr::Call(_) => true,
        Expr::Paren { expr, .. } => expr_is_call_target(expr),
        _ => false,
    }
}

fn compile_update(
    op: UpdateOp,
    prefix: bool,
    arg: &Expr,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    span: js_syntax::Span,
) {
    // `++`/`--` lower to a type-aware Inc/Dec opcode (NOT `Add`/`Sub` with a
    // numeric literal 1): §13.4.3/§13.4.4 add/subtract 1n for a BigInt operand,
    // so the runtime picks the unit by type (a plain `+ 1` would throw on a
    // BigInt like `for (let i = 10n; …; i++)`).
    let arith = match op {
        UpdateOp::Inc => Opcode::Inc,
        UpdateOp::Dec => Opcode::Dec,
    };
    let emit_delta = |func: &mut BytecodeFunction| {
        func.emit_bare(arith);
    };
    // Annex B web-compat (`f()++` / `++f()`): evaluate the call, then throw
    // ReferenceError (the ToNumeric/store never happens).
    if expr_is_call_target(arg) {
        compile_expr(arg, func, ctx);
        func.emit_bare(Opcode::Pop);
        func.emit_bare(Opcode::ThrowCallTarget);
        return;
    }
    match arg {
        Expr::Paren { expr, .. } => compile_update(op, prefix, expr, func, ctx, span),
        Expr::Ident { name, .. } => {
            let target = prepare_identifier_target(name, func, ctx);
            load_prepared_assignment(&target, func, ctx);
            // §13.4.1.3 step 5 / §13.4.2.4 step 5: ToNumeric the operand ONCE
            // here, before the postfix `Dup`, so the postfix "old value" is the
            // converted primitive (1n), not the raw object. `Inc`/`Dec` then
            // delta it without re-converting — valueOf runs exactly once, here.
            func.emit_bare(Opcode::ToNumeric);
            if prefix {
                emit_delta(func);
                func.emit_bare(Opcode::Dup);
                put_prepared_assignment(target, func, ctx);
            } else {
                func.emit_bare(Opcode::Dup);
                emit_delta(func);
                put_prepared_assignment(target, func, ctx);
            }
        }
        Expr::Member(m) => {
            let target = prepare_assignment_target(&Pat::Member(m.clone()), func, ctx)
                .expect("member update target must prepare");
            load_prepared_assignment(&target, func, ctx);
            // Same as the identifier case: ToNumeric once, before the Dup, so
            // `o.p++` yields the converted primitive and calls the getter's
            // valueOf exactly once.
            func.emit_bare(Opcode::ToNumeric);
            if prefix {
                emit_delta(func);
                func.emit_bare(Opcode::Dup);
                put_prepared_assignment(target, func, ctx);
            } else {
                func.emit_bare(Opcode::Dup);
                emit_delta(func);
                put_prepared_assignment(target, func, ctx);
            }
        }
        _ => {
            ctx.errors
                .push(Diagnostic::error(span, "invalid update target"));
            func.emit_bare(Opcode::LdaUndefined);
        }
    }
}

/// Bind (or look up) a local slot for a binding pattern. Only simple identifier
/// patterns are supported for the milestone.
fn emit_placeholder(func: &mut BytecodeFunction, op: Opcode) -> u16 {
    let idx = func.here();
    func.emit(Instruction::new(op, 0));
    idx
}

fn emit_jump(func: &mut BytecodeFunction, op: Opcode, target: u16) {
    func.emit(Instruction::new(op, target));
}

fn patch(func: &mut BytecodeFunction, at: u16, target: u16) {
    func.code[at as usize].operand = target;
}

fn patch_control_jump(func: &mut BytecodeFunction, at: u16, target: u16) {
    let instruction = func.code[at as usize];
    if instruction.op == Opcode::AbruptJump {
        func.abrupt_jumps[instruction.operand as usize].target_pc = target;
    } else {
        debug_assert_eq!(instruction.op, Opcode::Jump);
        func.code[at as usize].operand = target;
    }
}

/// Map a compound-assignment operator to the binary op it applies.
fn compound_to_binop(op: AssignOp) -> BinOp {
    match op {
        AssignOp::Add => BinOp::Add,
        AssignOp::Sub => BinOp::Sub,
        AssignOp::Mul => BinOp::Mul,
        AssignOp::Div => BinOp::Div,
        AssignOp::Mod => BinOp::Mod,
        AssignOp::Exp => BinOp::Exp,
        AssignOp::BitAnd => BinOp::BitAnd,
        AssignOp::BitOr => BinOp::BitOr,
        AssignOp::BitXor => BinOp::BitXor,
        AssignOp::Shl => BinOp::Shl,
        AssignOp::Shr => BinOp::Shr,
        AssignOp::Ushr => BinOp::Ushr,
        AssignOp::And => BinOp::And,
        AssignOp::Or => BinOp::Or,
        AssignOp::Nullish => BinOp::NullishCoal,
        AssignOp::Assign => BinOp::Add, // unused
    }
}

struct CompilerCtx {
    constants: ConstantPool,
    functions: Vec<BytecodeFunction>,
    is_module: bool,
    /// True while compiling the `<main>` of a classic Script whose top-level
    /// declarations belong to the realm's GlobalEnvironmentRecord rather than
    /// `<main>` slots. Set for a fresh `Engine::run` Script and for an indirect
    /// eval (both execute in the global scope); false for module bodies and
    /// direct-eval bodies (whose declarations stay local/module-scoped).
    is_global_body: bool,
    /// Lexical declarations target `global_lexical` ONLY for a classic Script
    /// body. Both direct and indirect eval get their own declarative env for
    /// lexicals, so an eval's `let`/`const`/`class` never lands in
    /// `global_lexical`. var/function still use `is_global_body` (Script +
    /// indirect eval). Module/func bodies are unaffected (false).
    lexical_target_is_global: bool,
    /// Top-level var/function/let/const/class names of a global-body Script,
    /// handed to the BytecodeModule for GlobalDeclarationInstantiation. Empty
    /// for non-global bodies.
    global_declarations: crate::module::GlobalDeclarations,
    module_function_initializers: Vec<(u16, u32)>,
    eval_function_initializers: Vec<(String, u32)>,
    dynamic_import_requests: Vec<crate::module::DynamicModuleRequest>,
    errors: Vec<Diagnostic>,
    /// Strict-mode state per enclosing function (one entry per active scope,
    /// pushed in [`compile_function_value`] and the `<main>` prologue). A
    /// nested function is strict when its own body has a `"use strict"`
    /// directive *or* it is lexically nested in an already-strict function.
    /// Module code is always strict. Read via [`current_strict`](Self::current_strict).
    strict_stack: Vec<bool>,
    /// Stack of enclosing loops/switches for `break`/`continue`. Each frame
    /// records forward-jump placeholders to patch at loop exit: `breaks` → after
    /// the loop, `continues` → the update/test section. Switches use `breaks`
    /// only (`continues` stays empty and a `continue` inside a bare switch is
    /// rejected by the caller).
    loops: Vec<LoopFrame>,
    /// Non-iteration labelled statements. Their only runtime control target is
    /// `break label`; iteration labels live directly on `LoopFrame` so both
    /// labelled break and labelled continue resolve to the same statement.
    labels: Vec<LabelFrame>,
    /// Number of syntactically enclosing `with` statements and the depth at
    /// which each compiled function began. Together these distinguish a
    /// function's own locals from outer names resolved through captured object
    /// Environment Records.
    with_depth: usize,
    function_with_bases: Vec<usize>,
    /// Lexical scope stack, one entry per *function* being compiled (scopes[0]
    /// is `<main>`). Drives closure upvalue resolution.
    scopes: Vec<Scope>,
    /// Lexically nested class private environments. Values identify the class
    /// definition whose brand owns a private spelling.
    private_scopes: Vec<std::collections::HashMap<String, u32>>,
    /// Number of `using`/`await using` disposable scopes currently enclosing
    /// the compile point, each paired with a `TryBegin` finally-protected
    /// region. Incremented by the `compile_block` disposable wrapper and by the
    /// per-iteration `for...of`/`for...in` disposable scope; decremented at
    /// scope exit. A `break`/`continue` (or labelled break/continue) whose
    /// target lies OUTSIDE `dispose_depth` scopes must unwind each one with an
    /// explicit `TryEnd` + `DisposeResources` pair (innermost first) before the
    /// final jump, so the resources are released exactly once on every exit.
    dispose_depth: usize,
    /// Per-function baseline of `dispose_depth` so a nested function's
    /// `emit_break`/`emit_continue` never unwinds scopes owned by an enclosing
    /// function (those scopes are not live on the nested frame).
    function_dispose_bases: Vec<usize>,
    /// Whether expressions currently compile inside a non-arrow parameter
    /// initializer. Direct-eval sites snapshot this state.
    in_parameter_initializer: bool,
    /// Whether expressions currently compile inside any formal parameter
    /// initializer. Unlike `in_parameter_initializer`, this also covers arrow
    /// functions and exists to snapshot parameter-name conflicts for
    /// EvalDeclarationInstantiation.
    in_formal_parameter_initializer: bool,
    /// Hoisted `var`/function names whose binding cells were instantiated in
    /// the caller's VariableEnvironment before compiling sloppy direct eval.
    eval_outer_var_names: std::collections::HashSet<String>,
    /// Source spans of block-level function declarations already instantiated
    /// at block entry. Their later statement position emits no second closure.
    preinitialized_block_functions: std::collections::HashSet<js_syntax::Span>,
    /// Number of runtime exception handlers active at this compile point.
    /// Loop/label boundaries snapshot it so an abrupt jump can unwind exactly
    /// the handlers it exits, running finally blocks but discarding catch-only
    /// records.
    handler_depth: usize,
}

/// One compile-time lexical scope frame on the unified chain of function and
/// block scopes (`CompilerCtx::scopes`). A function-entry frame (`is_function`
/// == true) holds `var`/parameter/hoisted-function bindings plus the function's
/// own top-level lexical bindings and is the boundary across which upvalues are
/// resolved. A block/loop/for-head/catch frame (`is_function` == false) holds
/// the block's directly-declared `let`/`const`/`using`/`await using`/`class`
/// bindings, which shadow same-name bindings in enclosing frames for the
/// block's lifetime. Every frame also records the upvalues its function has
/// captured (only read for function frames).
#[derive(Default)]
struct Scope {
    /// True for function-entry frames (function body, `<main>`, module top,
    /// class method/ctor/static-initializer bodies). False for block/loop/
    /// for-head/catch/`with`-marker frames.
    is_function: bool,
    /// True for the program's `<main>` frame — the top-level function scope of
    /// a Script or eval body (the one `compile_program_inner` pushes at 176),
    /// NOT a nested function scope and NOT the direct-eval synthetic outer
    /// scope (the caller's locals, pushed beneath `<main>` at 169). `var`/
    /// function declarations are function-scoped: they target the nearest
    /// enclosing FUNCTION scope, and that scope is the realm's
    /// GlobalEnvironmentRecord iff it is `<main>` of a global-body program. A
    /// global-body eval's `<main>` sits at scope index 1 (the synthetic outer
    /// occupies 0), so the `== 0` test that `var_target_is_script_global`
    /// previously used mis-routed its top-level `function` declarations into
    /// `<main>` slots — bypassing `CanDeclareGlobalFunction` (so
    /// `eval("function NaN(){}")` stopped throwing) and dropping the
    /// `CreateGlobalFunctionBinding` path entirely. `is_main` restores the
    /// correct "is this the program top level?" test regardless of scope index.
    is_main: bool,
    /// True for a `with` scope-chain marker frame. A `with (obj)` pushes a
    /// marker so `uses_dynamic_name` can detect that a `with` object
    /// environment sits strictly between the current scope and a binding's
    /// scope — the binding is then resolved through the object env (the
    /// `with` shadows it). The marker holds no bindings; it only records the
    /// `with`'s position on the chain. ECMA-262: the `with` object env record
    /// is on the scope chain at the `with`'s position; a name is resolved
    /// through it when the `with` is between the reference and the nearest
    /// enclosing binding.
    is_with: bool,
    /// Whether this function contains a syntactic direct-eval call. Its
    /// VariableEnvironment can gain bindings at runtime, so unresolved and
    /// upvalue names must consult that record before the outer environment.
    has_direct_eval: bool,
    locals: std::collections::HashMap<String, u16>,
    lexical_names: std::collections::HashSet<String>,
    parameter_names: std::collections::HashSet<String>,
    /// Named function expressions have an immutable name Environment Record
    /// outside their parameter/body environments. The slot remains allocated
    /// when a parameter or body declaration shadows the source name.
    function_name_binding: Option<(String, u16)>,
    /// Previous `LocalTable::by_name` entries displaced by this block's fresh
    /// lexical slots. Runtime slot indices remain allocated after block exit,
    /// but external name-to-slot consumers (notably module linking) must see
    /// the enclosing binding again.
    prior_local_mappings: Vec<(String, Option<u16>)>,
    upvalues: Vec<UpvalueBinding>,
}

impl Scope {
    /// A function-entry scope frame.
    fn function() -> Scope {
        Scope {
            is_function: true,
            ..Default::default()
        }
    }

    /// A `with` scope-chain marker frame: holds no bindings, only records the
    /// `with`'s position on the chain so `uses_dynamic_name` can detect an
    /// intervening object environment.
    fn with_marker() -> Scope {
        Scope {
            is_with: true,
            ..Default::default()
        }
    }
}

struct UpvalueBinding {
    name: String,
    spec: crate::module::UpvalueSpec,
}

#[derive(Default)]
struct LoopFrame {
    breaks: Vec<u16>,
    continues: Vec<u16>,
    labels: Vec<String>,
    is_iteration: bool,
    /// `CompilerCtx::dispose_depth` when this loop was pushed (the depth of
    /// disposable scopes that enclose the whole loop, i.e. its own iteration
    /// scope for `for...of`/`for...in` or the whole-loop `using` scope for a
    /// C-style `for (using x = ...)`). A `break`/`continue` targeting this loop
    /// must inline-unwind `dispose_depth_at_site - dispose_boundary` disposable
    /// scopes (those opened inside the loop body) before jumping; the loop's own
    /// landing sequences dispose the boundary-level scope.
    dispose_boundary: usize,
    handler_boundary: usize,
}

struct LabelFrame {
    labels: Vec<String>,
    breaks: Vec<u16>,
    /// Same semantics as [`LoopFrame::dispose_boundary`]: the disposable-scope
    /// depth at which this labelled statement's scope begins. A `break label`
    /// inline-unwinds the disposable scopes opened inside before jumping out.
    dispose_boundary: usize,
    handler_boundary: usize,
}

/// Retain the complete visible lexical chain on function closures. Direct eval
/// can reference bindings that do not occur syntactically in the containing
/// function, so capture-only-when-mentioned is insufficient for ECMAScript.
fn capture_visible_environment(ctx: &mut CompilerCtx) {
    if ctx.scopes.len() < 2 {
        return;
    }
    let current = ctx.scopes.len() - 1;
    let mut names = Vec::new();
    for scope in &ctx.scopes[..current] {
        names.extend(scope.locals.keys().cloned());
        names.extend(scope.upvalues.iter().map(|binding| binding.name.clone()));
    }
    names.sort();
    names.dedup();
    for name in names {
        if !ctx.scopes[current].locals.contains_key(&name) {
            let _ = ctx.resolve_var(&name);
        }
    }
}

/// Record the lexical bindings visible at the next direct-eval instruction.
/// This is source-position-sensitive: a function-wide final name table cannot
/// distinguish an inner block's `x` from the enclosing `x` after that block.
fn record_direct_eval_environment(func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    let mut names = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for scope in ctx.scopes.iter().rev() {
        for name in scope.locals.keys() {
            if seen.insert(name.clone()) {
                names.push(name.clone());
            }
        }
    }
    names.sort();

    let current_function = ctx.current_function_scope_idx();
    let mut var_conflicts = std::collections::HashSet::new();
    for scope in ctx.scopes.iter().skip(current_function) {
        if scope.is_function {
            var_conflicts.extend(
                scope
                    .lexical_names
                    .difference(&scope.parameter_names)
                    .cloned(),
            );
        } else {
            var_conflicts.extend(scope.locals.keys().cloned());
        }
    }
    if ctx.in_formal_parameter_initializer {
        var_conflicts.extend(ctx.scopes[current_function].parameter_names.iter().cloned());
    }
    let mut var_conflicts: Vec<_> = var_conflicts.into_iter().collect();
    var_conflicts.sort();

    let bindings = names
        .into_iter()
        .filter_map(|name| {
            let source = match ctx.resolve_var(&name) {
                VarRef::Local { slot, .. } => EvalBindingSource::Local(slot),
                VarRef::Upvalue(slot) => EvalBindingSource::Upvalue(slot),
                VarRef::GlobalLexical | VarRef::Global => return None,
            };
            Some(EvalBinding { name, source })
        })
        .collect();
    func.eval_environments.push(EvalEnvironmentSite {
        pc: func.code.len() as u32,
        bindings,
        reject_var_arguments: ctx.in_parameter_initializer,
        var_conflicts,
    });
}

impl CompilerCtx {
    // ---- scope / upvalue resolution -------------------------------------

    /// Intern a dynamic-import `ModuleRequest` (specifier + phase + attributes),
    /// returning its index in `dynamic_import_requests`. The `DynamicImport`
    /// opcode carries this index (not the specifier) so two imports of the same
    /// specifier with different attributes resolve to distinct Module Records —
    /// the request's full identity (per TC39 Module Requests) is the key. A
    /// request that already exists (same specifier/phase/attributes) reuses its
    /// index.
    fn intern_dynamic_import_request(
        &mut self,
        request: crate::module::DynamicModuleRequest,
    ) -> u16 {
        if let Some(index) = self
            .dynamic_import_requests
            .iter()
            .position(|existing| existing == &request)
        {
            return index as u16;
        }
        let index = self.dynamic_import_requests.len() as u16;
        self.dynamic_import_requests.push(request);
        index
    }

    /// Index of the nearest enclosing FUNCTION scope frame in `self.scopes`.
    /// `var`, hoisted functions, and parameters bind into this frame (they hoist
    /// past intervening block frames). Always finds one: `<main>` and every
    /// nested-function body push a function frame, so there is always at least
    /// one in the chain.
    fn current_function_scope_idx(&self) -> usize {
        self.scopes.iter().rposition(|s| s.is_function).unwrap_or(0)
    }

    /// Whether a `var`/function declaration at the current position targets the
    /// realm's GlobalEnvironmentRecord (Object sub-record) rather than a
    /// function/module/eval slot. `var` is **function-scoped** — it ignores
    /// block/loop/switch/try boundaries — so a top-level `var` declared inside
    /// a block (`if (x) { var y }`) is still a global property, exactly like one
    /// declared at the very top. This holds iff the nearest enclosing FUNCTION
    /// scope on the chain is `<main>` of a global-body Script (no nested
    /// function, no eval/module body). The previous `scopes.len() == 1` test
    /// wrongly sent such block-level vars/functions into a `<main>` slot, so
    /// `globalThis.y` stayed undefined while reads/writes hit the slot.
    fn var_target_is_script_global(&self) -> bool {
        // `var`/function are function-scoped: they target the nearest enclosing
        // FUNCTION scope. That scope is the realm's GlobalEnvironmentRecord
        // (Object sub-record) iff it is `<main>` of a global-body program —
        // INCLUDING a global-body eval, whose `<main>` sits at a NON-zero scope
        // index because a synthetic outer scope (the caller's locals) sits
        // beneath it. A nested function declared inside `<main>` has its own
        // non-`<main>` function scope, so its var/function stay slot-bound.
        // `is_main` marks exactly the `<main>` frame, so the test no longer
        // relies on `<main>` occupying scope index 0.
        self.is_global_body
            && self
                .scopes
                .get(self.current_function_scope_idx())
                .is_some_and(|s| s.is_main)
    }

    fn var_target_is_eval_outer(&self) -> bool {
        !self.eval_outer_var_names.is_empty()
            && self
                .scopes
                .get(self.current_function_scope_idx())
                .is_some_and(|scope| scope.is_main)
    }

    /// A name whose binding is guaranteed to be created in the global Object
    /// Record by this bytecode's GDI. This is deliberately narrower than a
    /// generic `Global` reference: intrinsics, undeclared names and cross-
    /// Script lexicals must retain full runtime environment resolution.
    fn is_declared_global_object_binding(&self, name: &str) -> bool {
        self.var_target_is_script_global()
            && (self.global_declarations.var_names.iter().any(|n| n == name)
                || self
                    .global_declarations
                    .functions
                    .iter()
                    .any(|(n, _)| n == name))
    }

    /// Register a function-scoped binding (`var`, hoisted function, parameter)
    /// in the nearest enclosing FUNCTION scope frame, allocating a slot in
    /// `func.locals` if the name is not already bound there. Returns the slot.
    ///
    /// These bindings hoist past block/loop/for-head/catch frames: declaring
    /// `var x` inside a block binds `x` at the function scope, so all references
    /// — including those in sibling blocks — share one cell.
    fn declare_local(&mut self, func: &mut BytecodeFunction, name: &str) -> u16 {
        let fn_idx = self.current_function_scope_idx();
        if let Some(&slot) = self.scopes[fn_idx].locals.get(name) {
            let is_function_name = self.scopes[fn_idx]
                .function_name_binding
                .as_ref()
                .is_some_and(|(binding_name, binding_slot)| {
                    binding_name == name && *binding_slot == slot
                });
            if !is_function_name {
                return slot;
            }
            let fresh = func.locals.alloc_fresh(name);
            func.locals.set_kind(fresh, crate::local::BindingKind::Var);
            self.scopes[fn_idx].locals.insert(name.to_string(), fresh);
            return fresh;
        }
        let slot = func.locals.intern(name);
        self.scopes[fn_idx].locals.insert(name.to_string(), slot);
        slot
    }

    /// Register a lexical (`let`/`const`/`using`/`class`) binding into the
    /// CURRENT scope frame (the innermost block frame inside a block/loop, or
    /// the function frame at function/module top level). A fresh slot is
    /// minted (`alloc_fresh`) unless the scope's pre-pass already pre-allocated
    /// one for this name — in which case it is REUSED, so the declarator and
    /// any forward-capturing closure (textually earlier in the same scope)
    /// share one cell. Block frames live on the unified `scopes` chain and are
    /// popped by [`leave_block`](Self::leave_block), at which point an outer
    /// same-name binding in an earlier frame automatically becomes visible
    /// again (its slot was never overwritten).
    fn declare_lexical_with_kind(
        &mut self,
        func: &mut BytecodeFunction,
        name: &str,
        kind: crate::local::BindingKind,
    ) -> u16 {
        // Bind into the CURRENT frame (function frame at top level, block frame
        // inside a block). If the name was pre-allocated into this frame by the
        // scope's pre-pass (function-top-level lexical pre-pass or block
        // pre-allocation), REUSE that slot so the declarator and any
        // forward-capturing closure share one cell. Otherwise mint a FRESH slot
        // (`alloc_fresh`) — for a block frame this shadows an outer same-name
        // binding (the outer one keeps its own slot in its own frame and becomes
        // visible again when the block exits).
        let top = self.scopes.len() - 1;
        let slot = match self.scopes[top].locals.get(name).copied() {
            Some(slot)
                if !self.scopes[top].function_name_binding.as_ref().is_some_and(
                    |(binding_name, binding_slot)| binding_name == name && *binding_slot == slot,
                ) =>
            {
                slot
            }
            None => {
                let slot = func.locals.alloc_fresh(name);
                self.scopes[top].locals.insert(name.to_string(), slot);
                slot
            }
            Some(_) => {
                let slot = func.locals.alloc_fresh(name);
                self.scopes[top].locals.insert(name.to_string(), slot);
                slot
            }
        };
        func.locals.set_kind(slot, kind);
        self.scopes[top].lexical_names.insert(name.to_string());
        slot
    }

    /// Mint a lexical cell even when the current scope map already contains a
    /// same-named binding. Used when a non-simple parameter list causes
    /// FunctionDeclarationInstantiation to create a distinct body lexical
    /// environment nested inside the ParameterEnvironment.
    fn declare_fresh_lexical_with_kind(
        &mut self,
        func: &mut BytecodeFunction,
        name: &str,
        kind: crate::local::BindingKind,
    ) -> u16 {
        let top = self.scopes.len() - 1;
        let slot = func.locals.alloc_fresh(name);
        func.locals.set_kind(slot, kind);
        self.scopes[top].locals.insert(name.to_string(), slot);
        self.scopes[top].lexical_names.insert(name.to_string());
        slot
    }

    /// Register a lexical (`let`-like) binding: same as [`declare_local`] but
    /// marks the slot `Let`, so `build_locals` leaves it TDZ-uninitialized for
    /// a one-shot `InitializeBinding` (`InitLocal`). Used by class declarations
    /// and the module `*default*` export binding, which are lexical despite
    /// `declare_local`'s `Var` default.
    fn declare_lexical(&mut self, func: &mut BytecodeFunction, name: &str) -> u16 {
        self.declare_lexical_with_kind(func, name, crate::local::BindingKind::Let)
    }

    /// Enter a lexical block scope (`Stmt::Block`, loop body, `for`/`for-of`/
    /// `for-in` head, `try`/`catch`/`finally` body, `switch` CaseBlock) WITH the
    /// function being compiled and the block's DIRECT lexical `(name, kind)`
    /// pairs. The block frame is pushed and each name is PRE-ALLOCATED into it
    /// (and into `func.locals`) BEFORE the body compiles, so a forward-capturing
    /// closure (textually before the declarator) and the declarator itself
    /// resolve to the SAME slot.
    ///
    /// **Entry-renew model (P0-1 fix):** immediately after pre-allocating the
    /// slots, ONE `RenewLocal` is emitted for EVERY lexical slot of this scope.
    /// This mints fresh TDZ cells up front — at scope ENTRY — so a closure
    /// created BEFORE the declarator and the declarator itself share the SAME
    /// cell. The declarator later writes through that cell with a one-shot
    /// `InitLocal` (no declaration-time `RenewLocal`). Without this entry-renew,
    /// the declaration's renew would swap in a fresh cell AFTER the closure had
    /// already captured the slot's stale (TDZ) cell, breaking the forward-closure
    /// invariant. The slot INDEX may be reused across sibling blocks; the
    /// entry-renew guarantees a fresh CELL per scope entry. The lexical pairs are
    /// gathered one level deep — do NOT recurse into nested blocks or nested
    /// functions (those own their own scopes).
    fn enter_block_in_func(
        &mut self,
        func: &mut BytecodeFunction,
        lexical: &[(String, crate::local::BindingKind)],
    ) {
        self.scopes.push(Scope::default());
        let top = self.scopes.len() - 1;
        let mut renewed: Vec<(u16, crate::local::BindingKind)> = Vec::new();
        for (name, kind) in lexical {
            if !self.scopes[top].locals.contains_key(name) {
                let prior = func.locals.get(name);
                let slot = func.locals.alloc_fresh(name);
                self.scopes[top].locals.insert(name.clone(), slot);
                self.scopes[top]
                    .prior_local_mappings
                    .push((name.clone(), prior));
                func.locals.set_kind(slot, *kind);
                renewed.push((slot, *kind));
            }
        }
        // Entry-renew: mint fresh TDZ cells for this scope's lexical slots NOW,
        // so a forward-capturing closure (textually before the declarator) and
        // the declarator share one cell. Emitting in source order is fine — the
        // cells are independent.
        for (slot, kind) in renewed {
            func.emit(Instruction::new(
                Opcode::RenewLocal,
                crate::pack_renew_local(slot, kind),
            ));
        }
    }

    /// Exit a lexical block scope: pop the block frame (if one is on top).
    /// Block frames' shadowing bindings drop off the chain; outer same-name
    /// bindings in earlier frames become visible again automatically (they were
    /// never overwritten in their own frames). `func.locals` is NOT shrunk —
    /// shadow slots' cells are abandoned (a block exit means no live name
    /// reference remains; any closure captured inside the block keeps its cell
    /// via the upvalue it registered). Guarded so a stray `leave_block` at
    /// function exit (where a function frame is on top) does not corrupt the
    /// chain.
    fn leave_block(&mut self, func: &mut BytecodeFunction) {
        if self.scopes.last().is_some_and(|top| !top.is_function) {
            let scope = self.scopes.pop().unwrap();
            for (name, prior) in scope.prior_local_mappings.into_iter().rev() {
                func.locals.restore_prior(&name, prior);
            }
        }
    }

    fn private_name_constant(&mut self, name: &str, span: js_syntax::Span) -> u16 {
        let class_id = self
            .private_scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied());
        match class_id {
            Some(class_id) => self.constants.intern_str(format!("{class_id}\0{name}")),
            None => {
                self.errors.push(Diagnostic::error(
                    span,
                    format!("private name `#{name}` has no enclosing class brand"),
                ));
                self.constants.intern_str(format!("invalid\0{name}"))
            }
        }
    }

    /// Resolve `name` to a variable reference for the *current* function.
    /// Searches the unified scope chain (block frames and function frames)
    /// innermost-first: a binding in the current function or any of its
    /// enclosing block frames (`idx >= current_function_scope_idx`) is a direct
    /// `Local(slot)`; a binding further out is captured as an upvalue; nothing
    /// found resolves to `Global`. The chain now includes block frames, so a
    /// reference inside a nested function can resolve to an outer block's
    /// `let`/`const`/`using` binding.
    fn resolve_var(&mut self, name: &str) -> VarRef {
        let cur = self.current_function_scope_idx();
        for idx in (0..self.scopes.len()).rev() {
            if let Some(&slot) = self.scopes[idx].locals.get(name) {
                return if idx >= cur {
                    VarRef::Local {
                        slot,
                        scope_idx: idx,
                    }
                } else {
                    self.resolve_upvalue(name)
                        .map_or_else(|| self.global_fallback(name), VarRef::Upvalue)
                };
            }
        }
        self.global_fallback(name)
    }

    /// Pick the global-flavored reference for a name that escapes every local
    /// scope: a top-level `let`/`const`/`class` declared in THIS Script binds
    /// in `global_lexical` (`GlobalLexical`); everything else (a `var`/function
    /// name, an intrinsic, a cross-Script lexical, an undeclared global) is
    /// `Global`, resolved through the global object or the intrinsics cache.
    /// `GetGlobal` also consults `global_lexical`, so cross-Script lexicals
    /// resolve at runtime even though they are `Global` at compile time.
    fn global_fallback(&self, name: &str) -> VarRef {
        if self.lexical_target_is_global
            && self
                .global_declarations
                .lexical
                .iter()
                .any(|(n, _)| n == name)
        {
            VarRef::GlobalLexical
        } else {
            VarRef::Global
        }
    }

    fn uses_dynamic_name(&self, reference: &VarRef) -> bool {
        let current_has_direct_eval = self
            .scopes
            .get(self.current_function_scope_idx())
            .is_some_and(|scope| scope.has_direct_eval);
        if self.with_depth == 0 {
            return current_has_direct_eval
                && matches!(reference, VarRef::Upvalue(_) | VarRef::Global);
        }
        self.uses_object_environment_name(reference)
    }

    /// Whether an active Object Environment Record can shadow this static
    /// reference. This is deliberately narrower than `uses_dynamic_name`,
    /// which also accounts for a function containing direct eval. Operations
    /// that specifically need `WithBaseObject()` or must retain the selected
    /// object record across RHS evaluation should use this predicate so direct
    /// eval alone does not pessimize every global access in the function.
    fn uses_object_environment_name(&self, reference: &VarRef) -> bool {
        if self.with_depth == 0 {
            return false;
        }
        // ECMA-262: a `with` object environment sits on the scope chain at the
        // `with`'s position. A reference is resolved THROUGH the object env
        // (dynamic lookup) IFF a `with` marker is STRICTLY BETWEEN the current
        // scope and the binding's scope — i.e. some `scopes[i].is_with` with
        // `binding_scope_idx < i < current_top`. This correctly shadows block-
        // frame lexical bindings too: `{ let x = 1; with ({x:2}) { x } }`
        // resolves `x` through the object (2), not the block's `let` (1).
        if let VarRef::Local { scope_idx, .. } = reference {
            let top = self.scopes.len();
            for i in (*scope_idx + 1)..top {
                if self.scopes[i].is_with {
                    return true;
                }
            }
            // No intervening `with` between the binding and the reference: a
            // local binding is never shadowed by a `with`.
            return false;
        }
        // Upvalues and globals resolve through the ENTIRE scope chain, which
        // includes every active `with` object env from the reference's position
        // outward to the global env. A nested function defined inside a `with`
        // carries that `with`'s object env on its scope chain (the function's
        // outer environment is the env active at definition time), so an
        // upvalue/global reference is shadowed whenever ANY `with` is active —
        // not just `with`s the function body itself introduces. (A `with` of an
        // ENCLOSING function is on the chain via the captured outer env; a
        // `with` of THIS function is on the chain directly.)
        true
    }

    /// Whether the function currently being compiled is strict. This is the
    /// enclosing strict state a nested function inherits before considering its
    /// own directive prologue.
    fn current_strict(&self) -> bool {
        self.strict_stack.last().copied().unwrap_or(false)
    }

    /// Whether the function `id` (1-based) captures, as a frame-local upvalue,
    /// a binding that lives in a BLOCK scope of its enclosing function — a
    /// sibling `let`/`const`/`class` declared in the same `<main>`-level block.
    ///
    /// Such a fundecl cannot be pre-instantiated by GlobalDeclarationInstantiation:
    /// GDI builds its own `locals` slice with independent `Rc` cells, so the
    /// captured block-let cell would never receive the declarator's `InitLocal`
    /// and stay TDZ forever. It must take the local-slot path so `function_value`
    /// captures the cell from the LIVE frame (the same `Rc` the entry-renew +
    /// `InitLocal` write). Called from `compile_function_decl` after the nested
    /// function has been compiled and its own scope popped, so `self.scopes` is
    /// the fundecl's enclosing chain.
    fn function_captures_block_lexical(&self, id: u32) -> bool {
        let func = match self.functions.get(id as usize - 1) {
            Some(f) => f,
            None => return false,
        };
        for spec in &func.upvalues {
            if !spec.is_local {
                continue;
            }
            let slot = spec.index;
            // The upvalue's slot belongs to some scope on the current chain.
            // If that scope is a BLOCK frame (not a function frame), the
            // captured binding is a block lexical.
            for scope in &self.scopes {
                if scope.locals.values().any(|&s| s == slot) && !scope.is_function {
                    return true;
                }
            }
        }
        false
    }

    /// Boundary-aware upvalue resolution for the current function. Walks
    /// outward from the current function's frame looking for `name` across both
    /// block and function frames; registers the capture in the current
    /// function's frame. A binding that lives in the immediate parent function's
    /// own frame set (its function frame or any of its lexical block frames) is
    /// captured as `is_local=true` (the runtime resolves it via
    /// `enclosing_frame.locals[slot]` — block slots are frame locals of the
    /// parent function). A binding further out requires the parent function to
    /// capture it first (`is_local=false`, indexing the parent's upvalue).
    fn resolve_upvalue(&mut self, name: &str) -> Option<u16> {
        let cur = self.current_function_scope_idx();
        self.resolve_upvalue_in(name, cur)
    }

    /// Recursive helper: resolve `name` for the function whose frame is at
    /// `fn_idx`, searching scopes `[0, fn_idx)`.
    fn resolve_upvalue_in(&mut self, name: &str, fn_idx: usize) -> Option<u16> {
        if fn_idx == 0 {
            return None;
        }
        // Search outward (enclosing scopes) for the name; the search crosses
        // both block and function frames — a binding in any of them is visible.
        let found = (0..fn_idx)
            .rev()
            .find(|&i| self.scopes[i].locals.contains_key(name))?;
        // The immediate parent function frame (the function that lexically
        // encloses `fn_idx`'s function). There is always at least `<main>` at
        // index 0, so this always finds one when `fn_idx >= 1`.
        let parent_fn = (0..fn_idx).rev().find(|&i| self.scopes[i].is_function)?;
        if found >= parent_fn {
            // The binding is a frame-local of the immediate parent function
            // (its own function frame or one of its lexical block frames).
            let slot = self.scopes[found].locals[name];
            Some(self.add_upvalue(
                fn_idx,
                name,
                crate::module::UpvalueSpec {
                    is_local: true,
                    index: slot,
                },
            ))
        } else {
            // Deeper: the parent function must capture it first.
            let parent_uv = self.resolve_upvalue_in(name, parent_fn)?;
            Some(self.add_upvalue(
                fn_idx,
                name,
                crate::module::UpvalueSpec {
                    is_local: false,
                    index: parent_uv,
                },
            ))
        }
    }

    /// Register an upvalue in `scopes[scope_idx]` (deduped by name); return its
    /// index. `scope_idx` is a FUNCTION frame (upvalues are owned by functions,
    /// never by block frames).
    fn add_upvalue(
        &mut self,
        scope_idx: usize,
        name: &str,
        spec: crate::module::UpvalueSpec,
    ) -> u16 {
        let scope = &mut self.scopes[scope_idx];
        for (i, b) in scope.upvalues.iter().enumerate() {
            if b.name == name {
                return i as u16;
            }
        }
        scope.upvalues.push(UpvalueBinding {
            name: name.to_string(),
            spec,
        });
        (scope.upvalues.len() - 1) as u16
    }

    fn push_loop(&mut self, labels: &[String], is_iteration: bool) {
        self.loops.push(LoopFrame {
            labels: labels.to_vec(),
            is_iteration,
            dispose_boundary: self.dispose_depth,
            handler_boundary: self.handler_depth,
            ..LoopFrame::default()
        });
    }
    /// Pop the current frame, patching `break` jumps to `break_target` and
    /// `continue` jumps to `continue_target`.
    fn pop_loop(&mut self, func: &mut BytecodeFunction, break_target: u16, continue_target: u16) {
        if let Some(frame) = self.loops.pop() {
            for at in frame.breaks {
                patch_control_jump(func, at, break_target);
            }
            for at in frame.continues {
                patch_control_jump(func, at, continue_target);
            }
        }
    }
    fn push_label(&mut self, labels: Vec<String>) {
        self.labels.push(LabelFrame {
            labels,
            breaks: Vec::new(),
            dispose_boundary: self.dispose_depth,
            handler_boundary: self.handler_depth,
        });
    }

    fn pop_label(&mut self, func: &mut BytecodeFunction, break_target: u16) {
        if let Some(frame) = self.labels.pop() {
            for at in frame.breaks {
                patch_control_jump(func, at, break_target);
            }
        }
    }

    /// Emit the inline disposal for a `break`/`continue` that leaves `count`
    /// disposable scopes opened between the target loop/label boundary and the
    /// current point. Each scope was entered with `EnterDisposableScope` behind a
    /// `TryBegin` finally-protected region; unwinding it requires an explicit
    /// `TryEnd` (pop the region's handler) followed by `DisposeResources` (release
    /// the resources) — innermost first. The loop's own boundary-level scope (if
    /// any) is NOT unwound here: the landing sequence the jump is patched to
    /// (`break_target`/`continue_target`) disposes it.
    ///
    /// This mirrors exactly what the scope's normal fall-through path would have
    /// done, so the frame's `try_stack` and `disposable_scopes` stay balanced and
    /// no handler is orphaned (which would otherwise cause an unrelated later
    /// throw to re-enter the dispose sequence on an empty scope).
    fn emit_dispose_unwind(&mut self, func: &mut BytecodeFunction, count: usize) {
        for _ in 0..count {
            func.emit_bare(Opcode::TryEnd);
            func.emit_bare(Opcode::DisposeResources);
        }
    }

    fn emit_break(&mut self, func: &mut BytecodeFunction, label: Option<&str>) -> bool {
        // `break` targets the nearest enclosing loop (or labelled statement).
        // Whether the target is a loop or a label, a `break` must inline-unwind
        // the disposable scopes opened between the target's boundary and the
        // current point; compute the count first so the mutable borrow on the
        // target frame is released before emitting the unwind.
        let (dispose_count, handler_boundary) = if let Some(label) = label {
            // A labelled break may target a loop or a non-iteration labelled
            // statement.
            let loop_boundary = self
                .loops
                .iter()
                .rev()
                .find(|frame| frame.labels.iter().any(|candidate| candidate == label))
                .map(|frame| (frame.dispose_boundary, frame.handler_boundary));
            let label_boundary = self
                .labels
                .iter()
                .rev()
                .find(|frame| frame.labels.iter().any(|candidate| candidate == label))
                .map(|frame| (frame.dispose_boundary, frame.handler_boundary));
            match (loop_boundary, label_boundary) {
                (Some((dispose, handler)), _) | (_, Some((dispose, handler))) => {
                    (self.dispose_depth.saturating_sub(dispose), handler)
                }
                (None, None) => return false,
            }
        } else {
            let Some(frame) = self.loops.last() else {
                return false;
            };
            (
                self.dispose_depth.saturating_sub(frame.dispose_boundary),
                frame.handler_boundary,
            )
        };
        self.emit_dispose_unwind(func, dispose_count);
        let active_handlers = self.handler_depth.saturating_sub(dispose_count);
        let handler_count = active_handlers.saturating_sub(handler_boundary);
        let at = self.emit_control_jump(func, handler_count);
        if let Some(label) = label {
            if let Some(frame) = self
                .loops
                .iter_mut()
                .rev()
                .find(|frame| frame.labels.iter().any(|candidate| candidate == label))
            {
                frame.breaks.push(at);
            } else if let Some(frame) = self
                .labels
                .iter_mut()
                .rev()
                .find(|frame| frame.labels.iter().any(|candidate| candidate == label))
            {
                frame.breaks.push(at);
            } else {
                return false;
            }
        } else {
            let Some(frame) = self.loops.last_mut() else {
                return false;
            };
            frame.breaks.push(at);
        }
        true
    }
    fn emit_continue(&mut self, func: &mut BytecodeFunction, label: Option<&str>) -> bool {
        // `continue` only targets iteration statements (a labelled continue to a
        // non-iteration statement is rejected by the caller).
        let (dispose_count, handler_boundary) = {
            let frame = match label {
                Some(label) => self.loops.iter().rev().find(|frame| {
                    frame.is_iteration && frame.labels.iter().any(|candidate| candidate == label)
                }),
                None => self.loops.iter().rev().find(|frame| frame.is_iteration),
            };
            let Some(frame) = frame else {
                return false;
            };
            (
                self.dispose_depth.saturating_sub(frame.dispose_boundary),
                frame.handler_boundary,
            )
        };
        self.emit_dispose_unwind(func, dispose_count);
        let active_handlers = self.handler_depth.saturating_sub(dispose_count);
        let handler_count = active_handlers.saturating_sub(handler_boundary);
        let at = self.emit_control_jump(func, handler_count);
        let frame = match label {
            Some(label) => self.loops.iter_mut().rev().find(|frame| {
                frame.is_iteration && frame.labels.iter().any(|candidate| candidate == label)
            }),
            None => self.loops.iter_mut().rev().find(|frame| frame.is_iteration),
        };
        let Some(frame) = frame else {
            return false;
        };
        frame.continues.push(at);
        true
    }

    fn emit_control_jump(&mut self, func: &mut BytecodeFunction, handler_count: usize) -> u16 {
        if handler_count == 0 {
            emit_placeholder(func, Opcode::Jump)
        } else {
            let index = func.abrupt_jumps.len() as u16;
            func.abrupt_jumps.push(crate::module::AbruptJumpSpec {
                target_pc: 0,
                handler_count: handler_count as u16,
            });
            let at = func.here();
            func.emit(Instruction::new(Opcode::AbruptJump, index));
            at
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use js_syntax::ast::ProgramKind;
    use js_syntax::Span;

    #[test]
    fn compile_empty_module() {
        let prog = Program::new(Span::DUMMY, ProgramKind::Script, vec![]);
        let module = compile_program(&prog).expect("empty program compiles");
        assert!(module.functions.is_empty());
        assert!(!module.main.code.is_empty());
    }

    #[test]
    fn declared_script_globals_use_object_record_opcodes_only() {
        let program = js_parser::parse_script(
            "var declared = 1; declared = declared + Math.PI; missing = 2; missing;",
        )
        .expect("parse script");
        let module = compile_program(&program).expect("compile script");
        let names_for = |opcode| {
            module
                .main
                .code
                .iter()
                .filter(|instruction| instruction.op == opcode)
                .filter_map(
                    |instruction| match module.constants.get(instruction.operand).data() {
                        js_runtime::value::ValueData::String(name) => {
                            Some(name.as_str().to_string())
                        }
                        _ => None,
                    },
                )
                .collect::<Vec<_>>()
        };

        let object_loads = names_for(Opcode::GetGlobalObject);
        let object_stores = names_for(Opcode::SetGlobalObject);
        assert!(!object_loads.is_empty());
        assert!(!object_stores.is_empty());
        assert!(object_loads.iter().all(|name| name == "declared"));
        assert!(object_stores.iter().all(|name| name == "declared"));
        assert!(names_for(Opcode::GetGlobal).contains(&"Math".to_string()));
        assert!(names_for(Opcode::GetGlobal).contains(&"missing".to_string()));
    }

    #[test]
    fn nested_function_same_name_never_uses_script_object_record_fast_path() {
        let program = js_parser::parse_script(
            "var x = 'outer'; (function(_ = eval('var x = 1')) { return () => x; })();",
        )
        .expect("parse script");
        let module = compile_program(&program).expect("compile script");
        for function in &module.functions {
            for instruction in &function.code {
                if matches!(
                    instruction.op,
                    Opcode::GetGlobalObject | Opcode::SetGlobalObject
                ) {
                    let js_runtime::value::ValueData::String(name) =
                        module.constants.get(instruction.operand).data()
                    else {
                        continue;
                    };
                    assert_ne!(name.as_str(), "x");
                }
            }
        }
    }

    #[test]
    fn declared_global_update_avoids_dynamic_reference_table() {
        let program =
            js_parser::parse_script("var i = 0; i++; ++i; missing++;").expect("parse script");
        let module = compile_program(&program).expect("compile script");
        let opcodes = module
            .main
            .code
            .iter()
            .map(|instruction| instruction.op)
            .collect::<Vec<_>>();
        assert!(opcodes.contains(&Opcode::GetGlobalObject));
        assert!(opcodes.contains(&Opcode::SetGlobalObject));
        assert!(opcodes.contains(&Opcode::PrepareNameRef));
        let prepared = module
            .main
            .code
            .iter()
            .filter(|instruction| instruction.op == Opcode::PrepareNameRef)
            .count();
        assert_eq!(
            prepared, 1,
            "only the unresolved name needs a retained reference"
        );
    }
}
