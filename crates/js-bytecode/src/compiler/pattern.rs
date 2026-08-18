//! 模式编译域：绑定名声明/retag、数组/对象解构 lower、模式收集（阶段 5 从原 compiler.rs 机械搬出）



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
pub(crate) fn lower_array_pattern(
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
pub(crate) fn lower_object_pattern(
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
                let ic = func.alloc_ic();
                func.emit(Instruction::new(Opcode::GetProp, ic)); // [value]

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
pub(crate) fn lower_pattern_value(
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
