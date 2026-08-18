//! 类编译域：CompiledClass、类定义/求值、字段/方法/静态块发射（阶段 5 从原 compiler.rs 机械搬出）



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

pub(crate) fn emit_field_function_name(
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

pub(crate) fn emit_instance_method_definition(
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
    let ic = func.alloc_ic();
    func.emit(Instruction::new(Opcode::GetProp, ic));
    emit_class_element_key(member, computed_key, func, ctx);
    func.emit_bare(match member.kind {
        ClassMemberKind::Get => Opcode::DefineGetter,
        ClassMemberKind::Set => Opcode::DefineSetter,
        _ => Opcode::DefineMethod,
    });
}

pub(crate) fn emit_class_element_definition(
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

pub(crate) fn emit_class_element_key(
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

pub(crate) fn emit_class_value(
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
