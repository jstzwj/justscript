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
use crate::reg::{Instruction, Opcode};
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
mod class;
mod pattern;
pub use pattern::*;
mod expr;
pub use expr::*;
mod stmt;
pub use stmt::*;
pub use class::*;

// ---------------------------------------------------------------------------
// FuncEmitter：寄存器线性分配发射器（阶段 10）
// ---------------------------------------------------------------------------

/// 编译一个函数期间的发射状态：[`BytecodeFunction`] + Lua 式 freereg
/// 线性分配器。
///
/// **compile_expr 契约**：进入时读 `let w = f.freereg()`；表达式结果落在
/// `r_w`；返回时 `freereg == w + 1`（恰好多一个——结果值）。语句把
/// 表达式值消费/丢弃后显式 `f.free_to(base)` 复位。`Deref`/`DerefMut`
/// 透传 `BytecodeFunction`，`f.locals`/`f.here()`/`f.annotate_since` 等
/// 非发射调用零改动；`ctx.declare_local(&mut f, …)` 等纯表操作经
/// deref 强制转换继续可用。
pub(crate) struct FuncEmitter {
    func: BytecodeFunction,
    freereg: u16,
    high_water: u16,
    next_ref_id: u16,
}

impl std::ops::Deref for FuncEmitter {
    type Target = BytecodeFunction;
    fn deref(&self) -> &BytecodeFunction {
        &self.func
    }
}
impl std::ops::DerefMut for FuncEmitter {
    fn deref_mut(&mut self) -> &mut BytecodeFunction {
        &mut self.func
    }
}

impl FuncEmitter {
    pub(crate) fn new(func: BytecodeFunction) -> FuncEmitter {
        FuncEmitter { func, freereg: 0, high_water: 0, next_ref_id: 0 }
    }

    /// 当前表达式结果应落到的寄存器号（不推进 freereg）。
    pub(crate) fn freereg(&self) -> u16 {
        self.freereg
    }

    /// 显式复位 freereg（语句边界丢弃表达式值；分支汇合对齐）。
    pub(crate) fn free_to(&mut self, w: u16) {
        self.freereg = w;
    }

    /// 预留 `n` 个寄存器（调用 staging / 多值暂存），返回首寄存器号。
    pub(crate) fn reserve(&mut self, n: u16) -> u16 {
        let base = self.freereg;
        self.freereg = base + n;
        if self.freereg > self.high_water {
            self.high_water = self.freereg;
        }
        base
    }

    /// 记录一个结果寄存器已产出（freereg = r + 1；高水位追踪）。
    pub(crate) fn produced(&mut self, r: u16) {
        self.freereg = r + 1;
        if self.freereg > self.high_water {
            self.high_water = self.freereg;
        }
    }

    /// 分配一个 binding-reference id（`PrepareMemberRef`/`PrepareNameRef`
    /// 家族的函数级命名空间）。
    pub(crate) fn alloc_ref(&mut self) -> u16 {
        let id = self.next_ref_id;
        self.next_ref_id += 1;
        id
    }

    /// 编译收尾：高水位与 ref 计数收敛进字节码函数。
    pub(crate) fn finish(mut self) -> BytecodeFunction {
        if self.freereg > self.high_water {
            self.high_water = self.freereg;
        }
        self.func.register_count = self.high_water;
        self.func.ref_count = self.next_ref_id;
        self.func
    }

    // ---- 发射快捷（全部走 DUMMY span，由 annotate_since 兜底） ----
    pub(crate) fn e0(&mut self, op: Opcode) {
        self.func.emit(Instruction::new(op));
    }
    pub(crate) fn e1(&mut self, op: Opcode, a: u16) {
        self.func.emit(Instruction::a(op, a));
    }
    pub(crate) fn e2(&mut self, op: Opcode, a: u16, b: u16) {
        self.func.emit(Instruction::ab(op, a, b));
    }
    pub(crate) fn e3(&mut self, op: Opcode, a: u16, b: u16, c: u16) {
        self.func.emit(Instruction::abc(op, a, b, c));
    }
    pub(crate) fn e4(&mut self, op: Opcode, a: u16, b: u16, c: u16, d: u16) {
        self.func.emit(Instruction::abcd(op, a, b, c, d));
    }
}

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
    // Script/eval/module `<main>` bodies expose their final statement completion
    // (script result, eval return value); keep completion bookkeeping on. A
    // module body's completion is not observable, but leaving it on there is
    // harmless (top-level statements are not hot).
    main.is_script_main = true;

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

    let mut main_emitter = FuncEmitter::new(main);
    compile_block(&program.body, &mut main_emitter, &mut ctx, true);

    // Script/eval completion is VM control state, not an accidental operand-
    // stack residue. Empty completion maps to undefined at the host boundary.
    let w = main_emitter.freereg();
    main_emitter.emit_at(Instruction::a(Opcode::LoadCompletionValue, w), program.span);
    main_emitter.produced(w);
    main_emitter.emit_at(Instruction::a(Opcode::Return, w), program.span);
    let mut main = main_emitter.finish();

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

    let mut nested = FuncEmitter::new(nested);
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
            let w = nested.freereg();
            nested.e1(Opcode::LdaUndefined, w);
            nested.produced(w);
            nested.e1(Opcode::Return, w);
        }
        FunctionBody::Expr(e) => {
            compile_expr(e, &mut nested, ctx);
            let w = nested.freereg() - 1;
            nested.e1(Opcode::Return, w);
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

    // 阶段 3b：整个函数（含嵌套函数体、参数初始化器、direct eval 位
    // 点）编译完毕且从未观察到 `arguments` 引用 → 撤销 exotic 对象的
    // 构造标记（slot 保留，恒 undefined 且无人读）。
    if !ctx
        .scopes
        .last()
        .is_some_and(|scope| scope.arguments_observed)
    {
        nested.arguments_object_slot = None;
    }
    ctx.scopes.pop();
    ctx.strict_stack.pop();
    ctx.function_with_bases.pop();
    ctx.function_dispose_bases.pop();
    ctx.functions[id as usize - 1] = nested.finish();
    id
}

fn compile_direct_function_initializers(
    body: &[Stmt],
    function: &mut FuncEmitter,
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
        let w = function.freereg();
        function.e2(Opcode::LdaFunction, w, id as u16);
        function.produced(w);
        function.e2(Opcode::StaLocal, slot, w);
        function.free_to(w);
    }
}

/// 标记一次对 `arguments` 的可观察引用：向外找第一个声明了该 binding
/// 的函数帧（箭头帧与被参数名遮蔽的非箭头帧没有它，继续向外 —— 这正
/// 是词法解析的落点链）。块帧跳过（块级 `let arguments` 遮蔽时本标记
/// 只是保守多构造一个对象，方向安全）。
fn note_arguments_observation(ctx: &mut CompilerCtx) {
    for scope in ctx.scopes.iter_mut().rev() {
        if scope.is_function && scope.locals.contains_key("arguments") {
            scope.arguments_observed = true;
            return;
        }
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
    function: &mut FuncEmitter,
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
                let w = function.freereg();
                function.e2(Opcode::LdaLocal, w, parameter_slot);
                function.produced(w);
                function.e2(Opcode::StaLocal, body_slot, w);
                function.free_to(w);
            }
        } else {
            // `var arguments` 的声明名按 spec ContainsArguments 计入
            //（BoundName 也是引用）—— hoist intern 与隐式 binding 同
            // slot，必须保留 exotic 对象构造。
            if name == "arguments" {
                note_arguments_observation(ctx);
            }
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
    function: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    for (scratch, pattern) in parameters {
        let w = function.freereg();
        if let Pat::Rest { arg, .. } = pattern {
            function.e2(Opcode::LdaRestArgs, w, *scratch);
            function.produced(w);
            lower_pattern(arg, PatternMode::InitializeBinding, function, ctx);
        } else {
            function.e2(Opcode::LdaLocal, w, *scratch);
            function.produced(w);
            lower_pattern(pattern, PatternMode::InitializeBinding, function, ctx);
        }
    }
}

/// The unified recursive pattern walker. The value to bind/assign is in
/// `r[freereg-1]` on entry; the walker consumes it（freereg -= 1）。
fn lower_pattern(pat: &Pat, mode: PatternMode, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    match pat {
        // --- leaves -------------------------------------------------------
        Pat::Ident { name, .. } => store_leaf_value(name, mode, None, func, ctx),
        Pat::Member(_) => {
            // PutValue path: evaluate the Reference now（值已在自身寄存器，
            // 引用临时值用其上方区）. For binding mode this is a parser
            // error and never reached.
            // 进入时值槽快照：本 walker 的值先于 prepare 存在（for-in/for-of
            // 的循环 key、解构元素值都在低槽），prepare 钉住区会越过它向上
            // 分配——put 的 freereg-1 约定读不到。prepare 后 Mov 提升到水
            // 位顶端，put 后回退到进入值槽（"consumes it" 契约保持）。
            let value_src = func.freereg() - 1;
            let prepared = prepare_assignment_target(pat, func, ctx)
                .expect("member assignment target must prepare");
            let dst = func.freereg();
            func.e2(Opcode::Mov, dst, value_src);
            func.produced(dst);
            put_prepared_assignment(prepared, func, ctx);
            func.free_to(value_src);
        }
        // --- default / rest wrappers -------------------------------------
        Pat::Assignment { left, right, .. } => {
            // `value === undefined ? default : value`——比较结果覆写值槽。
            let w = func.freereg() - 1;
            let tmp = func.freereg();
            func.e1(Opcode::LdaUndefined, tmp);
            func.produced(tmp);
            // 比较结果落 tmp（值槽 w 保持——"非 undefined"跳过路径的原值
            // 不能被比较结果污染）。
            func.e3(Opcode::StrictEq, tmp, w, tmp);
            func.free_to(tmp);
            let keep = emit_jump_placeholder(func, Opcode::JumpIfFalse, tmp);
            // NamedEvaluation: anonymous function/class/arrow defaults take the
            // inferred binding name from the outer pattern, not the literal.
            // 默认表达式结果覆写 r_w（"是 undefined"的比较值已消费）。
            func.free_to(w);
            if let Some(inferred) = pattern_leaf_name(left) {
                compile_named_evaluation(right, &inferred, func, ctx);
            } else {
                compile_expr(right, func, ctx);
            }
            debug_assert_eq!(func.freereg(), w + 1);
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
    func: &mut FuncEmitter,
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
/// 阶段 10 寄存器化：`object`/`key`/`base`/`receiver` 字段从 fresh_temp 局部
/// 槽改为**钉住寄存器号**（prepare 时求值落位、跨 RHS 副作用存活）；
/// `DynamicIdent::reference` 是函数级 ref 条目 id（与寄存器/局部槽分离的
/// 计数器空间）。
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
        /// 复合赋值：load 时的 PrepareMemberRef ref 条目 id（转换后 key）。
        /// None = key 寄存器仍是 raw 值（PutValue 时刻才转换）。
        converted: Option<u16>,
    },
    /// A captured Super Reference. `receiver` is resolved before the computed
    /// key expression; `base` is snapped afterwards but before ToPropertyKey.
    /// 寄存器布局（求值序 this → key → base）：receiver@P, key@P+1, base@P+2。
    Super {
        base: u16,
        receiver: u16,
        key: u16,
    },
}

fn fresh_temp(func: &mut BytecodeFunction, purpose: &str) -> u16 {
    let next = func.locals.slot_count();
    func.locals.intern(format!("<{purpose}-{next}>"))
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

fn load_ident(name: &str, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    let w = func.freereg();
    if name == "arguments" {
        note_arguments_observation(ctx);
    }
    if name == "undefined" {
        func.e1(Opcode::LdaUndefined, w);
        func.produced(w);
        return;
    }
    let reference = ctx.resolve_var(name);
    if ctx.uses_dynamic_name(&reference) {
        let idx = ctx.constants.intern_str(name);
        func.e2(Opcode::GetName, w, idx);
        func.produced(w);
        return;
    }
    match reference {
        VarRef::Local { slot, .. } => {
            func.e2(Opcode::LdaLocal, w, slot);
            func.produced(w);
        }
        VarRef::Upvalue(idx) => {
            func.e2(Opcode::LdaUpvalue, w, idx);
            func.produced(w);
        }
        VarRef::GlobalLexical => {
            let idx = ctx.constants.intern_str(name);
            func.e2(Opcode::GetGlobalLexical, w, idx);
            func.produced(w);
        }
        VarRef::Global => {
            let idx = ctx.constants.intern_str(name);
            let opcode = if ctx.is_declared_global_object_binding(name) {
                Opcode::GetGlobalObject
            } else {
                Opcode::GetGlobal
            };
            func.e2(opcode, w, idx);
            func.produced(w);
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

// ---- capture-potential walker -------------------------------------------------
//
// A C-style `for (let i = ...; ...; ...)` renews the loop variable's binding
// cell every iteration (`LdaLocal; RenewLocal; InitLocal`) so a closure created
// in one iteration keeps ITS iteration's cell (CreatePerIterationEnvironment).
// When nothing in the whole loop subtree can create a closure — no function /
// arrow / class / method node, and no direct eval (which can fabricate closures
// from strings at runtime) — cell identity is unobservable across the
// back-edge, and the per-iteration renewal is dead weight: nothing but the
// frame itself ever holds the cell, TDZ has no exposure window (the renewed
// cell is re-initialized by the very next instruction), and GC treats slot
// cells uniformly regardless of swapping. The walkers below detect that
// condition conservatively: any closure-creation node or direct-eval call
// anywhere in the subtree keeps the renewal.

pub(crate) fn stmt_may_capture(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Block { body, .. } => body.iter().any(stmt_may_capture),
        Stmt::Expr { expr, .. } | Stmt::Throw { arg: expr, .. } => expr_may_capture(expr),
        Stmt::Decl(decl) => decl_may_capture(decl),
        Stmt::If {
            test, cons, alt, ..
        } => {
            expr_may_capture(test)
                || stmt_may_capture(cons)
                || alt.as_deref().is_some_and(stmt_may_capture)
        }
        Stmt::Switch { disc, cases, .. } => {
            expr_may_capture(disc)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_may_capture)
                        || case.body.iter().any(stmt_may_capture)
                })
        }
        Stmt::Return { arg, .. } => arg.as_deref().is_some_and(expr_may_capture),
        Stmt::Try {
            block,
            handler,
            finalizer,
            ..
        } => {
            block.body.iter().any(stmt_may_capture)
                || handler.as_ref().is_some_and(|handler| {
                    handler
                        .param
                        .as_ref()
                        .is_some_and(pattern_may_capture)
                        || handler.body.iter().any(stmt_may_capture)
                })
                || finalizer
                    .as_ref()
                    .is_some_and(|body| body.iter().any(stmt_may_capture))
        }
        Stmt::While { test, body, .. } | Stmt::DoWhile { test, body, .. } => {
            expr_may_capture(test) || stmt_may_capture(body)
        }
        Stmt::For {
            init,
            test,
            update,
            body,
            ..
        } => {
            init.as_ref().is_some_and(|init| match init {
                ForInit::Var(decl) => decl_may_capture(decl),
                ForInit::Expr(expr) => expr_may_capture(expr),
            }) || test.as_deref().is_some_and(expr_may_capture)
                || update.as_deref().is_some_and(expr_may_capture)
                || stmt_may_capture(body)
        }
        Stmt::ForIn {
            left, right, body, ..
        }
        | Stmt::ForOf {
            left, right, body, ..
        } => {
            let left_may = match left {
                ForTarget::Var(decl) => decl_may_capture(decl),
                ForTarget::Pat(pattern) => pattern_may_capture(pattern),
                ForTarget::Call(expr) => expr_may_capture(expr),
            };
            left_may || expr_may_capture(right) || stmt_may_capture(body)
        }
        Stmt::Labeled { body, .. } => stmt_may_capture(body),
        Stmt::With { obj, body, .. } => expr_may_capture(obj) || stmt_may_capture(body),
        Stmt::Empty(_) | Stmt::Debugger(_) | Stmt::Break { .. } | Stmt::Continue { .. } => false,
    }
}

pub(crate) fn decl_may_capture(decl: &Decl) -> bool {
    match decl {
        Decl::Var { declarations, .. } => declarations.iter().any(|declaration| {
            pattern_may_capture(&declaration.name)
                || declaration
                    .init
                    .as_ref()
                    .is_some_and(expr_may_capture)
        }),
        // The declaration itself IS a closure-creation point.
        Decl::Function(_) | Decl::Class(_) => true,
        Decl::Import { .. } => false,
        Decl::Export { spec, .. } => match spec {
            ExportSpec::Default(expr) => expr_may_capture(expr),
            ExportSpec::DefaultDecl(decl) | ExportSpec::Decl(decl) => decl_may_capture(decl),
            ExportSpec::Named { .. } | ExportSpec::All { .. } | ExportSpec::ReExport { .. } => false,
        },
    }
}

fn prop_key_may_capture(key: &js_syntax::ast::pat::PropKey) -> bool {
    matches!(key, js_syntax::ast::pat::PropKey::Computed(expr) if expr_may_capture(expr))
}

fn pattern_may_capture(pattern: &Pat) -> bool {
    match pattern {
        Pat::Ident { .. } => false,
        Pat::Array { elements, .. } => elements.iter().flatten().any(|element| match element {
            js_syntax::ast::pat::ArrayPatElement::Pat(pattern) => pattern_may_capture(pattern),
            js_syntax::ast::pat::ArrayPatElement::Hole(_) => false,
        }),
        Pat::Object { properties, .. } => properties.iter().any(|property| match property {
            js_syntax::ast::pat::ObjectPatProp::KeyValue { key, value, .. } => {
                prop_key_may_capture(key) || pattern_may_capture(value)
            }
            js_syntax::ast::pat::ObjectPatProp::Rest { arg, .. } => pattern_may_capture(arg),
        }),
        Pat::Rest { arg, .. } => pattern_may_capture(arg),
        Pat::Assignment { left, right, .. } => pattern_may_capture(left) || expr_may_capture(right),
        Pat::Member(member) => member_may_capture(member),
    }
}

fn member_may_capture(member: &MemberExpr) -> bool {
    expr_may_capture(&member.object)
        || matches!(&member.property, MemberProp::Computed(expr) if expr_may_capture(expr))
}

fn assign_target_may_capture(target: &AssignTarget) -> bool {
    match target {
        AssignTarget::Ident { .. } => false,
        AssignTarget::Member(member) => member_may_capture(member),
        AssignTarget::Pat(pattern) => pattern_may_capture(pattern),
        AssignTarget::Call(expr) => expr_may_capture(expr),
    }
}

pub(crate) fn expr_may_capture(expr: &Expr) -> bool {
    match expr {
        // Closure-creation points.
        Expr::Function(_) | Expr::Arrow(_) | Expr::Class(_) => true,
        // A direct eval can compile closures from strings that capture any
        // lexically visible binding — conservative: any `eval(...)` call counts.
        Expr::Call(call) => {
            matches!(call.callee.as_ref(), Expr::Ident { name, .. } if name == "eval")
                || expr_may_capture(&call.callee)
                || call.args.iter().any(|arg| match arg {
                    CallArg::Expr(expr) | CallArg::Spread(expr) => expr_may_capture(expr),
                })
        }
        Expr::Paren { expr, .. }
        | Expr::Unary { arg: expr, .. }
        | Expr::Update { arg: expr, .. }
        | Expr::Spread { arg: expr, .. }
        | Expr::Await { arg: expr, .. }
        | Expr::PrivateIn { right: expr, .. } => expr_may_capture(expr),
        Expr::Yield { arg, .. } => arg.as_deref().is_some_and(expr_may_capture),
        Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
            expr_may_capture(left) || expr_may_capture(right)
        }
        Expr::Conditional {
            test, cons, alt, ..
        } => expr_may_capture(test) || expr_may_capture(cons) || expr_may_capture(alt),
        Expr::Assign { left, right, .. } => {
            assign_target_may_capture(left) || expr_may_capture(right)
        }
        Expr::Sequence { exprs, .. } => exprs.iter().any(expr_may_capture),
        Expr::Member(member) => member_may_capture(member),
        Expr::New(new) => {
            expr_may_capture(&new.callee)
                || new.args.iter().any(|arg| match arg {
                    CallArg::Expr(expr) | CallArg::Spread(expr) => expr_may_capture(expr),
                })
        }
        Expr::TaggedTemplate { tag, template, .. } => {
            expr_may_capture(tag) || expr_may_capture(template)
        }
        Expr::TemplateLit { expressions, .. } => expressions.iter().any(expr_may_capture),
        Expr::Array { elements, .. } => elements.iter().flatten().any(|element| match element {
            js_syntax::ast::expr::ArrayExprElement::Expr(expr)
            | js_syntax::ast::expr::ArrayExprElement::Spread(expr) => expr_may_capture(expr),
        }),
        Expr::Object { props, .. } => props.iter().any(|property| {
            prop_key_may_capture(&property.key)
                || match &property.value {
                    // Method shorthand (incl. get/set) is a closure-creation point.
                    ObjectPropValue::Method(_) => true,
                    ObjectPropValue::Expr(expr) | ObjectPropValue::Spread(expr) => {
                        expr_may_capture(expr)
                    }
                }
        }),
        Expr::ImportCall {
            source, options, ..
        } => {
            expr_may_capture(source) || options.as_deref().is_some_and(expr_may_capture)
        }
        Expr::This(_)
        | Expr::Super(_)
        | Expr::NewTarget(_)
        | Expr::Ident { .. }
        | Expr::Lit(_)
        | Expr::Regex { .. }
        | Expr::ImportMeta(_) => false,
    }
}

fn store_ident(name: &str, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    if name == "arguments" {
        note_arguments_observation(ctx);
    }
    let src = func.freereg() - 1;
    let reference = ctx.resolve_var(name);
    if ctx.uses_dynamic_name(&reference) {
        let idx = ctx.constants.intern_str(name);
        func.e2(
            if ctx.current_strict() {
                Opcode::SetNameStrict
            } else {
                Opcode::SetName
            },
            idx,
            src,
        );
        return;
    }
    match reference {
        VarRef::Local { slot, .. } => func.e2(Opcode::StaLocal, slot, src),
        VarRef::Upvalue(idx) => func.e2(Opcode::StaUpvalue, idx, src),
        VarRef::GlobalLexical => {
            let idx = ctx.constants.intern_str(name);
            func.e2(Opcode::SetGlobalLexical, idx, src);
        }
        VarRef::Global => {
            let idx = ctx.constants.intern_str(name);
            // Strict-mode PutValue on an unresolved reference must throw
            // ReferenceError rather than create a global property (module code
            // is always strict). Route through `SetName`, whose handler
            // (`set_static_name`) enforces the strict check. Sloppy mode keeps
            // `SetGlobal` to preserve legacy global-property creation.
            if ctx.is_declared_global_object_binding(name) {
                func.e2(Opcode::SetGlobalObject, idx, src);
            } else if ctx.current_strict() {
                func.e2(Opcode::SetNameStrict, idx, src);
            } else {
                func.e2(Opcode::SetGlobal, idx, src);
            }
        }
    }
}

/// BindingInitialization targets the binding created by the declaration; it
/// does not perform object Environment Record name resolution. Emits the
/// `InitializeBinding` opcodes (`InitLocal`/`InitUpvalue`), which write through
/// a TDZ slot exactly once — this is the path that finalizes a `let`/`const`
/// initializer and a destructuring binding pattern.
fn store_binding_ident(name: &str, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    if name == "arguments" {
        note_arguments_observation(ctx);
    }
    let src = func.freereg() - 1;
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
                    func.e2(Opcode::StaLocal, slot, src);
                }
                crate::local::BindingKind::Let | crate::local::BindingKind::Const => {
                    func.e2(Opcode::InitLocal, slot, src);
                }
            }
        }
        VarRef::Upvalue(idx) => {
            if ctx.var_target_is_eval_outer() && ctx.eval_outer_var_names.contains(name) {
                func.e2(Opcode::StaUpvalue, idx, src);
            } else {
                func.e2(Opcode::InitUpvalue, idx, src);
            }
        }
        VarRef::GlobalLexical => {
            let idx = ctx.constants.intern_str(name);
            func.e2(Opcode::InitGlobalLexical, idx, src);
        }
        VarRef::Global => {
            let idx = ctx.constants.intern_str(name);
            func.e2(Opcode::SetGlobal, idx, src);
        }
    }
}

/// Bind (or look up) a local slot for a binding pattern. Only simple identifier
/// patterns are supported for the milestone.
fn emit_placeholder(func: &mut FuncEmitter, op: Opcode) -> u16 {
    let idx = func.here();
    func.e0(op);
    idx
}

/// 条件跳转占位（目标占 0，条件寄存器 `cond`；patch 写 `.a`）。
fn emit_jump_placeholder(func: &mut FuncEmitter, op: Opcode, cond: u16) -> u16 {
    let idx = func.here();
    func.e2(op, 0, cond);
    idx
}

fn emit_jump(func: &mut FuncEmitter, op: Opcode, target: u16) {
    func.e1(op, target);
}

fn patch(func: &mut FuncEmitter, at: u16, target: u16) {
    func.code[at as usize].a = target;
}

fn patch_control_jump(func: &mut FuncEmitter, at: u16, target: u16) {
    let instruction = func.code[at as usize];
    if instruction.op == Opcode::AbruptJump {
        func.abrupt_jumps[instruction.a as usize].target_pc = target;
    } else {
        debug_assert!(
            matches!(
                instruction.op,
                Opcode::Jump
                    | Opcode::JumpIfFalse
                    | Opcode::JumpIfTrue
                    | Opcode::JumpIfNullish
            ),
            "control jump patch on non-jump opcode"
        );
        func.code[at as usize].a = target;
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
    /// 阶段 3b：本函数的 `arguments` binding 是否被可观察地引用（标识符
    /// 读/写、var-hoist 声明名、或任意层 direct eval 可达）。函数编译结
    /// 束时为 false 则 VM 跳过 Arguments exotic 对象的构造（slot 保留、
    /// 恒为 undefined 且无人读取 —— 与 spec "未被 ContainsArguments 引
    /// 用则不创建" 一致）。漏标 = 引用静默落到 globalThis.arguments，
    /// 故一切可疑点宁可误标。
    arguments_observed: bool,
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
    // direct eval 的代码可按环境链引用任意层函数的 `arguments` —— 与
    // 标识符引用同链标记（箭头内的 eval 穿透到外层函数帧）。
    note_arguments_observation(ctx);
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
        func: &mut FuncEmitter,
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
            func.e2(Opcode::RenewLocal, slot, kind.as_u8() as u16);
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
    fn leave_block(&mut self, func: &mut FuncEmitter) {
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
    fn pop_loop(&mut self, func: &mut FuncEmitter, break_target: u16, continue_target: u16) {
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

    fn pop_label(&mut self, func: &mut FuncEmitter, break_target: u16) {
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
    fn emit_dispose_unwind(&mut self, func: &mut FuncEmitter, count: usize) {
        for _ in 0..count {
            func.e0(Opcode::TryEnd);
            func.e0(Opcode::DisposeResources);
        }
    }

    fn emit_break(&mut self, func: &mut FuncEmitter, label: Option<&str>) -> bool {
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
    fn emit_continue(&mut self, func: &mut FuncEmitter, label: Option<&str>) -> bool {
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

    fn emit_control_jump(&mut self, func: &mut FuncEmitter, handler_count: usize) -> u16 {
        if handler_count == 0 {
            emit_placeholder(func, Opcode::Jump)
        } else {
            let index = func.abrupt_jumps.len() as u16;
            func.abrupt_jumps.push(crate::module::AbruptJumpSpec {
                target_pc: 0,
                handler_count: handler_count as u16,
            });
            let at = func.here();
            func.e1(Opcode::AbruptJump, index);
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
                    |instruction| match module.constants.get(instruction.b).data() {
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
                        module.constants.get(instruction.b).data()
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
