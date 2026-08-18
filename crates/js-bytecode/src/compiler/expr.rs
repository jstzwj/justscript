//! 表达式编译域：compile_expr 巨型 match（整体挪不拆）+ 调用/可选链/命名求值/字面量/模板/二元删除更新与赋值目标系列（阶段 5 从原 compiler.rs 机械搬出）



use super::*;



pub(crate) fn compile_expr(expr: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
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
                        let ic = func.alloc_ic();
                        func.emit(Instruction::new(Opcode::SetProp, ic));
                    }
                }
                // Set `length` to the total slot count (SetProp stack order is
                // [value, obj, key], so value goes on the stack first).
                let total = ctx.constants.intern_int(elements.len() as i32);
                func.emit(Instruction::new(Opcode::LdaConst, total));
                func.emit(Instruction::new(Opcode::LdaLocal, arr_tmp));
                let len_key = ctx.constants.intern_str("length");
                func.emit(Instruction::new(Opcode::LdaConst, len_key));
                let ic = func.alloc_ic();
                func.emit(Instruction::new(Opcode::SetProp, ic));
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
                    let ic = func.alloc_ic();
                    func.emit(Instruction::new(Opcode::GetProp, ic));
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
                            let ic = func.alloc_ic();
                            func.emit(Instruction::new(Opcode::GetProp, ic)); // [obj, method]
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
pub(crate) fn compile_value_call(call: &CallExpr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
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

pub(crate) fn transparent_callee(expression: &Expr) -> &Expr {
    match expression {
        Expr::Paren { expr, .. } => transparent_callee(expr),
        _ => expression,
    }
}

pub(crate) fn has_optional_chain(expression: &Expr) -> bool {
    match expression {
        Expr::Member(member) => member.optional || has_optional_chain(member.object.as_ref()),
        Expr::Call(call) => call.optional || has_optional_chain(call.callee.as_ref()),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptionalChainStack {
    Value,
    Reference,
}

pub(crate) fn compile_optional_chain(expression: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    compile_optional_chain_with_reference(expression, func, ctx, false);
}

pub(crate) fn compile_optional_chain_as_callee(
    expression: &Expr,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
) {
    compile_optional_chain_with_reference(expression, func, ctx, true);
}

pub(crate) fn compile_optional_chain_with_reference(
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

pub(crate) fn compile_optional_chain_node(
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
                let ic = func.alloc_ic();
                func.emit(Instruction::new(Opcode::GetProp, ic));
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
pub(crate) fn compile_named_evaluation(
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
pub(crate) fn compile_typeof(arg: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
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

pub(crate) fn compile_lit(lit: &Lit, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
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

pub(crate) fn compile_tagged_template(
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
                let ic = func.alloc_ic();
                func.emit(Instruction::new(Opcode::GetProp, ic));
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

pub(crate) fn compile_argument_list(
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
pub(crate) fn emit_binop(op: BinOp, func: &mut BytecodeFunction) {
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
pub(crate) fn compile_delete(arg: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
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

/// Whether a pattern's DestructuringAssignmentTarget is a non-pattern Reference
/// (member, private, super, or identifier). Per ECMA-262 13.15.5.5 step 1, such
/// a target's Reference is evaluated *before* the iterator is stepped.
/// Assignment/Rest wrappers are transparent (their inner target decides).
pub(crate) fn target_is_reference(pat: &Pat) -> bool {
    match pat {
        Pat::Ident { .. } | Pat::Member(_) => true,
        Pat::Assignment { left, .. } | Pat::Rest { arg: left, .. } => target_is_reference(left),
        Pat::Array { .. } | Pat::Object { .. } => false,
    }
}

/// Evaluate the Reference part of a destructuring leaf without fetching or
/// writing its value. This implements the ordering required by
/// Keyed/IteratorDestructuringAssignmentEvaluation.
pub(crate) fn prepare_assignment_target(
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

pub(crate) fn put_prepared_assignment(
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
            let ic = func.alloc_ic();
            func.emit(Instruction::new(
                if ctx.current_strict() {
                    Opcode::SetPropStrict
                } else {
                    Opcode::SetProp
                },
                ic,
            ));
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

pub(crate) fn prepare_assign_target(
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

pub(crate) fn load_prepared_assignment(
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

pub(crate) fn prepare_identifier_target(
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

pub(crate) fn assignment_target_name(target: &AssignTarget) -> Option<String> {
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

pub(crate) fn compile_logical_assignment(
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

/// Push a member property key onto the stack as a Value (string for `.x`,
/// evaluated expr for `[e]`).
pub(crate) fn compile_member_key_push(prop: &MemberProp, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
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
pub(crate) fn compile_prop_key_push(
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

/// Whether an update/assignment operand is a `CallExpression` target
/// (Annex B web-compat): a call, a tagged template, or either parenthesized.
pub(crate) fn expr_is_call_target(expr: &Expr) -> bool {
    match expr {
        Expr::Call(_) => true,
        Expr::Paren { expr, .. } => expr_is_call_target(expr),
        _ => false,
    }
}

pub(crate) fn compile_update(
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

/// Compile an expression whose value is immediately discarded (an expression
/// statement in a non-`<main>` body). For assignments and updates — the two
/// shapes whose value-preserving form pays a `Dup` … `Pop` round-trip per
/// evaluation — emit the side-effect-only form: the stored value goes straight
/// to the target and nothing is left on the operand stack. Everything else
/// falls back to the ordinary form plus `Pop`.
pub(crate) fn compile_expr_discard(expr: &Expr, func: &mut BytecodeFunction, ctx: &mut CompilerCtx) {
    let start_pc = func.code.len();
    match expr {
        Expr::Assign {
            op, left, right, ..
        } => match left {
            // Annex B web-compat (`f() = g()`): identical evaluate-then-throw
            // path, value irrelevant.
            AssignTarget::Call(call_expr) => {
                compile_expr(call_expr, func, ctx);
                func.emit_bare(Opcode::Pop);
                func.emit_bare(Opcode::ThrowCallTarget);
            }
            // Logical assignments short-circuit around the store; their
            // value-preserving lowering is already minimal — keep it.
            AssignTarget::Ident { name, parenthesized, .. }
                if !matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) =>
            {
                let target = prepare_assign_target(left, func, ctx)
                    .expect("identifier assignment target must prepare");
                if *op == AssignOp::Assign {
                    // NamedEvaluation still applies in discard position.
                    if !*parenthesized {
                        compile_named_evaluation(right, name, func, ctx);
                    } else {
                        compile_expr(right, func, ctx);
                    }
                } else {
                    load_prepared_assignment(&target, func, ctx);
                    compile_expr(right, func, ctx);
                    emit_binop(compound_to_binop(*op), func);
                }
                put_prepared_assignment(target, func, ctx);
            }
            AssignTarget::Member(_)
                if !matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) =>
            {
                let target = prepare_assign_target(left, func, ctx)
                    .expect("member assignment target must prepare");
                if *op == AssignOp::Assign {
                    compile_expr(right, func, ctx);
                } else {
                    load_prepared_assignment(&target, func, ctx);
                    compile_expr(right, func, ctx);
                    emit_binop(compound_to_binop(*op), func);
                }
                put_prepared_assignment(target, func, ctx);
            }
            AssignTarget::Pat(pattern) if *op == AssignOp::Assign => {
                compile_expr(right, func, ctx);
                lower_pattern(pattern, PatternMode::PutValue, func, ctx);
            }
            _ => {
                compile_expr(expr, func, ctx);
                func.emit_bare(Opcode::Pop);
            }
        },
        Expr::Update {
            op, prefix, arg, ..
        } => {
            // Discard form is identical for prefix and postfix: the old value
            // is what gets dropped, and ToNumeric-before-store still fires the
            // operand's valueOf exactly once.
            compile_update_discard(*op, arg, func, ctx, expr.span());
        }
        _ => {
            compile_expr(expr, func, ctx);
            func.emit_bare(Opcode::Pop);
        }
    }
    func.annotate_since(start_pc, expr.span());
}

/// Side-effect-only `++`/`--`: load, ToNumeric (valueOf once), delta, store.
fn compile_update_discard(
    op: UpdateOp,
    arg: &Expr,
    func: &mut BytecodeFunction,
    ctx: &mut CompilerCtx,
    span: js_syntax::Span,
) {
    let arith = match op {
        UpdateOp::Inc => Opcode::Inc,
        UpdateOp::Dec => Opcode::Dec,
    };
    if expr_is_call_target(arg) {
        compile_expr(arg, func, ctx);
        func.emit_bare(Opcode::Pop);
        func.emit_bare(Opcode::ThrowCallTarget);
        return;
    }
    match arg {
        Expr::Paren { expr, .. } => compile_update_discard(op, expr, func, ctx, span),
        Expr::Ident { .. } => {
            if let Expr::Ident { name, .. } = arg {
                let target = prepare_identifier_target(name, func, ctx);
                load_prepared_assignment(&target, func, ctx);
                func.emit_bare(Opcode::ToNumeric);
                func.emit_bare(arith);
                put_prepared_assignment(target, func, ctx);
            }
        }
        Expr::Member(m) => {
            let target = prepare_assignment_target(&Pat::Member(m.clone()), func, ctx)
                .expect("member update target must prepare");
            load_prepared_assignment(&target, func, ctx);
            func.emit_bare(Opcode::ToNumeric);
            func.emit_bare(arith);
            put_prepared_assignment(target, func, ctx);
        }
        _ => {
            ctx.errors
                .push(Diagnostic::error(span, "invalid update target"));
            func.emit_bare(Opcode::LdaUndefined);
        }
    }
    let _ = span;
}
