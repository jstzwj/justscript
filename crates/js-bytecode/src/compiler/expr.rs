//! 表达式编译域：compile_expr 巨型 match（整体挪不拆）+ 调用/可选链/命名求值/字面量/模板/二元删除更新与赋值目标系列（阶段 5 从原 compiler.rs 机械搬出）
//!
//! 阶段 10 寄存器化：`compile_expr` 契约 = 结果落 `r[freereg]`、返回时
//! freereg+1（子表达式在消费点覆写同槽）。关键惯用法：
//!
//! - **短路 `&&`/`||`/`??`**：lhs@w，`JumpIf*`（读不消耗）b=w，rhs 前
//!   `free_to(w)` 使其覆写 w —— 两分支同寄存器，无 Dup/Pop。
//! - **调用 staging**：`[callee, args...]`/`[this, callee, args...]` 连续
//!   借用调用者寄存器区；dst 覆写首槽。
//! - **PreparedAssignmentTarget**：object/key/base 字段从 temp 局部改为
//!   **钉住寄存器**（prepare 时求值落位，跨 RHS 副作用存活）；
//!   `put_prepared_assignment` 读 `r[freereg-1]` 的值**不消耗**（赋值表达
//!   式值语义）。复合赋值的 key 转换走 PrepareMemberRef/GetMemberRef/LdaRefKey
//!   三段（用户 ToPropertyKey 恰一次跨 get+set）。
//! - **可选链**：链值槽动态推进——Member 步产 `v+1`（保留 v 作 this），
//!   Call 的 dst 落 `v+1`；尾节点统一结果槽由编译器回传，短路路径在
//!   结果槽 `LdaUndefined`。
//! - **super 调用专用序列**：this@P → superbase@P+1 → key@P+2 →
//!   `GetSuperProp dst=P+1`（覆写 superbase 作 callee）→ `free_to(P+2)` →
//!   args 从 P+2 连续 staging。





use super::*;



pub(crate) fn compile_expr(expr: &Expr, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    let start_pc = func.code.len();
    match expr {
        Expr::Lit(lit) => compile_lit(lit, func, ctx),
        Expr::Ident { name, .. } => load_ident(name, func, ctx),
        Expr::Paren { expr, .. } => compile_expr(expr, func, ctx),
        Expr::Unary { op, arg, .. } => match op {
            js_syntax::ast::op::UnaryOp::Delete => compile_delete(arg, func, ctx),
            js_syntax::ast::op::UnaryOp::Typeof => compile_typeof(arg, func, ctx),
            _ => {
                let w = func.freereg();
                compile_expr(arg, func, ctx); // arg@w
                func.e2(
                    crate::reg::for_unaryop(*op).expect("non-delete unary opcode must lower"),
                    w,
                    w,
                ); // 覆写
            }
        },
        Expr::Binary {
            op, left, right, ..
        } => {
            // lhs 的实际落槽不一定是进入时的 freereg（方法调用产 callee
            // 槽 w+1），求值后快照；rhs 落其上一格，binop dst 覆写 lhs 槽。
            compile_expr(left, func, ctx);
            let lhs_w = func.freereg() - 1;
            compile_expr(right, func, ctx); // rhs@lhs_w+1
            emit_binop(*op, lhs_w, func);
        }
        Expr::PrivateIn {
            name, right, span, ..
        } => {
            let w = func.freereg();
            compile_expr(right, func, ctx); // rhs@w
            let private = ctx.private_name_constant(name, *span);
            func.e3(Opcode::PrivateIn, w, w, private); // a=dst, b=obj, c=const
        }
        Expr::Logical {
            op, left, right, ..
        } => {
            // Short-circuit. `a && b`: if a falsy, result is a; else b.
            // JumpIf* READS without consuming, and the rhs is compiled to
            // OVERWRITE the lhs slot — both branches leave the result in r_w.
            let w = func.freereg();
            compile_expr(left, func, ctx); // lhs@w
            if *op == BinOp::NullishCoal {
                // `??`: lhs nullish → result is lhs (stays in r_w); else rhs.
                let rhs = emit_jump_placeholder(func, Opcode::JumpIfNullish, w);
                let done = emit_placeholder(func, Opcode::Jump);
                patch(func, rhs, func.here());
                func.free_to(w); // rhs 覆写 w
                compile_expr(right, func, ctx);
                patch(func, done, func.here());
                func.annotate_since(start_pc, expr.span());
                return;
            }
            let jmp = match op {
                BinOp::And => emit_jump_placeholder(func, Opcode::JumpIfFalse, w),
                BinOp::Or => emit_jump_placeholder(func, Opcode::JumpIfTrue, w),
                _ => unreachable!("logical expression has a logical operator"),
            };
            func.free_to(w); // rhs 覆写 w（跳转路径的 lhs 值就留在 w）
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
            // Concatenate: quasi0 seeds the accumulator register; each further
            // quasi/expression lands in the scratch slot above it and Add folds
            // it back down. acc@w, segment@w+1.
            let w = func.freereg();
            let mut first = true;
            let mut exprs = expressions.iter();
            for (cooked, raw) in quasis {
                let text = cooked.clone().unwrap_or_else(|| raw.clone());
                let idx = ctx.constants.intern_str(text);
                if first {
                    func.e2(Opcode::LdaConst, w, idx);
                    func.produced(w);
                    first = false;
                } else {
                    func.e2(Opcode::LdaConst, w + 1, idx);
                    func.produced(w + 1);
                    func.e3(Opcode::Add, w, w, w + 1);
                    func.free_to(w + 1);
                }
                if let Some(e) = exprs.next() {
                    compile_expr(e, func, ctx); // segment@w+1
                    func.e2(Opcode::ToString, w + 1, w + 1); // String hint（可观察顺序与 Add 的 Default hint 不同）
                    func.e3(Opcode::Add, w, w, w + 1);
                    func.free_to(w + 1);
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
                // Fast path: elements staged in [base..base+count), NewArray
                // overwrites the first element slot with the array.
                let base = func.freereg();
                let mut count = 0u16;
                for el in elements.iter().flatten() {
                    if let ArrayExprElement::Expr(e) = el {
                        compile_expr(e, func, ctx);
                        count += 1;
                    }
                }
                func.e3(Opcode::NewArray, base, base, count);
                func.produced(base); // 空数组时无元素 produced，dst 写即记录
                func.free_to(base + 1);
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
                // arr@base 钉住；value/key 瞬态于 base+1/base+2。
                let base = func.freereg();
                func.e3(Opcode::NewArray, base, base, 0);
                func.produced(base);
                for (i, el) in elements.iter().enumerate() {
                    if let Some(ArrayExprElement::Expr(e)) = el {
                        let v = func.freereg();
                        compile_expr(e, func, ctx); // v@base+1
                        let k = func.freereg(); // base+2
                        let idx = ctx.constants.intern_int(i as i32);
                        func.e2(Opcode::LdaConst, k, idx);
                        func.produced(k);
                        func.e3(Opcode::SetProp, base, k, v); // a=obj,b=key,c=value
                        func.free_to(v);
                    }
                }
                // Set `length` to the total slot count.
                let v = func.freereg();
                let total = ctx.constants.intern_int(elements.len() as i32);
                func.e2(Opcode::LdaConst, v, total);
                func.produced(v);
                let k = func.freereg();
                let len_key = ctx.constants.intern_str("length");
                func.e2(Opcode::LdaConst, k, len_key);
                func.produced(k);
                func.e3(Opcode::SetProp, base, k, v);
                func.free_to(base + 1); // 数组值保留@base
                func.annotate_since(start_pc, expr.span());
                return;
            }
            // Spread path: build incrementally. arr@base 钉住。
            let base = func.freereg();
            func.e3(Opcode::NewArray, base, base, 0);
            func.produced(base);
            for el in elements.iter().flatten() {
                match el {
                    ArrayExprElement::Expr(e) => {
                        let w = func.freereg();
                        compile_expr(e, func, ctx); // v@w
                        func.e2(Opcode::ArrayPush, base, w);
                        func.free_to(w);
                    }
                    ArrayExprElement::Spread(src) => {
                        // Drive the iterator protocol via the frozen IterStep /
                        // IterValue opcodes (same as `for-of` and array
                        // patterns): iter@base+1 / step@base+2 钉住跨回边，
                        // value 覆写 step 槽后 ArrayPush。
                        let iter = func.freereg();
                        compile_expr(src, func, ctx); // src@iter
                        func.e2(Opcode::GetIterator, iter, iter); // 覆写
                        let step = func.reserve(1);
                        let ls = func.here();
                        func.e2(Opcode::IterStep, step, iter); // result|false@step
                        let le = emit_jump_placeholder(func, Opcode::JumpIfFalse, step);
                        func.e3(Opcode::IterValue, step, iter, step); // value 覆写
                        func.e2(Opcode::ArrayPush, base, step);
                        emit_jump(func, Opcode::Jump, ls);
                        patch(func, le, func.here());
                        func.free_to(iter); // iter/step 释放
                    }
                }
            }
            func.free_to(base + 1); // 数组值保留@base
        }
        Expr::Object { props, .. } => {
            // obj@base 钉住；value/key 瞬态于其上。
            let base = func.freereg();
            func.e1(Opcode::NewObject, base);
            func.produced(base);
            for p in props {
                match &p.value {
                    ObjectPropValue::Spread(source) => {
                        // Frozen CopyDataProperties contract:
                        // (dst, target, source, excluded) — dst overwrites
                        // target. Object spread passes an empty exclusion list
                        // (object rest is the only caller with non-empty
                        // exclusions).
                        let src = func.freereg();
                        compile_expr(source, func, ctx); // src@base+1
                        let ex = func.freereg(); // base+2
                        func.e3(Opcode::NewArray, ex, ex, 0);
                        func.produced(ex);
                        func.e4(Opcode::CopyDataProperties, base, base, src, ex);
                        func.free_to(src);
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
                            let v = func.freereg();
                            compile_expr(value, func, ctx); // v@base+1
                            func.e2(Opcode::SetObjectPrototype, base, v);
                            func.free_to(v);
                        } else if p.computed {
                            // KV order: a computed property name evaluates and
                            // ToPropertyKeys the key BEFORE the value (§13.2.5.5
                            // step 3 runs ToPropertyKey, then the value is
                            // evaluated). The converted key is stashed in a ref
                            // entry via PrepareMemberRef and re-materialized
                            // with LdaRefKey for the define (user conversion
                            // runs exactly once).
                            let key = func.freereg(); // base+1
                            compile_prop_key_push(&p.key, true, func, ctx); // raw key
                            let ref_id = func.alloc_ref();
                            func.e2(Opcode::PrepareMemberRef, ref_id, key);
                            let v = func.freereg(); // base+2
                            compile_expr(value, func, ctx);
                            let k = func.freereg(); // base+3：转换后 key
                            func.e2(Opcode::LdaRefKey, k, ref_id);
                            func.produced(k);
                            // A computed property key names an anonymous
                            // function value at runtime (SetFunctionName with
                            // the computed key, including Symbol `[desc]`)——
                            // 仅 IsAnonymousFunctionDefinition（`(0, f)` 不取）。
                            let op = if is_anonymous_function_definition(value) {
                                Opcode::DefineObjectPropertyComputed
                            } else {
                                Opcode::DefineDataProperty
                            };
                            func.e3(op, base, k, v);
                            func.free_to(key);
                        } else if is_anonymous_function_definition(value) {
                            // NamedEvaluation for a property value that is an
                            // anonymous function/class/arrow (13.2.5.5 step
                            // 6.a). 静态名一条指令：key 直取常量池。
                            let v = func.freereg(); // base+1
                            let prop_name = static_prop_key_name(&p.key)
                                .expect("non-computed keys have a static name");
                            compile_named_evaluation(value, &prop_name, func, ctx);
                            let k = ctx.constants.intern_str(&prop_name);
                            func.e3(Opcode::DefineObjectPropertyNamed, base, v, k);
                            func.free_to(v);
                        } else {
                            // 非 IsAnonymousFunctionDefinition（`(0, f)` 逗号
                            // 序列等）：普通数据属性，运行期不取名。
                            let k = func.freereg(); // base+1
                            let prop_name = static_prop_key_name(&p.key)
                                .expect("non-computed keys have a static name");
                            let idx = ctx.constants.intern_str(&prop_name);
                            func.e2(Opcode::LdaConst, k, idx);
                            func.produced(k);
                            let v = func.freereg(); // base+2
                            compile_expr(value, func, ctx);
                            func.e3(Opcode::DefineDataProperty, base, k, v);
                            func.free_to(k);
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
                        let v = func.freereg(); // base+1
                        func.e2(Opcode::LdaFunction, v, id as u16);
                        func.produced(v);
                        let k = func.freereg(); // base+2
                        compile_prop_key_push(&p.key, p.computed, func, ctx); // key@k
                        // （computed=false 时静态 Ident/String/Number 均物化为常量）
                        let opcode = match p.kind {
                            js_syntax::ast::expr::ObjectPropKind::Get => Opcode::DefineObjectGetter,
                            js_syntax::ast::expr::ObjectPropKind::Set => Opcode::DefineObjectSetter,
                            js_syntax::ast::expr::ObjectPropKind::Init => {
                                Opcode::DefineObjectMethod
                            }
                        };
                        func.e3(opcode, base, k, v); // a=obj, b=key, c=value
                        func.free_to(v);
                    }
                }
            }
            func.free_to(base + 1); // obj 值保留@base
        }
        Expr::Member(m) => {
            if has_optional_chain(expr) {
                compile_optional_chain(expr, func, ctx);
            } else if matches!(m.object.as_ref(), Expr::Super(_)) {
                // super.x 读：this 先读（TDZ 序），superbase/key 钉住，
                // GetSuperProp dst 覆写 this 槽。
                let base = func.freereg();
                func.e1(Opcode::LdaThis, base);
                func.produced(base);
                let sb = base + 1;
                func.e1(Opcode::LdaSuperBase, sb);
                func.produced(sb);
                let k = base + 2;
                compile_super_key_reg(&m.property, k, func, ctx);
                func.e4(Opcode::GetSuperProp, base, sb, base, k); // key 转换写回 k
                func.free_to(base + 1);
            } else {
                let w = func.freereg();
                compile_expr(&m.object, func, ctx); // obj@w
                emit_member_read(w, w, &m.property, m.span, func, ctx); // 覆写 w
            }
        }
        Expr::New(n) => {
            let base = func.freereg();
            compile_expr(&n.callee, func, ctx);
            // callee 槽 = 求值后的值槽（freereg-1）。多数 callee 单槽落
            // base，但 `new class extends P {...}(args)` 的 class 表达式产
            // [superclass, class] 双槽——callee@base+1。b 用 base 会 new
            // 到 superclass（匿名 class 自定义 constructor 被跳过的根因）。
            let callee_slot = func.freereg() - 1;
            if n.args.iter().any(|arg| matches!(arg, CallArg::Spread(_))) {
                compile_argument_list(&n.args, func, ctx); // list@callee+1
                let list = func.freereg() - 1;
                func.e3(Opcode::NewWithArgumentList, callee_slot, callee_slot, list);
                func.free_to(base + 1);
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
                        let w = func.freereg();
                        func.e1(Opcode::LdaUndefined, w);
                        func.produced(w);
                    }
                }
                count += 1;
            }
            func.e3(Opcode::New, callee_slot, callee_slot, count); // dst 覆写 callee 槽
            if callee_slot != base {
                // class 双槽 callee：结果 Mov 回语句入口 base（staging 契约）。
                func.e2(Opcode::Mov, base, callee_slot);
            }
            func.free_to(base + 1);
        }
        Expr::Conditional {
            test, cons, alt, ..
        } => {
            // test@w；cons/alt 均覆写 w（分支汇合同寄存器）。
            let w = func.freereg();
            compile_expr(test, func, ctx);
            let jf = emit_jump_placeholder(func, Opcode::JumpIfFalse, w);
            func.free_to(w);
            compile_expr(cons, func, ctx);
            let je = emit_placeholder(func, Opcode::Jump);
            patch(func, jf, func.here());
            func.free_to(w);
            compile_expr(alt, func, ctx);
            patch(func, je, func.here());
        }
        Expr::Sequence { exprs, .. } => {
            // 每个子表达式覆写同槽，只有最后一个的值留下。
            let w = func.freereg();
            for (index, expression) in exprs.iter().enumerate() {
                compile_expr(expression, func, ctx); // 覆写 w
                if index + 1 != exprs.len() {
                    func.free_to(w);
                }
            }
            if exprs.is_empty() {
                func.e1(Opcode::LdaUndefined, w);
                func.produced(w);
            }
        }
        Expr::Assign {
            op, left, right, ..
        } => {
            // Annex B web-compat call target diverts BEFORE the logical-
            // assignment path (which requires a preparable target): same
            // evaluate-then-throw semantics as every other operator.
            if let AssignTarget::Call(call_expr) = left {
                let w = func.freereg();
                compile_expr(call_expr, func, ctx); // callee 已运行（副作用）
                func.e1(Opcode::ThrowCallTarget, w);
                func.free_to(w);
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
                    let w = func.freereg();
                    compile_expr(call_expr, func, ctx);
                    func.e1(Opcode::ThrowCallTarget, w);
                    func.free_to(w);
                }
                AssignTarget::Ident {
                    name,
                    parenthesized,
                    ..
                } => {
                    let base = func.freereg();
                    if *op == AssignOp::Assign {
                        let mut target = prepare_assign_target(left, func, ctx)
                            .expect("identifier assignment target must prepare");
                        // NamedEvaluation: `f = function(){}` applies SetFunctionName
                        // with the identifier name (13.15.4 step 1.e, IsIdentifierRef
                        // is true for an identifier assignment target). A
                        // parenthesized target `(f) = …` is not an IdentifierRef,
                        // so no name is inferred.
                        let _ = &mut target;
                        if !*parenthesized {
                            compile_named_evaluation(right, name, func, ctx);
                        } else {
                            compile_expr(right, func, ctx);
                        }
                        // put 读 r[freereg-1] 不消耗 —— 赋值表达式值天然保留
                        // （栈机的 Dup 消失）。
                        put_prepared_assignment(target, func, ctx);
                        let w = func.freereg() - 1;
                        if w != base {
                            func.e2(Opcode::Mov, base, w);
                        }
                        func.free_to(base + 1);
                    } else {
                        // Compound: resolve the Reference once, load, op=, then
                        // write through the same Environment Record.
                        let mut target = prepare_assign_target(left, func, ctx)
                            .expect("identifier assignment target must prepare");
                        load_prepared_assignment(&mut target, func, ctx); // old@w
                        compile_expr(right, func, ctx); // rhs@w+1
                        emit_binop(compound_to_binop(*op), func.freereg() - 2, func);
                        put_prepared_assignment(target, func, ctx); // 值@freereg-1
                        let w = func.freereg() - 1;
                        if w != base {
                            func.e2(Opcode::Mov, base, w);
                        }
                        func.free_to(base + 1);
                    }
                }
                AssignTarget::Member(m) => {
                    // 表达式值 Mov 归位到语句入口水位（prepare 钉住区上方），
                    // 参数/数组元素的单槽占位连续性成立。
                    let base = func.freereg();
                    if *op == AssignOp::Assign {
                        // BKR: evaluate the Reference (object then key) BEFORE the
                        // RHS, then PutValue. The prepared-target machinery
                        // evaluates object/key into pinned registers in spec
                        // order and reloads them for the put, so side effects
                        // run base → key(-expr) → RHS, with the base null-check
                        // and the key's ToPropertyKey firing at PutValue (after
                        // the RHS) — matching `a()[b()] = c()` ⇒ a,b,c,b.toString.
                        let _ = m;
                        let target = prepare_assign_target(left, func, ctx)
                            .expect("member assignment target must prepare");
                        compile_expr(right, func, ctx); // 值@freereg-1
                        put_prepared_assignment(target, func, ctx); // 值保持
                        let w = func.freereg() - 1;
                        if w != base {
                            func.e2(Opcode::Mov, base, w);
                        }
                        func.free_to(base + 1);
                    } else {
                        let mut target = prepare_assign_target(left, func, ctx)
                            .expect("member assignment target must prepare");
                        load_prepared_assignment(&mut target, func, ctx); // old@w
                        compile_expr(right, func, ctx); // rhs@w+1
                        emit_binop(compound_to_binop(*op), func.freereg() - 2, func);
                        put_prepared_assignment(target, func, ctx);
                        let w = func.freereg() - 1;
                        if w != base {
                            func.e2(Opcode::Mov, base, w);
                        }
                        func.free_to(base + 1);
                    }
                }
                AssignTarget::Pat(pattern) => {
                    if *op != AssignOp::Assign {
                        unreachable!("destructuring targets only permit simple assignment");
                    }
                    let w = func.freereg();
                    compile_expr(right, func, ctx); // 值@w
                    // Assignment expressions preserve the RHS value while the
                    // pattern consumes "a second copy": the pattern consumes
                    // r[freereg-1] per its contract, then the value is
                    // re-presented in r_w (栈机的 Dup 消失).
                    lower_pattern(pattern, PatternMode::PutValue, func, ctx);
                    func.produced(w);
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
                    // staging：[newTarget, superConstructor] 由 PrepareSuperCall
                    // 双写 [base, base+1]，args 于 [base+2..)。CallSuper 的
                    // b=base。无 this 槽——箭头内 super() 读词法 this 是 TDZ
                    //（构造器 this 由 BindThisValue 在 super() 内部建立）。
                    let base = func.freereg();
                    func.e1(Opcode::PrepareSuperCall, base); // [newTarget, superConstructor]
                    func.produced(base + 1);
                    if call
                        .args
                        .iter()
                        .any(|arg| matches!(arg, CallArg::Spread(_)))
                    {
                        compile_argument_list(&call.args, func, ctx); // list@base+2
                        func.e3(Opcode::CallSuperWithArgumentList, base, base, base + 2);
                        func.free_to(base + 1);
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
                                let w = func.freereg();
                                func.e1(Opcode::LdaUndefined, w);
                                func.produced(w);
                            }
                        }
                        count += 1;
                    }
                    func.e3(Opcode::CallSuper, base, base, count); // dst 覆写 staging 首槽
                    func.free_to(base + 1);
                }
                Expr::Member(m) => {
                    // 三条子路径统一约定：this@`this_reg`、callee@`callee_reg`
                    // == this_reg+1（连续，供 CallMethod staging 直用）。
                    let (this_reg, callee_reg) =
                        if has_optional_chain(transparent_callee(call.callee.as_ref())) {
                            // 链作 callee：链尾 [this@v-1, callee@v]。
                            compile_optional_chain_as_callee(
                                transparent_callee(call.callee.as_ref()),
                                func,
                                ctx,
                            );
                            let v = func.freereg() - 1; // callee 槽
                            (v - 1, v)
                        } else if matches!(m.object.as_ref(), Expr::Super(_)) {
                            // super.m(args)：专用序列——this@P（TDZ 序）、
                            // superbase@P+1、key@P+2、GetSuperProp dst=P+1 覆写
                            // superbase 作 callee，key 释放后 args 从 P+2 连续。
                            let base = func.freereg();
                            func.e1(Opcode::LdaThis, base);
                            func.produced(base);
                            let sb = base + 1;
                            func.e1(Opcode::LdaSuperBase, sb);
                            func.produced(sb);
                            let k = base + 2;
                            compile_super_key_reg(&m.property, k, func, ctx);
                            func.e4(Opcode::GetSuperProp, base + 1, sb, base, k); // callee 覆写 superbase
                            func.free_to(k); // args 区从 base+2 起
                            (base, base + 1)
                        } else {
                            let base = func.freereg();
                            compile_expr(&m.object, func, ctx); // this=obj@base
                            emit_member_read(base + 1, base, &m.property, m.span, func, ctx);
                            (base, base + 1)
                        };
                    if call
                        .args
                        .iter()
                        .any(|arg| matches!(arg, CallArg::Spread(_)))
                    {
                        compile_argument_list(&call.args, func, ctx); // list@callee_reg+1
                        let list = func.freereg() - 1;
                        func.e4(
                            Opcode::CallMethodWithArgumentList,
                            this_reg,
                            this_reg,
                            callee_reg,
                            list,
                        ); // dst=this 槽
                        func.free_to(this_reg + 1);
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
                            let w = func.freereg();
                            func.e1(Opcode::LdaUndefined, w);
                            func.produced(w);
                            count += 1;
                        }
                    }
                    // staging [this, callee, args...]：args 已从 callee_reg+1
                    // 连续落位。
                    // dst=this 槽（调用后 this 已死）：表达式值单槽占位，参数
                    // staging 连续性成立（方法调用作参数不再多占 callee 槽）。
                    func.e3(Opcode::CallMethod, this_reg, this_reg, count);
                    func.free_to(this_reg + 1);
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
            let w = func.freereg();
            func.e2(Opcode::LdaFunction, w, id as u16);
            func.produced(w);
        }
        Expr::Arrow(a) => {
            let body = match &a.body {
                js_syntax::ast::expr::ArrowBody::Block(stmts) => FunctionBody::Block(stmts),
                js_syntax::ast::expr::ArrowBody::Expr(e) => FunctionBody::Expr(e),
            };
            let id = compile_function_value(
                a.span, None, None, &a.params, body, true, a.is_async, false, func, ctx,
            );
            let w = func.freereg();
            func.e2(Opcode::LdaFunction, w, id as u16);
            func.produced(w);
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
        Expr::This { .. } => {
            let w = func.freereg();
            func.e1(Opcode::LdaThis, w);
            func.produced(w);
        }
        Expr::NewTarget(_) => {
            let w = func.freereg();
            func.e1(Opcode::LdaNewTarget, w);
            func.produced(w);
        }
        Expr::Yield { arg, delegate, .. } => {
            // 交出 r[b]，挂起；恢复值写回 r[a]（典型 a==b 原地）。
            let w = func.freereg();
            match arg {
                Some(e) => compile_expr(e, func, ctx), // 交出值@w
                None => {
                    func.e1(Opcode::LdaUndefined, w);
                    func.produced(w);
                }
            }
            func.e2(
                if *delegate {
                    Opcode::YieldStar
                } else {
                    Opcode::Yield
                },
                w,
                w,
            );
        }
        Expr::Await { arg, .. } => {
            let w = func.freereg();
            compile_expr(arg, func, ctx); // 被等待值@w
            func.e2(Opcode::Await, w, w); // fulfillment 覆写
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
            // carries the request INDEX (not the specifier) so two imports of
            // the same specifier with different attributes resolve to distinct
            // Module Records — the full ModuleRequest is the identity (TC39). A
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
            let base = func.freereg();
            compile_expr(source, func, ctx); // specifier@base
            let opts = base + 1;
            if let Some(o) = options.as_deref() {
                compile_expr(o, func, ctx);
            } else {
                func.e1(Opcode::LdaUndefined, opts);
                func.produced(opts);
            }
            let opcode = match phase {
                js_syntax::ImportPhase::Eval => Opcode::DynamicImport,
                js_syntax::ImportPhase::Source => Opcode::DynamicImportSource,
                js_syntax::ImportPhase::Defer => Opcode::DynamicImportDefer,
            };
            match opcode {
                Opcode::DynamicImportSource => {
                    func.e4(opcode, base, base, 0, request_index)
                }
                _ => func.e4(opcode, base, base, opts, request_index),
            }
            // promise 落 a=base 呈现（消费方取 freereg()-1 = base）。漏标
            // 会使值槽停在 opts（undefined），`const p = import(...)` 的 p
            // 变 undefined（dynamic-import 128 fail 的根因）。
            func.produced(base);
            func.free_to(base + 1);
        }
        Expr::ImportMeta(_) => {
            let w = func.freereg();
            func.e1(Opcode::GetImportMeta, w);
            func.produced(w);
        }
        Expr::Regex { pattern, flags, .. } => {
            // Length-prefix the exact UTF-16 payload: a sentinel cannot
            // represent arbitrary RegExp source because U+0000 (and lone
            // surrogates) are valid pattern code units.
            let w = func.freereg();
            let mut combined = format!("{}:", pattern.len())
                .encode_utf16()
                .collect::<Vec<_>>();
            combined.extend_from_slice(pattern.code_units());
            combined.extend(flags.encode_utf16());
            let idx = ctx
                .constants
                .intern_str(js_syntax::Utf16String::from_code_units(combined));
            func.e2(Opcode::NewRegex, w, idx);
            func.produced(w);
        }
        _ => {
            ctx.errors.push(Diagnostic::error(
                expr.span(),
                "this expression kind is not supported yet",
            ));
            let w = func.freereg();
            func.e1(Opcode::LdaUndefined, w);
            func.produced(w);
        }
    }
    func.annotate_since(start_pc, expr.span());
}

/// `r[dst] ← r[obj][prop]`。静态 `.name` 走 GetNamedProp 融合（key 直取
/// 常量池，无 LdaConst）。dst 覆写 obj 槽或独立 callee 槽均可。
pub(crate) fn emit_member_read(
    dst: u16,
    obj: u16,
    prop: &MemberProp,
    span: js_syntax::Span,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    func.produced(dst); // 值落位（high_water 收敛 register_count）
    match prop {
        MemberProp::Private(name) => {
            let private = ctx.private_name_constant(name, span);
            func.e3(Opcode::GetPrivate, dst, obj, private);
        }
        MemberProp::Ident(name) => {
            let k = ctx.constants.intern_str(name);
            func.e3(Opcode::GetNamedProp, dst, obj, k);
        }
        MemberProp::Computed(e) => {
            let k = func.freereg();
            compile_expr(e, func, ctx); // key@k
            func.e3(Opcode::GetProp, dst, obj, k);
            func.free_to(k);
        }
    }
}

/// super 成员的 key 物化到指定寄存器 `k`（computed 求值 / 静态名常量）。
/// 发射于 superbase 之后、GetSuperProp 之前；key 转换由 GetSuperProp 写回。
fn compile_super_key_reg(
    prop: &MemberProp,
    k: u16,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    match prop {
        MemberProp::Ident(name) | MemberProp::Private(name) => {
            let idx = ctx.constants.intern_str(name);
            func.e2(Opcode::LdaConst, k, idx);
            func.produced(k);
        }
        MemberProp::Computed(e) => {
            debug_assert_eq!(func.freereg(), k);
            compile_expr(e, func, ctx); // key@k
        }
    }
}

/// Compile a non-property CallExpression. Kept outside `compile_expr` so the
/// latter's recursive stack frame does not retain all call-lowering locals at
/// every expression depth (deep class/initializer trees otherwise approach the
/// default Rust test-thread stack limit).
pub(crate) fn compile_value_call(call: &CallExpr, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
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
    let base = func.freereg();
    if let Some(name) = dynamic_name {
        let k = ctx.constants.intern_str(name);
        // GetNameForCall 双写 [this, callee] = [base, base+1]。
        func.e2(Opcode::GetNameForCall, base, k);
        func.produced(base + 1);
    } else {
        compile_expr(&call.callee, func, ctx); // callee@base
    }

    if call
        .args
        .iter()
        .any(|arg| matches!(arg, CallArg::Spread(_)))
    {
        compile_argument_list(&call.args, func, ctx); // list@base+1（或 base+2）
        let list = func.freereg() - 1;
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
        if matches!(
            opcode,
            Opcode::CallDirectEval | Opcode::CallDirectEvalWithArgumentList
        ) {
            record_direct_eval_environment(func, ctx);
        }
        match opcode {
            // [this, callee] 连续于 [base, base+1]，list@base+2；dst=this 槽。
            Opcode::CallMethodWithArgumentList => {
                func.e4(opcode, base, base, base + 1, list)
            }
            _ => func.e3(opcode, base, base, list), // callee@base，list@base+1
        }
        // dst=base 单槽占位——表达式值契约复位（数组元素/参数 staging 连续）。
        func.free_to(base + 1);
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
                let w = func.freereg();
                func.e1(Opcode::LdaUndefined, w);
                func.produced(w);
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
    func.e3(opcode, base, base, count); // dst 覆写 callee 槽
    func.free_to(base + 1);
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

/// 可选链节点的产出形态：值@`value_reg`，且若为 Member 形态，`this` 在
/// `value_reg - 1`（连续 [this, callee]，供 CallMethod staging 直用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChainTail {
    /// 链结果（或外层调用的 callee）所在寄存器。
    pub value_reg: u16,
}

pub(crate) fn compile_optional_chain(expression: &Expr, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    compile_optional_chain_with_reference(expression, func, ctx, false);
}

pub(crate) fn compile_optional_chain_as_callee(
    expression: &Expr,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    compile_optional_chain_with_reference(expression, func, ctx, true);
}

/// 链布局：链头值@`base`（由链头表达式产出），此后每一步：
/// - Member：optional 检查读当前值槽 `v`（JumpIfNullish 占位）；属性值产
///   `v+1`（obj=v，保留 v 作 this）——`[this, callee]` 连续。
/// - Call：optional 检查读 callee 槽；args 从 callee+1 连续；
///   `CallMethod dst=v+1`（结果覆写 callee槽，this 留死值）。
/// 尾归一：结果槽 = 尾节点的 value_reg；短路路径在该槽 LdaUndefined
/// （值用）；preserve_reference（作外层 callee）时 Member 尾天然
/// [this, value]，Call 尾在 this 槽覆写 undefined。
pub(crate) fn compile_optional_chain_with_reference(
    expression: &Expr,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
    preserve_reference: bool,
) {
    let base = func.freereg();
    let mut nullish_jumps: Vec<u16> = Vec::new();
    let tail = compile_optional_chain_node(expression, func, ctx, &mut nullish_jumps, base);
    let v = tail.value_reg;
    let completed = emit_placeholder(func, Opcode::Jump);
    let mut nullish_exit_jumps: Vec<u16> = Vec::new();
    for jump in nullish_jumps {
        patch(func, jump, func.here());
        // 短路：?. 之后的链整体放弃，结果槽置 undefined。
        if preserve_reference {
            // this 槽（Call 尾的死 this / Member 尾的真实 this —— 均覆写
            // undefined；短路后调用 undefined() 抛 TypeError，this 无所谓）。
            func.e1(Opcode::LdaUndefined, v - 1);
        }
        func.e1(Opcode::LdaUndefined, v);
        func.produced(v);
        if preserve_reference {
            func.produced(v - 1);
        }
        let exit = emit_placeholder(func, Opcode::Jump);
        nullish_exit_jumps.push(exit);
    }
    let end = func.here();
    patch(func, completed, end);
    for exit in nullish_exit_jumps {
        patch(func, exit, end);
    }
    // 值用：结果归位到链头槽 base（梯子中间步只存在于求值期间）。调用参
    // 数 staging 假定 args 连续 [base+1..)，梯子形（每步 v+1）会让参数值
    // 漂移到 staging 区之外——`print(11, obj?.arr?.[i])` 的第二参拿到链
    // 中间值的根因。preserve_reference（作外层 callee 的 [this, callee]
    // 形态）不归位。
    if preserve_reference {
        func.free_to(v + 1);
    } else {
        if v != base {
            func.e2(Opcode::Mov, base, v);
        }
        func.free_to(base + 1);
    }
}

pub(crate) fn compile_optional_chain_node(
    expression: &Expr,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
    nullish_jumps: &mut Vec<u16>,
    base: u16,
) -> ChainTail {
    match expression {
        Expr::Member(member) => {
            if matches!(member.object.as_ref(), Expr::Super(_)) {
                // super.m?.…：super 读序列产 [this=receiver@v, method@v+1]。
                let v = base;
                func.e1(Opcode::LdaThis, v);
                func.produced(v);
                let sb = v + 1;
                func.e1(Opcode::LdaSuperBase, sb);
                func.produced(sb);
                let k = v + 2;
                compile_super_key_reg(&member.property, k, func, ctx);
                func.e4(Opcode::GetSuperProp, v + 1, sb, v, k); // method@v+1
                func.free_to(v + 2); // key 释放；[this, callee] 连续
                return ChainTail { value_reg: v + 1 };
            }

            // 链头（非链内递归）落到 base；链内上一步的值在递归返回的槽。
            let v = if has_optional_chain(member.object.as_ref()) {
                compile_optional_chain_node(member.object.as_ref(), func, ctx, nullish_jumps, base)
                    .value_reg
            } else {
                compile_expr(member.object.as_ref(), func, ctx); // 值@base
                base
            };
            if member.optional {
                nullish_jumps.push(emit_jump_placeholder(func, Opcode::JumpIfNullish, v));
            }
            // 属性值产 v+1（保留 v 作 this / 死值）。
            func.produced(v + 1);
            match &member.property {
                MemberProp::Private(name) => {
                    let private = ctx.private_name_constant(name, member.span);
                    func.e3(Opcode::GetPrivate, v + 1, v, private);
                }
                MemberProp::Ident(name) => {
                    let k = ctx.constants.intern_str(name);
                    func.e3(Opcode::GetNamedProp, v + 1, v, k);
                }
                MemberProp::Computed(e) => {
                    let k = func.freereg(); // v+2
                    compile_expr(e, func, ctx);
                    func.e3(Opcode::GetProp, v + 1, v, k);
                    func.free_to(k);
                }
            }
            ChainTail { value_reg: v + 1 }
        }
        Expr::Call(call) => {
            // 链上的 Call 节点：callee 经 compile_optional_chain_node 的
            // Member 分支产 [this@callee_reg-1, callee@callee_reg]；非
            // Member 的链尾/纯值 callee@callee_reg（无 this）。
            let (callee_reg, method_form) = match transparent_callee(call.callee.as_ref()) {
                Expr::Member(_) => {
                    // has_optional_chain 与否都走 node（Member 分支产 Reference
                    // 形态）。传剥掉 Paren 的 callee——node 无 Paren 分支，
                    // 传 Paren 会落兜底 compile_expr（dst 覆写 obj 槽），
                    // [this, callee] 形态丢失（`(a.b)?.()` 的 this 槽被邻
                    // 居表达式占用的根因）。
                    let t = compile_optional_chain_node(
                        transparent_callee(call.callee.as_ref()),
                        func,
                        ctx,
                        nullish_jumps,
                        base,
                    );
                    (t.value_reg, true)
                }
                _ if has_optional_chain(call.callee.as_ref()) => {
                    let t = compile_optional_chain_node(
                        transparent_callee(call.callee.as_ref()),
                        func,
                        ctx,
                        nullish_jumps,
                        base,
                    );
                    (t.value_reg, false)
                }
                _ => {
                    compile_expr(call.callee.as_ref(), func, ctx); // 值@base
                    (base, false)
                }
            };

            if call.optional {
                nullish_jumps.push(emit_jump_placeholder(func, Opcode::JumpIfNullish, callee_reg));
            }

            let spread = call
                .args
                .iter()
                .any(|argument| matches!(argument, CallArg::Spread(_)));
            if spread {
                compile_argument_list(&call.args, func, ctx); // list@freereg-1
                let list = func.freereg() - 1;
                let opcode = if method_form {
                    Opcode::CallMethodWithArgumentList
                } else if !call.optional
                    && matches!(call.callee.as_ref(), Expr::Ident { name, .. } if name == "eval")
                {
                    record_direct_eval_environment(func, ctx);
                    Opcode::CallDirectEvalWithArgumentList
                } else {
                    Opcode::CallWithArgumentList
                };
                match opcode {
                    // [this@callee_reg-1, callee@callee_reg] 连续；dst 覆写
                    // this 槽（值单槽占位）。
                    Opcode::CallMethodWithArgumentList => func.e4(
                        opcode,
                        callee_reg - 1,
                        callee_reg - 1,
                        callee_reg,
                        list,
                    ),
                    _ => func.e3(opcode, callee_reg, callee_reg, list),
                }
                func.free_to(callee_reg);
                return ChainTail {
                    value_reg: match opcode {
                        Opcode::CallMethodWithArgumentList => callee_reg - 1,
                        _ => callee_reg,
                    },
                };
            }
            let argc = call.args.len() as u16;
            for argument in &call.args {
                match argument {
                    CallArg::Expr(expression) => compile_expr(expression, func, ctx),
                    CallArg::Spread(_) => unreachable!("spread was handled above"),
                }
            }
            let opcode = if method_form {
                Opcode::CallMethod
            } else if !call.optional
                && matches!(call.callee.as_ref(), Expr::Ident { name, .. } if name == "eval")
            {
                record_direct_eval_environment(func, ctx);
                Opcode::CallDirectEval
            } else {
                Opcode::Call
            };
            match opcode {
                // staging [this, callee, args...]：this=callee_reg-1；dst 覆写
                // this 槽（值单槽占位——Member 尾的值槽协议对齐为 v+1，Call
                // 尾为 v，见 ChainTail 注释）。
                Opcode::CallMethod | Opcode::CallDirectEval => {
                    func.e3(opcode, callee_reg - 1, callee_reg - 1, argc);
                }
                _ => func.e3(opcode, callee_reg, callee_reg, argc),
            }
            func.free_to(callee_reg);
            ChainTail {
                value_reg: match opcode {
                    Opcode::CallMethod | Opcode::CallDirectEval => callee_reg - 1,
                    _ => callee_reg,
                },
            }
        }
        _ => {
            compile_expr(expression, func, ctx); // 值@base
            ChainTail { value_reg: base }
        }
    }
}

/// Compile the specification's NamedEvaluation operation. The transparent
/// parenthesis recursion is significant for `export default (function() {})`.

/// ECMA-262 IsAnonymousFunctionDefinition：剥掉纯 Paren 后是匿名函数/
/// 箭头/类表达式（NamedEvaluation 会取名）。`(0, function(){})` 这类
/// 逗号序列不是——对象属性对其**不**应用 SetFunctionName（fn-name-cover）。
pub(crate) fn is_anonymous_function_definition(expr: &Expr) -> bool {
    match expr {
        Expr::Paren { expr, .. } => is_anonymous_function_definition(expr),
        Expr::Function(f) => f.name.is_none(),
        Expr::Arrow(_) => true,
        Expr::Class(c) => c.name.is_none(),
        _ => false,
    }
}

pub(crate) fn compile_named_evaluation(
    expr: &Expr,
    inferred_name: &str,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    match expr {
        Expr::Paren { expr, .. } => compile_named_evaluation(expr, inferred_name, func, ctx),
        Expr::Function(function) if function.name.is_none() => {
            // compile_function_value 已把 inferred_name 传给函数的 name。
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
            let w = func.freereg();
            func.e2(Opcode::LdaFunction, w, id as u16);
            func.produced(w);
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
            let w = func.freereg();
            func.e2(Opcode::LdaFunction, w, id as u16);
            func.produced(w);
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
pub(crate) fn compile_typeof(arg: &Expr, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    if let Expr::Paren { expr, .. } = arg {
        compile_typeof(expr, func, ctx);
        return;
    }
    if let Expr::Ident { name, .. } = arg {
        let reference = ctx.resolve_var(name);
        if ctx.uses_dynamic_name(&reference) {
            let w = func.freereg();
            let k = ctx.constants.intern_str(name);
            func.e2(Opcode::TypeofName, w, k);
            func.produced(w);
            return;
        }
        if name != "undefined" && matches!(reference, VarRef::Global) {
            let w = func.freereg();
            let k = ctx.constants.intern_str(name);
            func.e2(Opcode::TypeofGlobal, w, k);
            func.produced(w);
            return;
        }
    }
    let w = func.freereg();
    compile_expr(arg, func, ctx);
    func.e2(Opcode::Typeof, w, w); // 覆写
}

pub(crate) fn compile_lit(lit: &Lit, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    let w = func.freereg();
    match lit {
        Lit::Null(_) => {
            func.e1(Opcode::LdaNull, w);
            func.produced(w);
        }
        Lit::Boolean(_, b) => {
            func.e1(
                if *b {
                    Opcode::LdaTrue
                } else {
                    Opcode::LdaFalse
                },
                w,
            );
            func.produced(w);
        }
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
            func.e2(Opcode::LdaConst, w, idx);
            func.produced(w);
        }
        Lit::String(_, s, _, _) => {
            let idx = ctx.constants.intern_str(s);
            func.e2(Opcode::LdaConst, w, idx);
            func.produced(w);
        }
        Lit::BigInt(_, raw) => {
            let idx = ctx.constants.intern_bigint(raw);
            func.e2(Opcode::LdaConst, w, idx);
            func.produced(w);
        }
        Lit::TemplateString { cooked, raw, .. } => {
            let value = cooked.as_ref().unwrap_or(raw);
            let idx = ctx.constants.intern_str(value);
            func.e2(Opcode::LdaConst, w, idx);
            func.produced(w);
        }
        Lit::Regex { span, .. } => {
            ctx.errors.push(Diagnostic::error(
                *span,
                "this literal kind is not supported yet",
            ));
            func.e1(Opcode::LdaUndefined, w);
            func.produced(w);
        }
    }
}

pub(crate) fn compile_tagged_template(
    tag: &Expr,
    template: &Expr,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    // staging：方法形式 [this@base, callee@base+1, template_obj, ...exprs]。
    let method_call = match tag {
        Expr::Member(member) if matches!(member.object.as_ref(), Expr::Super(_)) => {
            let base = func.freereg();
            func.e1(Opcode::LdaThis, base);
            func.produced(base);
            let sb = base + 1;
            func.e1(Opcode::LdaSuperBase, sb);
            func.produced(sb);
            let k = base + 2;
            compile_super_key_reg(&member.property, k, func, ctx);
            func.e4(Opcode::GetSuperProp, base + 1, sb, base, k); // callee@base+1
            func.free_to(k); // args 区从 base+2
            true
        }
        Expr::Member(member) => {
            let base = func.freereg();
            compile_expr(&member.object, func, ctx); // this@base
            emit_member_read(base + 1, base, &member.property, member.span, func, ctx);
            true
        }
        _ => {
            compile_expr(tag, func, ctx); // callee@freereg-1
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
            let w = func.freereg();
            func.e1(Opcode::LdaUndefined, w);
            func.produced(w);
            return;
        }
    };
    let site = func.template_sites.len() as u16;
    func.template_sites
        .push(crate::module::TemplateSite { cooked, raw });
    let w = func.freereg();
    func.e2(Opcode::GetTemplateObject, w, site);
    func.produced(w);
    for expression in expressions {
        compile_expr(expression, func, ctx);
    }
    let argc = expressions.len() as u16 + 1;
    if method_call {
        // staging [this, callee, template_obj, ...exprs]：callee@w-1、this@w-2。
        func.e3(Opcode::CallMethod, w - 2, w - 2, argc); // dst=this 槽
        func.free_to(w - 2 + 1); // 值@w-2 单槽占位
    } else {
        // callee@w-1；args（template_obj 起）已从 w 连续落位。
        func.e3(Opcode::Call, w - 1, w - 1, argc); // dst 覆写 callee
        func.free_to(w);
    }
}

pub(crate) fn compile_argument_list(
    arguments: &[CallArg],
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    // 参数数组@freereg（保留为产出值）；元素/迭代器瞬态于其上。
    let arr = func.freereg();
    func.e3(Opcode::NewArray, arr, arr, 0);
    func.produced(arr);
    for argument in arguments {
        match argument {
            CallArg::Expr(expression) => {
                let w = func.freereg();
                compile_expr(expression, func, ctx); // v@w
                func.e2(Opcode::ArrayPush, arr, w);
                func.free_to(w);
            }
            CallArg::Spread(expression) => {
                // Spread consumes an iterable via the iterator protocol. We
                // append each value to the argument array; on completion the
                // iterator is exhausted (IterStep returned false), so no extra
                // close is needed on the normal path. iter/step 钉住。
                let iter = func.freereg();
                compile_expr(expression, func, ctx);
                func.e2(Opcode::GetIterator, iter, iter); // 覆写
                let step = func.reserve(1);
                let next = func.here();
                func.e2(Opcode::IterStep, step, iter); // result|false@step
                let completed = emit_jump_placeholder(func, Opcode::JumpIfFalse, step);
                func.e3(Opcode::IterValue, step, iter, step); // value 覆写
                func.e2(Opcode::ArrayPush, arr, step);
                emit_jump(func, Opcode::Jump, next);
                patch(func, completed, func.here());
                func.free_to(iter);
            }
        }
    }
}

/// Emit the opcode(s) for a binary operator. Negated comparisons are lowered as
/// the positive comparison followed by a logical `!`. 结果覆写 `dst` 槽
/// （lhs 位置），freereg 收敛到 dst+1。
pub(crate) fn emit_binop(op: BinOp, dst: u16, func: &mut FuncEmitter) {
    use BinOp::*;
    let rhs = dst + 1;
    match op {
        Add => func.e3(Opcode::Add, dst, dst, rhs),
        Sub => func.e3(Opcode::Sub, dst, dst, rhs),
        Mul => func.e3(Opcode::Mul, dst, dst, rhs),
        Div => func.e3(Opcode::Div, dst, dst, rhs),
        Mod => func.e3(Opcode::Mod, dst, dst, rhs),
        Exp => func.e3(Opcode::Exp, dst, dst, rhs),
        Eq => func.e3(Opcode::Eq, dst, dst, rhs),
        NotEq => {
            func.e3(Opcode::Eq, dst, dst, rhs);
            func.e2(Opcode::Not, dst, dst);
        }
        StrictEq => func.e3(Opcode::StrictEq, dst, dst, rhs),
        StrictNotEq => {
            func.e3(Opcode::StrictEq, dst, dst, rhs);
            func.e2(Opcode::Not, dst, dst);
        }
        Lt => func.e3(Opcode::Lt, dst, dst, rhs),
        Le => func.e3(Opcode::Le, dst, dst, rhs),
        Gt => func.e3(Opcode::Gt, dst, dst, rhs),
        Ge => func.e3(Opcode::Ge, dst, dst, rhs),
        BitAnd => func.e3(Opcode::BitAnd, dst, dst, rhs),
        BitOr => func.e3(Opcode::BitOr, dst, dst, rhs),
        BitXor => func.e3(Opcode::BitXor, dst, dst, rhs),
        Shl => func.e3(Opcode::Shl, dst, dst, rhs),
        Shr => func.e3(Opcode::Shr, dst, dst, rhs),
        Ushr => func.e3(Opcode::Ushr, dst, dst, rhs),
        Instanceof => func.e3(Opcode::Instanceof, dst, dst, rhs),
        // In 专有形态：a ← r[c](key) in r[b](obj)——与统一二元序相反。
        In => func.e3(Opcode::In, dst, rhs, dst),
        // These normally arrive as `Expr::Logical` and are lowered with
        // control flow (LogicalAnd/LogicalOr died with the stack machine).
        // Nop keeps malformed AST input from silently acquiring arithmetic
        // semantics; the rhs slot stays as the expression value.
        And | Or => func.e0(Opcode::Nop),
        NullishCoal => func.e3(Opcode::NullishCoal, dst, dst, rhs),
    }
    func.free_to(dst + 1);
}

/// Lower `delete` according to the kind of Reference produced by its operand.
/// A property reference needs both base and key; an environment binding is not
/// configurable; an unresolvable/global reference is handled without first
/// performing `GetValue`, and a non-reference expression evaluates only for
/// side effects before producing `true`.
pub(crate) fn compile_delete(arg: &Expr, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    let w = func.freereg();
    match arg {
        // Parentheses preserve the Reference produced by their operand. In
        // particular, `delete (missing)` must not perform GetValue first and
        // turn an unresolvable sloppy reference into a ReferenceError.
        Expr::Paren { expr, .. } => compile_delete(expr, func, ctx),
        Expr::Member(member) => {
            if matches!(member.object.as_ref(), Expr::Super(_)) {
                // super[key] delete：求值后拒绝（TypeError）。
                // receiver 先读（TDZ 序），superbase/key 随后。
                func.e1(Opcode::LdaThis, w);
                func.produced(w);
                let sb = w + 1;
                func.e1(Opcode::LdaSuperBase, sb);
                func.produced(sb);
                let k = w + 2;
                compile_super_key_reg(&member.property, k, func, ctx);
                func.e3(Opcode::DeleteSuperProp, sb, w, k); // a=base,b=receiver,c=key
                func.free_to(sb);
            } else {
                compile_expr(&member.object, func, ctx); // obj@w
                match &member.property {
                    MemberProp::Ident(name) => {
                        // 静态名融合：a=dst（覆写 obj）, b=obj, c=const。
                        let k = ctx.constants.intern_str(name);
                        let op = if ctx.current_strict() {
                            Opcode::DeleteNamedPropStrict
                        } else {
                            Opcode::DeleteNamedProp
                        };
                        func.e3(op, w, w, k);
                    }
                    prop => {
                        let k = func.freereg();
                        compile_member_key_push(prop, func, ctx); // key@k
                        let op = if ctx.current_strict() {
                            Opcode::DeletePropStrict
                        } else {
                            Opcode::DeleteProp
                        };
                        func.e3(op, w, w, k);
                        func.free_to(k);
                    }
                }
            }
        }
        Expr::Ident { name, .. } => match ctx.resolve_var(name) {
            _ if ctx.var_target_is_eval_outer() && ctx.eval_outer_var_names.contains(name) => {
                let k = ctx.constants.intern_str(name);
                func.e2(Opcode::DeleteGlobal, w, k);
                func.produced(w);
            }
            reference if ctx.uses_dynamic_name(&reference) => {
                let k = ctx.constants.intern_str(name);
                func.e2(Opcode::DeleteName, w, k);
                func.produced(w);
            }
            VarRef::Local { .. } | VarRef::Upvalue(_) | VarRef::GlobalLexical => {
                func.e1(Opcode::LdaFalse, w);
                func.produced(w);
            }
            VarRef::Global => {
                let k = ctx.constants.intern_str(name);
                func.e2(Opcode::DeleteGlobal, w, k);
                func.produced(w);
            }
        },
        _ => {
            compile_expr(arg, func, ctx); // 求副作用
            func.free_to(w);
            func.e1(Opcode::LdaTrue, w);
            func.produced(w);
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

/// Evaluate the Reference part of a destructuring/assignment leaf without
/// fetching or writing its value. This implements the ordering required by
/// Keyed/IteratorDestructuringAssignmentEvaluation.
///
/// 寄存器契约：object/key/base 钉住在 prepare 点的 [freereg..) 区（跨 RHS
/// 副作用存活），调用方负责在值消费完后释放（语句边界 free_to 或 discard
/// 形态的显式复位）。
pub(crate) fn prepare_assignment_target(
    pat: &Pat,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) -> Option<PreparedAssignmentTarget> {
    match pat {
        Pat::Ident { name, .. } => Some(prepare_identifier_target(name, func, ctx)),
        Pat::Assignment { left, .. } | Pat::Rest { arg: left, .. } => {
            prepare_assignment_target(left, func, ctx)
        }
        Pat::Member(member) => {
            if matches!(member.object.as_ref(), Expr::Super(_)) {
                // SuperProperty evaluation obtains actualThis before the key
                // expression. In a derived constructor this is the TDZ check:
                // a missing `super()` throws before any key side effect.
                // 布局：receiver@P, key@P+1, superbase@P+2（求值序 this →
                // key → base；SetSuperProp 四独立槽，无连续性要求）。
                let receiver = func.freereg();
                func.e1(Opcode::LdaThis, receiver);
                func.produced(receiver);
                let key = func.freereg();
                compile_member_key_push(&member.property, func, ctx); // raw key
                // MakeSuperPropertyReference calls GetSuperBase after the key
                // expression, but GetValue/PutValue call ToPropertyKey later.
                // Snapshot the base at precisely that boundary.
                let base = func.freereg();
                func.e1(Opcode::LdaSuperBase, base);
                func.produced(base);
                return Some(PreparedAssignmentTarget::Super {
                    base,
                    receiver,
                    key,
                });
            }
            let object = func.freereg();
            compile_expr(&member.object, func, ctx); // obj@object
            if let MemberProp::Private(name) = &member.property {
                let private_name = ctx.private_name_constant(name, member.span);
                Some(PreparedAssignmentTarget::Private {
                    object,
                    private_name,
                })
            } else {
                let key = func.freereg();
                compile_member_key_push(&member.property, func, ctx); // raw key@key
                Some(PreparedAssignmentTarget::Property {
                    object,
                    key,
                    converted: None,
                })
            }
        }
        Pat::Array { .. } | Pat::Object { .. } => None,
    }
}

/// 把 prepared Reference 的值写入目标。值在 `r[freereg-1]`，**读不消耗**
/// （赋值表达式的值就是它）。prepared 钉住区不在此释放（调用方管理）。
pub(crate) fn put_prepared_assignment(
    target: PreparedAssignmentTarget,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    let w = func.freereg() - 1;
    match target {
        PreparedAssignmentTarget::Ident(name) => {
            // store_ident 读 r[freereg-1] 契约一致。
            store_ident(&name, func, ctx);
        }
        PreparedAssignmentTarget::DynamicIdent { reference } => {
            func.e2(Opcode::PutNameRef, reference, w);
        }
        PreparedAssignmentTarget::Private {
            object,
            private_name,
        } => {
            func.e3(Opcode::SetPrivate, object, private_name, w);
        }
        PreparedAssignmentTarget::Property {
            object,
            key,
            converted,
        } => {
            // `SetProp` null-checks the base and ToPropertyKeys the key. For a
            // destructuring/assignment put the key register holds the RAW
            // property-key expression value, so this is the point at which the
            // user conversion runs (PutValue timing). For a compound put the
            // key was already converted by the preceding `GetMemberRef`
            // (ToPropertyKey is idempotent on a String/Symbol, so the user
            // conversion still runs exactly once).
            let op = if ctx.current_strict() {
                Opcode::SetPropStrict
            } else {
                Opcode::SetProp
            };
            match converted {
                Some(ref_id) => {
                    // 物化转换后 key 到临时槽再 SetProp。
                    let k = func.freereg();
                    func.e2(Opcode::LdaRefKey, k, ref_id);
                    func.produced(k);
                    func.e3(op, object, k, w);
                    func.free_to(k);
                }
                None => func.e3(op, object, key, w),
            }
        }
        PreparedAssignmentTarget::Super {
            base,
            receiver,
            key,
        } => {
            func.e4(Opcode::SetSuperProp, base, receiver, key, w);
        }
    }
}

pub(crate) fn prepare_assign_target(
    target: &AssignTarget,
    func: &mut FuncEmitter,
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

/// 读取 prepared Reference 的当前值 → `r[freereg]`（produced）。复合赋值的
/// key 转换在此发生（PrepareMemberRef + GetMemberRef，RHS 之前 —— §13.15.3
/// EvaluatePropertyAccessWithExpressionKey），转换后 key 存 ref 条目并记进
/// target（put 用 LdaRefKey 物化，用户转换恰一次跨 get+set）。
pub(crate) fn load_prepared_assignment(
    target: &mut PreparedAssignmentTarget,
    func: &mut FuncEmitter,
    _ctx: &mut CompilerCtx,
) {
    let w = func.freereg();
    match target {
        PreparedAssignmentTarget::Ident(name) => load_ident(name, func, _ctx),
        PreparedAssignmentTarget::DynamicIdent { reference } => {
            func.e2(Opcode::GetNameRef, w, *reference);
            func.produced(w);
        }
        PreparedAssignmentTarget::Private {
            object,
            private_name,
        } => {
            func.e3(Opcode::GetPrivate, w, *object, *private_name);
            func.produced(w);
        }
        PreparedAssignmentTarget::Property {
            object,
            key,
            converted,
        } => {
            let ref_id = func.alloc_ref();
            func.e2(Opcode::PrepareMemberRef, ref_id, *key); // 转换恰一次
            func.e3(Opcode::GetMemberRef, w, *object, ref_id); // null 检查 + Get
            func.produced(w);
            *converted = Some(ref_id);
        }
        PreparedAssignmentTarget::Super {
            base,
            receiver,
            key,
        } => {
            func.e4(Opcode::GetSuperProp, w, *base, *receiver, *key); // key 转换写回
            func.produced(w);
        }
    }
}

pub(crate) fn prepare_identifier_target(
    name: &str,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) -> PreparedAssignmentTarget {
    let resolved = ctx.resolve_var(name);
    // A statically-known local/upvalue/global-lexical already encodes a stable
    // declarative Reference in its bytecode operand. Runtime retention is only
    // needed when an object/dynamic Environment Record participates, or for a
    // Global Object Record whose property can disappear between GetValue and
    // PutValue. Name refs live in the function-scoped ref table (ref_id 空间
    // 与寄存器/局部槽分离)，不占寄存器。
    if !ctx.uses_dynamic_name(&resolved)
        && (!matches!(resolved, VarRef::Global) || ctx.is_declared_global_object_binding(name))
    {
        return PreparedAssignmentTarget::Ident(name.to_string());
    }
    let ref_id = func.alloc_ref();
    let k = ctx.constants.intern_str(name);
    func.e2(
        if ctx.current_strict() {
            Opcode::PrepareNameRefStrict
        } else {
            Opcode::PrepareNameRef
        },
        ref_id,
        k,
    );
    PreparedAssignmentTarget::DynamicIdent { reference: ref_id }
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

/// `&&=`/`||=`/`??=`：lhs@w 载入 → 短路检查（读 w）→ rhs 覆写 w → put。
/// 短路路径的值 = lhs（留在 w）。
pub(crate) fn compile_logical_assignment(
    op: AssignOp,
    left: &AssignTarget,
    right: &Expr,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    let entry = func.freereg();
    let Some(mut target) = prepare_assign_target(left, func, ctx) else {
        ctx.errors.push(Diagnostic::error(
            right.span(),
            "logical assignment requires a simple assignment target",
        ));
        let w = func.freereg();
        func.e1(Opcode::LdaUndefined, w);
        func.produced(w);
        return;
    };
    load_prepared_assignment(&mut target, func, ctx); // lhs@w
    let w = func.freereg() - 1;

    let short_circuit = match op {
        AssignOp::And => Some(emit_jump_placeholder(func, Opcode::JumpIfFalse, w)),
        AssignOp::Or => Some(emit_jump_placeholder(func, Opcode::JumpIfTrue, w)),
        AssignOp::Nullish => None,
        _ => unreachable!("non-logical assignment passed to logical lowering"),
    };
    let nullish_rhs = if op == AssignOp::Nullish {
        Some(emit_jump_placeholder(func, Opcode::JumpIfNullish, w))
    } else {
        None
    };
    let non_nullish_end = nullish_rhs.map(|_| emit_placeholder(func, Opcode::Jump));
    let rhs_start = func.here();
    if let Some(jump) = nullish_rhs {
        patch(func, jump, rhs_start);
    }
    func.free_to(w); // rhs 覆写 w
    if let Some(name) = assignment_target_name(left) {
        compile_named_evaluation(right, &name, func, ctx);
    } else {
        compile_expr(right, func, ctx);
    }
    put_prepared_assignment(target, func, ctx); // 值@freereg-1=w
    let end = func.here();
    if let Some(jump) = short_circuit {
        patch(func, jump, end);
    }
    if let Some(jump) = non_nullish_end {
        patch(func, jump, end);
    }
    // member 目标的值槽（w）漂到 prepare 钉住区之上——Mov 归位到语句入口
    // base（与普通赋值同款；调用参数 staging 期望值落 base，不归位则
    // Call 拿到 prepare 的 obj 槽）。ident 目标 w == base 天然成立。
    if w != entry {
        func.e2(Opcode::Mov, entry, w);
        func.free_to(entry + 1);
    }
}

/// 产出 member 属性 key 到 `r[freereg]`（computed 求值 / 静态名常量）。
pub(crate) fn compile_member_key_push(prop: &MemberProp, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    let w = func.freereg();
    match prop {
        MemberProp::Ident(n) | MemberProp::Private(n) => {
            let idx = ctx.constants.intern_str(n);
            func.e2(Opcode::LdaConst, w, idx);
            func.produced(w);
        }
        MemberProp::Computed(e) => compile_expr(e, func, ctx),
    }
}

/// 产出对象字面量属性 key（string/number 常量或 computed 求值）到
/// `r[freereg]`。
pub(crate) fn compile_prop_key_push(
    key: &js_syntax::ast::pat::PropKey,
    computed: bool,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    use js_syntax::ast::pat::PropKey;
    let w = func.freereg();
    match key {
        PropKey::Ident(n) | PropKey::String(n) | PropKey::Private(n) => {
            let idx = ctx.constants.intern_str(n);
            func.e2(Opcode::LdaConst, w, idx);
            func.produced(w);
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
            func.e2(Opcode::LdaConst, w, idx);
            func.produced(w);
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

/// `++`/`--`。值契约：表达式结果@r_w（prefix=新值、postfix=旧值）；
/// postfix 的新值在 w+1（put 存新值）。
pub(crate) fn compile_update(
    op: UpdateOp,
    prefix: bool,
    arg: &Expr,
    func: &mut FuncEmitter,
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
    // Annex B web-compat (`f()++` / `++f()`): evaluate the call, then throw
    // ReferenceError (the ToNumeric/store never happens).
    if expr_is_call_target(arg) {
        let w = func.freereg();
        compile_expr(arg, func, ctx); // callee 已运行（副作用）
        func.e1(Opcode::ThrowCallTarget, w);
        func.free_to(w);
        return;
    }
    match arg {
        Expr::Paren { expr, .. } => compile_update(op, prefix, expr, func, ctx, span),
        Expr::Ident { name, .. } => {
            let mut target = prepare_identifier_target(name, func, ctx);
            load_prepared_assignment(&mut target, func, ctx); // old@w
            let w = func.freereg() - 1;
            // §13.4.1.3 step 5 / §13.4.2.4 step 5: ToNumeric the operand ONCE
            // here, before the postfix result split, so the postfix "old
            // value" is the converted primitive (1n), not the raw object.
            // `Inc`/`Dec` then delta it without re-converting — valueOf runs
            // exactly once, here.
            func.e2(Opcode::ToNumeric, w, w); // numeric old 覆写
            if prefix {
                func.e2(arith, w, w); // new 覆写：表达式值 = 新值@w
                put_prepared_assignment(target, func, ctx); // 存 w
            } else {
                let nw = w + 1;
                func.e2(arith, nw, w); // new@w+1；旧值留 w 作表达式值
                func.produced(nw);
                put_prepared_assignment(target, func, ctx); // 存 w+1（freereg-1）
                // 表达式值=旧值@w：压回 freereg-1=w（put 已消费新值）。
                func.free_to(w + 1);
            }
        }
        Expr::Member(m) => {
            // prepare 钉住区上方，值 Mov 归位到语句入口水位。
            let base = func.freereg();
            let mut target = prepare_assignment_target(&Pat::Member(m.clone()), func, ctx)
                .expect("member update target must prepare");
            load_prepared_assignment(&mut target, func, ctx); // old@w
            let w = func.freereg() - 1;
            // Same as the identifier case: ToNumeric once, so `o.p++` yields
            // the converted primitive and calls the getter's valueOf exactly
            // once.
            func.e2(Opcode::ToNumeric, w, w);
            if prefix {
                func.e2(arith, w, w);
                put_prepared_assignment(target, func, ctx);
                let w = func.freereg() - 1;
                if w != base {
                    func.e2(Opcode::Mov, base, w);
                }
                func.free_to(base + 1);
            } else {
                let nw = w + 1;
                func.e2(arith, nw, w);
                func.produced(nw);
                put_prepared_assignment(target, func, ctx);
                func.e2(Opcode::Mov, base, w); // 表达式值=旧值@w
                func.free_to(base + 1);
            }
        }
        _ => {
            ctx.errors
                .push(Diagnostic::error(span, "invalid update target"));
            let w = func.freereg();
            func.e1(Opcode::LdaUndefined, w);
            func.produced(w);
        }
    }
}

/// Compile an expression whose value is immediately discarded (an expression
/// statement in a non-`<main>` body). For assignments and updates — the two
/// shapes whose value-preserving form keeps the value register alive past the
/// store — emit the side-effect-only form and reset the watermark to the
/// pre-prepare level (no pinned-register residue). Everything else falls back
/// to the ordinary form plus a watermark reset.
pub(crate) fn compile_expr_discard(expr: &Expr, func: &mut FuncEmitter, ctx: &mut CompilerCtx) {
    let start_pc = func.code.len();
    match expr {
        Expr::Assign {
            op, left, right, ..
        } => match left {
            // Annex B web-compat (`f() = g()`): identical evaluate-then-throw
            // path, value irrelevant.
            AssignTarget::Call(call_expr) => {
                let w = func.freereg();
                compile_expr(call_expr, func, ctx);
                func.e1(Opcode::ThrowCallTarget, w);
                func.free_to(w);
            }
            // Logical assignments short-circuit around the store; their
            // value-preserving lowering is already minimal — keep it.
            AssignTarget::Ident { name, parenthesized, .. }
                if !matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) =>
            {
                let base = func.freereg();
                let mut target = prepare_assign_target(left, func, ctx)
                    .expect("identifier assignment target must prepare");
                if *op == AssignOp::Assign {
                    // NamedEvaluation still applies in discard position.
                    if !*parenthesized {
                        compile_named_evaluation(right, name, func, ctx);
                    } else {
                        compile_expr(right, func, ctx);
                    }
                } else {
                    load_prepared_assignment(&mut target, func, ctx);
                    compile_expr(right, func, ctx);
                    emit_binop(compound_to_binop(*op), func.freereg() - 2, func);
                }
                put_prepared_assignment(target, func, ctx);
                func.free_to(base);
            }
            AssignTarget::Member(_)
                if !matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) =>
            {
                let base = func.freereg();
                let mut target = prepare_assign_target(left, func, ctx)
                    .expect("member assignment target must prepare");
                if *op == AssignOp::Assign {
                    compile_expr(right, func, ctx);
                } else {
                    load_prepared_assignment(&mut target, func, ctx);
                    compile_expr(right, func, ctx);
                    emit_binop(compound_to_binop(*op), func.freereg() - 2, func);
                }
                put_prepared_assignment(target, func, ctx);
                func.free_to(base);
            }
            AssignTarget::Pat(pattern) if *op == AssignOp::Assign => {
                compile_expr(right, func, ctx);
                lower_pattern(pattern, PatternMode::PutValue, func, ctx);
            }
            _ => {
                let w = func.freereg();
                compile_expr(expr, func, ctx);
                func.free_to(w);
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
            let w = func.freereg();
            compile_expr(expr, func, ctx);
            func.free_to(w);
        }
    }
    func.annotate_since(start_pc, expr.span());
}

/// Side-effect-only `++`/`--`: load, ToNumeric (valueOf once), delta, store.
/// prepared 钉住区在 put 后整体复位。
fn compile_update_discard(
    op: UpdateOp,
    arg: &Expr,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
    span: js_syntax::Span,
) {
    let arith = match op {
        UpdateOp::Inc => Opcode::Inc,
        UpdateOp::Dec => Opcode::Dec,
    };
    if expr_is_call_target(arg) {
        let w = func.freereg();
        compile_expr(arg, func, ctx);
        func.e1(Opcode::ThrowCallTarget, w);
        func.free_to(w);
        return;
    }
    let base = func.freereg();
    match arg {
        Expr::Paren { expr, .. } => compile_update_discard(op, expr, func, ctx, span),
        Expr::Ident { .. } => {
            if let Expr::Ident { name, .. } = arg {
                let mut target = prepare_identifier_target(name, func, ctx);
                load_prepared_assignment(&mut target, func, ctx);
                let w = func.freereg() - 1;
                func.e2(Opcode::ToNumeric, w, w);
                func.e2(arith, w, w);
                put_prepared_assignment(target, func, ctx);
            }
        }
        Expr::Member(m) => {
            let mut target = prepare_assignment_target(&Pat::Member(m.clone()), func, ctx)
                .expect("member update target must prepare");
            load_prepared_assignment(&mut target, func, ctx);
            let w = func.freereg() - 1;
            func.e2(Opcode::ToNumeric, w, w);
            func.e2(arith, w, w);
            put_prepared_assignment(target, func, ctx);
        }
        _ => {
            ctx.errors
                .push(Diagnostic::error(span, "invalid update target"));
            let w = func.freereg();
            func.e1(Opcode::LdaUndefined, w);
            func.produced(w);
        }
    }
    func.free_to(base);
    let _ = span;
}
