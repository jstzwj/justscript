//! 类编译域：CompiledClass、类定义/求值、字段/方法/静态块发射（阶段 5 从原 compiler.rs 机械搬出；阶段 10 寄存器化）


use super::*;



pub(crate) struct CompiledClass {
    constructor: u32,
    instance_initializer: Option<u32>,
    static_initializer: Option<u32>,
    computed_keys: Vec<Expr>,
    private_scope: std::collections::HashMap<String, u32>,
}

/// Compile and emit ClassDefinitionEvaluation while the class's immutable name
/// environment is active. `binding_name` is the source-level BindingIdentifier;
/// `display_name` also includes inferred names for anonymous class expressions.
pub(crate) fn compile_class_definition(
    span: js_syntax::Span,
    binding_name: Option<&str>,
    display_name: Option<&str>,
    members: &[js_syntax::ast::expr::ClassMember],
    superclass: Option<&Expr>,
    func: &mut FuncEmitter,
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
pub(crate) fn compile_class_value(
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
    let mut ctor = FuncEmitter::new(ctor);
    if !ctor_has_parameter_expressions {
        preallocate_function_body_bindings(&ctor_body, &mut ctor, ctx, false);
    }
    declare_arguments_binding(&mut ctor, false, ctx);
    capture_visible_environment(ctx);

    if superclass.is_some() && !has_constructor {
        // 合成派生默认构造器：转发全部实参调 super。PrepareSuperCall 写
        // r0=newTarget, r1=superConstructor；this 落 r0（VM 对构造器返回
        // undefined 时自动回退 this，此值仅为对齐协议）。
        ctor.e1(Opcode::PrepareSuperCall, 0);
        ctor.e3(Opcode::CallSuper, 0, 0, u16::MAX);
        ctor.produced(1); // 双写 [r0, r1]（newTarget/superConstructor）
        ctor.free_to(0);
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
    let w = ctor.freereg();
    ctor.emit_at(Instruction::a(Opcode::LdaUndefined, w), span);
    ctor.produced(w);
    ctor.emit_at(Instruction::a(Opcode::Return, w), span);
    ctor.annotate_since(0, span);

    let upvalues = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|b| b.spec)
        .collect();
    let mut ctor = ctor.finish();
    ctor.upvalues = upvalues;
    ctor.upvalue_names = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|binding| binding.name.clone())
        .collect();
    // 阶段 3b：同 compile_function_value —— 未观察到 `arguments` 引用
    // 的构造器跳过 exotic 对象构造。
    if !ctx
        .scopes
        .last()
        .is_some_and(|scope| scope.arguments_observed)
    {
        ctor.arguments_object_slot = None;
    }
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
        let mut initializer = FuncEmitter::new(initializer);
        for (member_index, member) in members.iter().enumerate() {
            if member.static_ {
                continue;
            }
            if let ClassMemberValue::Field(field) = &member.value {
                // 每字段：value@r0（或 undefined），this@r1，定义后复位。
                match field {
                    Some(expression) => {
                        compile_expr(expression, &mut initializer, ctx);
                        emit_field_function_name(expression, member, &mut initializer, ctx);
                    }
                    None => {
                        initializer.e1(Opcode::LdaUndefined, 0);
                        initializer.produced(0);
                    }
                }
                initializer.e1(Opcode::LdaThis, 1);
                initializer.produced(1);
                emit_class_element_definition(
                    member,
                    computed_indices[member_index],
                    &mut initializer,
                    ctx,
                    false,
                );
                initializer.free_to(0);
            }
        }
        let w = initializer.freereg();
        initializer.emit_at(Instruction::a(Opcode::LdaUndefined, w), span);
        initializer.produced(w);
        initializer.emit_at(Instruction::a(Opcode::Return, w), span);
        initializer.annotate_since(0, span);
        let mut initializer = initializer.finish();
        initializer.upvalues = ctx
            .scopes
            .last()
            .unwrap()
            .upvalues
            .iter()
            .map(|b| b.spec)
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
            || matches!(&member.value, ClassMemberValue::Method(_))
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
        let mut initializer = FuncEmitter::new(initializer);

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
            // fn@r0, this@r1，定义后复位。私有实例元素走 Template 变体
            //（c=函数 id，免物化）；先探 key 形态。
            let is_private = matches!(&member.key, js_syntax::ast::pat::PropKey::Private(_));
            if !(is_private && !member.static_) {
                initializer.e2(Opcode::LdaFunction, 0, method_id as u16);
                initializer.produced(0);
            }
            initializer.e1(Opcode::LdaThis, 1);
            initializer.produced(1);
            if member.static_ {
                emit_class_element_definition(member, computed_key, &mut initializer, ctx, true);
            } else {
                emit_instance_method_definition(
                    member,
                    computed_key,
                    method_id,
                    &mut initializer,
                    ctx,
                );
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
                        None => {
                            initializer.e1(Opcode::LdaUndefined, 0);
                            initializer.produced(0);
                        }
                    }
                    initializer.e1(Opcode::LdaThis, 1);
                    initializer.produced(1);
                    emit_class_element_definition(
                        member,
                        computed_indices[member_index],
                        &mut initializer,
                        ctx,
                        false,
                    );
                    initializer.free_to(0);
                }
                ClassMemberValue::StaticBlock(_) => {
                    let block_id = static_blocks[member_index]
                        .expect("every static block has a compiled body");
                    // this@r0, callee@r1, CallMethod(argc=0)，结果弃置。
                    initializer.e1(Opcode::LdaThis, 0);
                    initializer.produced(0);
                    initializer.e2(Opcode::LdaFunction, 1, block_id as u16);
                    initializer.produced(1);
                    initializer.e3(Opcode::CallMethod, 0, 0, 0);
                    initializer.free_to(0);
                }
                _ => {}
            }
        }
        let w = initializer.freereg();
        initializer.emit_at(Instruction::a(Opcode::LdaUndefined, w), span);
        initializer.produced(w);
        initializer.emit_at(Instruction::a(Opcode::Return, w), span);
        initializer.annotate_since(0, span);
        let mut initializer = initializer.finish();
        initializer.upvalues = ctx
            .scopes
            .last()
            .unwrap()
            .upvalues
            .iter()
            .map(|b| b.spec)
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

pub(crate) fn emit_field_function_name(
    expression: &Expr,
    member: &js_syntax::ast::expr::ClassMember,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    if !is_anonymous_function_definition(expression) {
        return;
    }
    let name = match &member.key {
        js_syntax::ast::pat::PropKey::Ident(name) | js_syntax::ast::pat::PropKey::String(name) => {
            name.clone()
        }
        js_syntax::ast::pat::PropKey::Private(name) => format!("#{name}"),
        js_syntax::ast::pat::PropKey::Number(n) => js_runtime::value::number_to_string(*n),
        js_syntax::ast::pat::PropKey::Computed(_) => return,
    };
    let name = ctx.constants.intern_str(name);
    // 原地命名：值在 r[freereg-1]。
    let w = func.freereg() - 1;
    func.e2(Opcode::SetFunctionName, w, name);
}

/// 实例方法定义。输入 staging：`fn@r0, this@r1`（调用方布置），定义后
/// 复位 freereg=0。方法装到 `this.prototype` 上。
pub(crate) fn emit_instance_method_definition(
    member: &js_syntax::ast::expr::ClassMember,
    computed_key: Option<u16>,
    method_id: u32,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    use js_syntax::ast::expr::ClassMemberKind;
    // fn@0, this@1。
    if let js_syntax::ast::pat::PropKey::Private(name) = &member.key {
        let private = ctx.private_name_constant(name, member.span);
        let opcode = match member.kind {
            ClassMemberKind::Get => Opcode::DefinePrivateGetterTemplate,
            ClassMemberKind::Set => Opcode::DefinePrivateSetterTemplate,
            _ => Opcode::DefinePrivateMethodTemplate,
        };
        // a=obj(this=r1), b=私有名常量, c=函数 id（Template 变体）。
        func.e3(opcode, 1, private, method_id as u16);
        func.free_to(1);
        return;
    }

    let prototype = ctx.constants.intern_str("prototype");
    // this(r1) → prototype（覆写 r1）。
    func.e3(Opcode::GetNamedProp, 1, 1, prototype);
    emit_class_element_key(member, computed_key, func, ctx); // key@r2
    func.e3(
        match member.kind {
            ClassMemberKind::Get => Opcode::DefineGetter,
            ClassMemberKind::Set => Opcode::DefineSetter,
            _ => Opcode::DefineMethod,
        },
        1, // a=obj=prototype
        2, // b=key
        0, // c=fn
    );
    func.free_to(0);
}

/// 字段/静态元素定义。输入 staging：`value@r0, this@r1`，定义后复位
/// freereg=0。
pub(crate) fn emit_class_element_definition(
    member: &js_syntax::ast::expr::ClassMember,
    computed_key: Option<u16>,
    func: &mut FuncEmitter,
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
        // a=obj(this=r1), b=私有名常量, c=value(r0)。
        func.e3(opcode, 1, private, 0);
    } else {
        emit_class_element_key(member, computed_key, func, ctx); // key@r2
        func.e3(
            match member.kind {
                ClassMemberKind::Get => Opcode::DefineGetter,
                ClassMemberKind::Set => Opcode::DefineSetter,
                _ if method => Opcode::DefineMethod,
                // The key was coerced exactly once at class definition.
                // Use it to name only anonymous field initializers.
                _ if computed_key.is_some() && matches!(&member.value,
                    js_syntax::ast::expr::ClassMemberValue::Field(Some(expression))
                    if is_anonymous_function_definition(expression)
                ) => Opcode::DefineObjectPropertyComputed,
                _ => Opcode::DefineDataProperty,
            },
            1, // a=obj=this
            2, // b=key
            0, // c=value
        );
    }
    func.free_to(0);
}

/// 类元素 key → 寄存器 `r[freereg]`（freereg+1）。
pub(crate) fn emit_class_element_key(
    member: &js_syntax::ast::expr::ClassMember,
    computed_key: Option<u16>,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    let w = func.freereg();
    if let Some(index) = computed_key {
        func.e2(Opcode::LoadClassFieldKey, w, index);
    } else {
        compile_prop_key_push(&member.key, member.computed, func, ctx);
    }
    func.produced(w);
}

/// 类求值序（寄存器版）。设进入 freereg=w：
/// superclass?→r_w；ctor 函数值→r_{w+1}（类值）；instance initializer →
/// r_{w+2} 记录；SetClassHeritage；激活私有环境；computed keys 依次
/// r_{w+2} 追加；内名 InitLocal；静态初始化器经 CallMethod(this=类) 执行；
/// 类值留存 r_{w+1}（freereg=w+2）。
pub(crate) fn emit_class_value(
    class: CompiledClass,
    superclass: Option<&Expr>,
    inner_name_slot: Option<u16>,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    let base = func.freereg();
    if let Some(superclass) = superclass {
        compile_expr(superclass, func, ctx); // → r_base
    }
    let class_reg = if superclass.is_some() { base + 1 } else { base };
    func.e2(Opcode::LdaFunction, class_reg, class.constructor as u16);
    func.produced(class_reg);
    if let Some(initializer) = class.instance_initializer {
        let init_reg = class_reg + 1;
        func.e2(Opcode::LdaFunction, init_reg, initializer as u16);
        func.produced(init_reg);
        func.e2(Opcode::SetClassInstanceInitializer, class_reg, init_reg);
        func.free_to(class_reg + 1);
    }
    if superclass.is_some() {
        func.e2(Opcode::SetClassHeritage, class_reg, base);
    }
    func.e1(Opcode::ActivateClassPrivateEnvironment, class_reg);
    ctx.private_scopes.push(class.private_scope);
    for expression in &class.computed_keys {
        // key → r[class_reg+1]，追加进类的定义期 key 表（类值不动）。
        compile_expr(expression, func, ctx);
        let key_reg = func.freereg() - 1;
        func.e2(Opcode::DefineClassFieldKey, class_reg, key_reg);
        func.free_to(class_reg + 1);
    }
    ctx.private_scopes.pop();
    if let Some(slot) = inner_name_slot {
        // ClassDefinitionEvaluation initializes the immutable inner name only
        // after heritage and computed keys have been evaluated, but before
        // static fields and blocks run. 类值留在 class_reg，无 Dup。
        func.e2(Opcode::InitLocal, slot, class_reg);
    }
    if let Some(initializer) = class.static_initializer {
        // this=类(class_reg), callee@class_reg+1；dst=callee 槽（类值在
        // this 槽必须存活——InitLocal/SetGlobal 随后读它）。
        let callee = class_reg + 1;
        func.e2(Opcode::LdaFunction, callee, initializer as u16);
        func.produced(callee);
        func.e3(Opcode::CallMethod, callee, class_reg, 0);
        func.free_to(callee);
        func.free_to(class_reg + 1);
    }
    func.e0(Opcode::DeactivateClassPrivateEnvironment);
    // A class expression, including one with heritage, produces exactly
    // one register. The temporary superclass slot is no longer needed.
    if class_reg != base {
        func.e2(Opcode::Mov, base, class_reg);
    }
    func.free_to(base + 1);
}

/// Compile one class static block as its own strict, method-like function.
/// Each block needs independent Variable and Lexical Environments; the hidden
/// class static initializer only sequences their calls with static fields.
pub(crate) fn compile_class_static_block(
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

    let mut block = FuncEmitter::new(block);
    preallocate_function_body_bindings(body, &mut block, ctx, false);
    capture_visible_environment(ctx);

    compile_stmt_list_body(body, &mut block, ctx);
    let w = block.freereg();
    block.emit_at(Instruction::a(Opcode::LdaUndefined, w), span);
    block.produced(w);
    block.emit_at(Instruction::a(Opcode::Return, w), span);
    block.annotate_since(0, span);
    let mut block = block.finish();
    block.upvalues = ctx
        .scopes
        .last()
        .unwrap()
        .upvalues
        .iter()
        .map(|b| b.spec)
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
