//! 模式编译域：绑定名声明/retag、数组/对象解构 lower、模式收集（阶段 5 从原 compiler.rs 机械搬出；阶段 10 寄存器化——模式临时值从 fresh_temp 局部改为钉住寄存器）


use super::*;



/// Declare every identifier in a binding pattern, tagging the allocated slot
/// with `kind`. `var` declarations and hoisted names stay `Var`; a `let`/`const`
/// declarator re-tags its slots so the runtime starts them in the TDZ. A slot
/// already interned as `Let`/`Const` keeps the lexical flavor (a `var`-hoist
/// touching a lexical name is a parser/early error, not encountered here).
pub(crate) fn declare_pattern_names_kind(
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

/// Lower an array destructuring pattern against the iterable in
/// `r[freereg-1]`（消费之）。Implements ECMA-262
/// `IteratorBindingInitialization` / `IteratorDestructuringAssignmentEvaluation`
/// over a real Iterator Record.
///
/// Keep the record live across all elements. Each element evaluates its
/// reference once, then merges the live and exhausted paths into one value
/// register above the reference. IterStep checks [[Done]] before calling next.
pub(crate) fn lower_array_pattern(
    elements: &[Option<js_syntax::ast::pat::ArrayPatElement>],
    mode: PatternMode,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    use js_syntax::ast::pat::ArrayPatElement;

    let source = func.freereg() - 1;
    let iter = func.freereg();
    func.e2(Opcode::GetIterator, iter, source);
    func.produced(iter);
    let spec_idx = func.handlers.len() as u16;
    func.handlers.push(crate::module::HandlerSpec::default());
    func.e2(Opcode::TryBegin, spec_idx, 0);

    for element in elements {
        let Some(ArrayPatElement::Pat(pat)) = element else {
            // An elision advances the iterator without reading result.value.
            let scratch = func.reserve(1);
            func.e2(Opcode::IterStep, scratch, iter);
            func.free_to(scratch);
            continue;
        };
        let (target, rest) = match pat {
            Pat::Rest { arg, .. } => (arg.as_ref(), true),
            _ => (pat, false),
        };
        let prepared = if mode == PatternMode::PutValue && target_is_reference(target) {
            prepare_assignment_target(target, func, ctx)
        } else {
            None
        };
        let value = func.reserve(1);
        if rest {
            func.e2(Opcode::IterCollect, value, iter);
        } else {
            func.e2(Opcode::IterStep, value, iter);
            let exhausted = emit_jump_placeholder(func, Opcode::JumpIfFalse, value);
            func.e3(Opcode::IterValue, value, iter, value);
            let bind = emit_placeholder(func, Opcode::Jump);
            patch(func, exhausted, func.here());
            func.e1(Opcode::LdaUndefined, value);
            patch(func, bind, func.here());
        }
        lower_pattern_value(target, prepared, mode, None, func, ctx);
        func.free_to(iter + 1);
    }

    func.e1(Opcode::IterClose, iter);
    func.e0(Opcode::TryEnd);
    let done = emit_placeholder(func, Opcode::Jump);

    // On abrupt completion IterClose preserves the pending throw.
    let finally_pc = func.here();
    func.e1(Opcode::IterClose, iter);
    func.e0(Opcode::FinallyEnd);
    patch(func, done, func.here());
    func.free_to(iter);

    func.handlers[spec_idx as usize] = crate::module::HandlerSpec {
        catch_pc: None,
        finally_pc: Some(finally_pc),
        catch_reg: 0,
    };
}

/// Lower an object destructuring pattern against the source in
/// `r[freereg-1]`（消费之）。Implements the object half of
/// BindingInitialization / DestructuringAssignmentEvaluation, including
/// computed-key evaluation order and rest via CopyDataProperties with an
/// explicit exclusion list.
///
/// 寄存器布局（源值钉在 r_src 全程存活）：excluded 数组（有 rest 时）钉住；
/// 每属性 key/value 用 transient 寄存器顺序流转。
pub(crate) fn lower_object_pattern(
    properties: &[js_syntax::ast::pat::ObjectPatProp],
    mode: PatternMode,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    use js_syntax::ast::pat::ObjectPatProp;

    // RequireObjectCoercible: null/undefined must throw TypeError before any
    // property access. Each (nested) object pattern checks its own source, so a
    // nested object pattern over a nullish value (e.g. `[{x}] = [null]` or
    // `{a: {b}} = {a: null}`) raises rather than silently binding undefined.
    let source = func.freereg() - 1;
    func.e2(Opcode::RequireObjectCoercible, source, source);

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
    let excluded = if has_rest {
        let e = func.freereg();
        func.e3(Opcode::NewArray, e, e, 0);
        func.produced(e);
        Some(e)
    } else {
        None
    };

    for property in properties {
        match property {
            ObjectPatProp::KeyValue { key, value, .. } => {
                // PropertyName evaluation precedes Reference evaluation, and
                // the key is added to the exclusion list (once) for rest.
                // Evaluation of a computed PropertyName includes
                // ToPropertyKey. Complete that conversion before evaluating
                // the assignment target Reference, but retain the target's own
                // raw computed key until its later PutValue.
                let key_reg = func.freereg();
                compile_prop_key_push(key, false, func, ctx); // 原始 key → key_reg
                let ref_id = func.alloc_ref();
                func.e2(Opcode::PrepareMemberRef, ref_id, key_reg); // 转换一次进 ref
                // In PutValue mode, prepare the target Reference now (before
                // the GetProp read). For binding mode this returns None for
                // nested patterns and Some(Ident) for plain identifiers.
                let prepared = if mode == PatternMode::PutValue {
                    prepare_assignment_target(value, func, ctx)
                } else {
                    None
                };

                // 转换后 key 物化回 key_reg，读属性值 → value_reg。
                func.e2(Opcode::LdaRefKey, key_reg, ref_id);
                let value_reg = func.freereg();
                func.e3(Opcode::GetProp, value_reg, source, key_reg);
                func.produced(value_reg);

                if let Some(excluded) = excluded {
                    func.e2(Opcode::ArrayPush, excluded, key_reg);
                }

                // NamedEvaluation: anonymous default initializers in an
                // object pattern take their inferred name from the ASSIGNMENT
                // TARGET binding (`{ x: arrow = () => {} }` names the arrow
                // `arrow`), per the AssignmentElement rule. Computed keys have
                // no static name.
                let inferred = pattern_leaf_name(value);
                lower_pattern_value(value, prepared, mode, inferred.as_deref(), func, ctx);
                func.free_to(key_reg);
            }
            ObjectPatProp::Rest { arg, .. } => {
                // CopyDataProperties：target=新对象，source，excluded。
                // Target is the rest leaf's Reference (or a fresh binding cell
                // in binding mode). Build the value via the runtime helper.
                let prepared = if mode == PatternMode::PutValue {
                    prepare_assignment_target(arg, func, ctx)
                } else {
                    None
                };
                let target_obj = func.freereg();
                func.e1(Opcode::NewObject, target_obj);
                func.produced(target_obj);
                let empty_reg = func.freereg();
                func.produced(empty_reg);
                let excluded_reg = match excluded {
                    Some(e) => e,
                    None => {
                        // 空排除表：现建空数组。
                        func.e3(Opcode::NewArray, empty_reg, empty_reg, 0);
                        empty_reg
                    }
                };
                func.e4(
                    Opcode::CopyDataProperties,
                    target_obj,
                    target_obj,
                    source,
                    excluded_reg,
                );
                // For an identifier leaf we want to write the result object
                // into the binding/reference; for a nested pattern we recurse.
                // rest 对象@target_obj 呈现为"值"（freereg-1 契约）。
                func.free_to(target_obj + 1);
                lower_pattern_value(arg, prepared, mode, None, func, ctx);
                func.free_to(target_obj);
            }
        }
    }
    // 模式结束：释放 excluded（与源值槽——由 lower_pattern 统一消费）。
    func.free_to(source + 1);
}

/// Consume the value in `r[freereg-1]` and write it into `pat` according to
/// `mode`, honoring default initializers and NamedEvaluation. This is the
/// object/keyed counterpart of `lower_pattern`'s leaf dispatch, used after a
/// property read so that the (possibly prepared) target is filled in the
/// correct order.
///
/// `key_inferred_name` is the property-key-derived name to apply to anonymous
/// default initializers (None when the key is computed or this is not an
/// object-property context). For nested defaults we fall back to the leaf's
/// own name per the array-pattern rule.
pub(crate) fn lower_pattern_value(
    pat: &Pat,
    prepared: Option<PreparedAssignmentTarget>,
    mode: PatternMode,
    key_inferred_name: Option<&str>,
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    match pat {
        Pat::Assignment { left, right, .. } => {
            // Default: value === undefined ? initializer : value
            // 比较覆写值槽，默认表达式结果落同槽。
            let w = func.freereg() - 1;
            let tmp = func.freereg();
            func.e1(Opcode::LdaUndefined, tmp);
            func.produced(tmp);
            // 比较结果落 tmp（值槽 w 保持——"非 undefined"跳过路径的原值
            // 不能被比较结果污染）。
            func.e3(Opcode::StrictEq, tmp, w, tmp);
            let keep = emit_jump_placeholder(func, Opcode::JumpIfFalse, tmp);
            func.free_to(tmp);
            // NamedEvaluation precedence: the object property key wins over a
            // nested leaf name. Within a nested array default the leaf name
            // is used instead (handled by lower_pattern's Assignment arm).
            // 默认表达式结果覆写 r_w（比较值已消费）。
            func.free_to(w);
            let inferred = key_inferred_name
                .map(|s| s.to_string())
                .or_else(|| pattern_leaf_name(left));
            if let Some(inferred) = inferred {
                compile_named_evaluation(right, &inferred, func, ctx);
            } else {
                compile_expr(right, func, ctx);
            }
            debug_assert_eq!(func.freereg(), w + 1);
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
pub(crate) fn collect_pat_bindings(pat: &Pat, out: &mut Vec<String>) {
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
