//! 核心堆类型的 `Trace` / `GcObject` 实现。
//!
//! **完备性契约**:每个实现必须覆盖全部持有 GC 子指针的字段。遗漏任何
//! 一个字段 = 该字段引用的对象(及其整个可达子图)被误回收 → UAF。
//! Trace 深入穿透**保持 Rc 的嵌套状态**(PromiseAllState.values 等):
//! Rc 保活靠宿主对象,Rc 内部的 `Value` 若不遍历则其目标被误回收。
//!
//! 标记由收集器的工作队列驱动(见 `heap::MarkingVisitor`),`trace` 的
//! 递归深度恒为 1 —— 这里只"报告子指针",不做闭包遍历。
//!
//! 弱引用字段(`weak_ref_target` / WeakMap key / WeakSet element /
//! FinalizationRegistration 的 target 与 unregister token)**不参与
//! trace**(弱边不保活目标),mark 完成后由收集器的弱处理阶段
//! (`Trace::process_weak`)统一清理 —— 见 `heap.rs::process_weak_edges`。

use crate::gc::{GcObject, Trace, Visitor};
use crate::object::{
    CollectionData, DataViewData, DisposableStackData, IteratorData,
    IteratorHelperData, IteratorHelperKind, IteratorSource, ObjectData, PrimitiveSlot,
    PromiseData, PromiseReaction, PromiseState, ProxyData, RegExpStringIteratorData,
    ShadowRealmData, TypedArrayData, WrappedIteratorData,
};
use crate::value::{
    AsyncGeneratorRequest, AsyncGeneratorState, BindingReference, Cell, Completion,
    DisposableResourceRecord, DisposableScope, DynamicBinding, GeneratorState, IteratorRecord,
    JsFunction, PendingControl, Value, ValueData,
};
use std::collections::{BTreeMap, HashMap};

// ===== Value(供 Vec<Value> / Option<Value> 容器嵌套)=====

impl Trace for Value {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_value(self);
    }
}

use crate::object::PropertyDescriptor;

impl Trace for PropertyDescriptor {
    fn trace(&self, v: &mut dyn Visitor) {
        match self {
            PropertyDescriptor::Data { value, .. } => v.visit_value(value),
            PropertyDescriptor::Accessor { get, set, .. } => {
                v.visit_opt_value(get);
                v.visit_opt_value(set);
            }
        }
    }
}

// ===== ObjectData(核心对象)=====

impl Trace for ObjectData {
    fn trace(&self, v: &mut dyn Visitor) {
        if let Some(elements) = &self.elements {
            v.visit_value_slice(elements);
        }
        for d in self.properties.values() {
            d.trace(v);
        }
        for d in self.symbol_properties.values() {
            d.trace(v);
        }
        for d in self.private_elements.values() {
            d.trace(v);
        }
        for d in self.private_instance_elements.values() {
            d.trace(v);
        }
        v.visit_opt_value(&self.proto);
        // 冷槽整体 absent(普通对象的主形态)时一步跳过全部 exotic 边。
        let Some(cold) = &self.cold else { return };
        v.visit_opt_value(&cold.intl_bound);
        if let Some(target) = &cold.wrapped_target {
            v.visit_value(target);
        }
        if let Some(segments) = cold.intl.as_ref().and_then(|data| data.segments.as_ref()) {
            v.visit_value(&segments.input);
        }
        if let Some(ns) = &cold.module_namespace {
            for c in ns.values() {
                v.visit_cell(c);
            }
        }
        if let Some(p) = &cold.promise {
            p.trace(v);
        }
        if let Some(px) = &cold.proxy {
            v.visit_value(&px.target);
            v.visit_value(&px.handler);
        }
        if let Some(a) = &cold.arguments {
            for c in a.parameter_cells.iter().flatten() {
                v.visit_cell(c);
            }
            v.visit_value(&a.callee);
            v.visit_opt_value(&a.thrower);
        }
        if let Some(ir) = &cold.iterator_record {
            ir.trace(v);
        }
        if let Some(ps) = &cold.primitive_slot {
            v.visit_value(&ps.value);
        }
        // 弱边不参与 trace:`weak_ref_target`(WeakRef 目标)、
        // `FinalizationRegistration.target` / `unregister_token` 由
        // `process_weak` 在 mark 后清理。cleanup_callback 与 held_value
        // 是强持有(spec:held value 保活直到回调运行)。
        if let Some(fr) = &cold.finalization_registry {
            v.visit_value(&fr.cleanup_callback);
            for r in &fr.registrations {
                v.visit_value(&r.held_value);
            }
        }
        if let Some(c) = &cold.collection {
            c.trace(v);
        }
        if let Some(it) = &cold.iterator {
            it.trace(v);
        }
        if let Some(rsi) = &cold.regexp_string_iterator {
            v.visit_value(&rsi.regexp);
        }
        if let Some(ih) = &cold.iterator_helper {
            ih.trace(v);
        }
        if let Some(wi) = &cold.wrapped_iterator {
            v.visit_value(&wi.iterator);
            v.visit_value(&wi.next_method);
        }
        if let Some(ta) = &cold.typed_array {
            v.visit_object(&ta.viewed_buffer);
        }
        if let Some(dv) = &cold.data_view {
            v.visit_object(&dv.viewed_buffer);
        }
        if let Some(afs) = &cold.async_from_sync {
            afs.trace(v);
        }
        if let Some(ds) = &cold.disposable_stack {
            ds.trace(v);
        }
        if let Some(ds) = &cold.async_disposable_stack {
            ds.trace(v);
        }
        if let Some(sr) = &cold.shadow_realm {
            // Realm 本身经 PersistentVmState.realms 持久根可达;这里遍历
            // 保证即使注册顺序变化,子 realm 的全局对象也不会被误回收。
            sr.realm.realm.borrow().trace(v);
        }
        // 阶段 4:正则槽的 pattern 是 GC 共享字符串,需标记。
        if let Some(re) = &cold.regexp {
            v.visit_js_string(&re.pattern);
        }
    }

    /// 弱边清理(mark 后、sweep 前):WeakRef target、WeakMap key、
    /// WeakSet element、FinalizationRegistration target / unregister
    /// token。目标已死 → 清空弱边;registry cell 目标已死 → 移除 cell 并
    /// 返回 `(cleanup_callback, held_value)` 入 cleanup 队列。
    fn process_weak(
        &mut self,
        is_dead: &dyn Fn(&Value) -> bool,
    ) -> Vec<crate::gc::PendingCleanup> {
        // WeakRef:[[Target]] 被回收后置空(deref 返回 undefined)。
        if self.weak_ref_target().is_some_and(is_dead) {
            self.set_weak_ref_target(None);
        }
        if let Some(c) = self.cold.as_mut().and_then(|cold| cold.collection.as_mut()) {
            match c {
                CollectionData::WeakMap(entries) => entries.sweep(is_dead),
                CollectionData::WeakSet(entries) => entries.sweep(is_dead),
                _ => {}
            }
        }
        // FinalizationRegistry:target 死 → 移除 cell、held 入 cleanup
        // 队列;unregister token 死 → 置 None(失去 unregister 能力,cell
        // 仍存活待 target 死亡时正常收集)。
        let mut pending = Vec::new();
        if let Some(fr) = self
            .cold
            .as_mut()
            .and_then(|cold| cold.finalization_registry.as_mut())
        {
            let mut collected: Vec<Value> = Vec::new();
            fr.registrations.retain_mut(|r| {
                if r.unregister_token.as_ref().is_some_and(is_dead) {
                    r.unregister_token = None;
                }
                if is_dead(&r.target) {
                    collected.push(r.held_value.clone());
                    false
                } else {
                    true
                }
            });
            pending = collected
                .into_iter()
                .map(|held| (fr.cleanup_callback.clone(), held))
                .collect();
        }
        pending
    }
}
impl GcObject for ObjectData {}

// ===== ObjectData 的嵌套槽类型 =====

impl Trace for PromiseData {
    fn trace(&self, v: &mut dyn Visitor) {
        match &self.state {
            PromiseState::Fulfilled(val) | PromiseState::Rejected(val) => v.visit_value(val),
            PromiseState::Pending => {}
        }
        for r in &self.reactions {
            r.trace(v);
        }
    }
}

impl Trace for PromiseReaction {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_opt_value(&self.on_fulfilled);
        v.visit_opt_value(&self.on_rejected);
        if let Some(continuation) = &self.continuation {
            continuation.trace(v);
        }
        v.visit_object(&self.result);
        if let Some(capability) = &self.capability {
            v.visit_object(&capability.promise);
            v.visit_value(&capability.resolve);
            v.visit_value(&capability.reject);
        }
        if let Some(e) = &self.promise_all {
            let st = e.state.borrow();
            v.visit_value_slice(&st.values);
            v.visit_object(&st.result);
        }
        if let Some(e) = &self.promise_all_settled {
            let st = e.state.borrow();
            v.visit_value_slice(&st.values);
            v.visit_value(&st.resolve);
        }
        if let Some(e) = &self.promise_any {
            let st = e.state.borrow();
            v.visit_value_slice(&st.errors);
            v.visit_value(&st.reject);
            v.visit_value(&st.resolve);
            v.visit_object(&st.result);
        }
    }
}

impl Trace for ProxyData {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_value(&self.target);
        v.visit_value(&self.handler);
    }
}

impl Trace for DisposableStackData {
    fn trace(&self, v: &mut dyn Visitor) {
        for r in &self.resources {
            r.trace(v);
        }
    }
}

impl Trace for ShadowRealmData {
    fn trace(&self, v: &mut dyn Visitor) {
        self.realm.realm.borrow().trace(v);
    }
}

impl Trace for PrimitiveSlot {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_value(&self.value);
    }
}

impl Trace for CollectionData {
    fn trace(&self, v: &mut dyn Visitor) {
        match self {
            CollectionData::Map(entries) => {
                for e in entries.iter().flatten() {
                    v.visit_value(&e.0);
                    v.visit_value(&e.1);
                }
            }
            CollectionData::WeakMap(entries) => {
                for (key, value) in entries.iter() {
                    v.visit_ephemeron(key, value);
                }
            }
            CollectionData::Set(entries) => {
                for e in entries.iter().flatten() {
                    v.visit_value(e);
                }
            }
            CollectionData::WeakSet(_) => {}
        }
    }
}

impl Trace for IteratorData {
    fn trace(&self, v: &mut dyn Visitor) {
        if let Some(src) = &self.source {
            src.trace(v);
        }
    }
}

impl Trace for IteratorSource {
    fn trace(&self, v: &mut dyn Visitor) {
        match self {
            IteratorSource::Indexed(base) => v.visit_value(base),
            // 阶段 4:字符串快照是 GC 共享指针,需标记。
            IteratorSource::String(s) => v.visit_js_string(s),
            IteratorSource::Map(m) | IteratorSource::Set(m) => v.visit_object(m),
        }
    }
}

impl Trace for RegExpStringIteratorData {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_value(&self.regexp);
        v.visit_js_string(&self.string);
    }
}

impl Trace for IteratorHelperData {
    fn trace(&self, v: &mut dyn Visitor) {
        if let Some(ir) = &self.iterated {
            ir.trace(v);
        }
        self.kind.trace(v);
    }
}

impl Trace for IteratorHelperKind {
    fn trace(&self, v: &mut dyn Visitor) {
        match self {
            IteratorHelperKind::Map { mapper, .. }
            | IteratorHelperKind::Filter { predicate: mapper, .. } => v.visit_value(mapper),
            IteratorHelperKind::FlatMap { mapper, inner, .. } => {
                v.visit_value(mapper);
                if let Some(ir) = inner {
                    ir.trace(v);
                }
            }
            IteratorHelperKind::Take { .. } | IteratorHelperKind::Drop { .. } => {}
            IteratorHelperKind::Concat { iterables, inner, .. } => {
                for (it, next) in iterables {
                    v.visit_value(it);
                    v.visit_value(next);
                }
                if let Some(ir) = inner {
                    ir.trace(v);
                }
            }
            IteratorHelperKind::Zip {
                records, padding, ..
            } => {
                for r in records {
                    r.trace(v);
                }
                v.visit_value_slice(padding);
            }
        }
    }
}

impl Trace for WrappedIteratorData {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_value(&self.iterator);
        v.visit_value(&self.next_method);
    }
}

impl Trace for TypedArrayData {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_object(&self.viewed_buffer);
    }
}

impl Trace for DataViewData {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_object(&self.viewed_buffer);
    }
}

// ===== JsFunction(闭包 —— 循环引用的核心来源)=====

impl Trace for JsFunction {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_object(&self.object);
        for c in self.upvalues.iter() {
            v.visit_cell(c);
        }
        for e in &self.dynamic_environments {
            v.visit_dynamic_env(e);
        }
        v.visit_value_slice(&self.with_environments);
        if let Some(c) = &self.this_cell {
            v.visit_cell(c);
        }
        if let Some(t) = &self.lexical_new_target {
            v.visit_value(t);
        }
        if let Some(c) = &self.lexical_constructor {
            v.visit_value(c);
        }
        if let Some(g) = &self.bound_generator {
            v.visit_gc(g.header_ptr());
        }
        if let Some(o) = &self.bound_object {
            v.visit_object(o);
        }
        if let Some(e) = &self.promise_all_resolve {
            let st = e.state.borrow();
            v.visit_value_slice(&st.values);
            v.visit_value(&st.resolve);
        }
        if let Some(e) = &self.promise_all_settled {
            let st = e.state.borrow();
            v.visit_value_slice(&st.values);
            v.visit_value(&st.resolve);
        }
        if let Some(e) = &self.promise_any {
            let st = e.state.borrow();
            v.visit_value_slice(&st.errors);
            v.visit_value(&st.reject);
            v.visit_value(&st.resolve);
            v.visit_object(&st.result);
        }
        if let Some(e) = &self.promise_all_keyed {
            let st = e.state.borrow();
            v.visit_value_slice(&st.keys);
            v.visit_value_slice(&st.values);
            v.visit_value(&st.resolve);
        }
        if let Some(e) = &self.from_async {
            let st = e.state.borrow();
            v.visit_value(&st.iterator);
            v.visit_value(&st.next_method);
            v.visit_value(&st.items);
            v.visit_value(&st.a);
            v.visit_value(&st.mapper);
            v.visit_value(&st.this_arg);
            v.visit_value(&st.resolve);
            v.visit_value(&st.reject);
        }
        if let Some(t) = &self.bound_target {
            v.visit_value(t);
        }
        if let Some(t) = &self.bound_this {
            v.visit_value(t);
        }
        v.visit_value_slice(&self.bound_args);
        if let Some(s) = &self.superclass {
            v.visit_value(s);
        }
        if let Some(h) = &self.home_object {
            v.visit_value(h);
        }
        if let Some(i) = &self.instance_initializer {
            v.visit_value(i);
        }
        for val in self.class_field_keys.borrow().iter() {
            v.visit_value(val);
        }
        if let Some(g) = &self.generator_default_proto {
            v.visit_object(g);
        }
    }
}
impl GcObject for JsFunction {}

// ===== GeneratorState(suspended frame)=====

impl Trace for GeneratorState {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_object(&self.object);
        for c in &self.locals {
            v.visit_cell(c);
        }
        v.visit_value_slice(&self.registers);
        v.visit_value_slice(&self.arguments);
        for c in self.upvalues.iter() {
            v.visit_cell(c);
        }
        if let Some(env) = &self.dynamic_environment {
            v.visit_dynamic_env(env);
        }
        for e in &self.outer_dynamic_environments {
            v.visit_dynamic_env(e);
        }
        v.visit_value_slice(&self.with_environments);
        self.binding_references.trace(v);
        v.visit_value_slice(&self.member_keys);
        v.visit_opt_value(&self.statement_completion);
        v.visit_value(&self.this);
        if let Some(c) = &self.captured_this {
            v.visit_cell(c);
        }
        v.visit_opt_value(&self.home_object);
        if let Some(d) = &self.delegate {
            d.trace(v);
        }
        for handler in &self.try_stack {
            handler.trace(v);
        }
        if let Some(c) = &self.pending_completion {
            c.trace(v);
        }
        for s in &self.disposable_scopes {
            s.trace(v);
        }
        if let Some(p) = &self.pending_control {
            p.trace(v);
        }
        if let Some(a) = &self.async_state {
            a.trace(v);
        }
    }
}
impl GcObject for GeneratorState {}

// ===== value.rs 嵌套类型 =====

impl Trace for IteratorRecord {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_value(&self.iterator);
        v.visit_value(&self.next_method);
    }
}

impl Trace for DisposableResourceRecord {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_value(&self.resource);
        if let Some(m) = &self.method {
            v.visit_value(m);
        }
    }
}

impl Trace for DisposableScope {
    fn trace(&self, v: &mut dyn Visitor) {
        for r in &self.resources {
            r.trace(v);
        }
    }
}

impl Trace for Completion {
    fn trace(&self, v: &mut dyn Visitor) {
        match self {
            Completion::Return(val) | Completion::Throw(val) => v.visit_value(val),
            Completion::Jump { .. } => {}
        }
    }
}

impl Trace for PendingControl {
    fn trace(&self, v: &mut dyn Visitor) {
        match self {
            PendingControl::Return(val) | PendingControl::Throw(val) => v.visit_value(val),
            PendingControl::Jump { .. } => {}
        }
    }
}

impl Trace for AsyncGeneratorState {
    fn trace(&self, v: &mut dyn Visitor) {
        if let Some(r) = &self.active_request {
            r.trace(v);
        }
        for r in &self.queue {
            r.trace(v);
        }
    }
}

impl Trace for AsyncGeneratorRequest {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_value(&self.value);
        v.visit_object(&self.promise);
    }
}

impl Trace for BindingReference {
    fn trace(&self, v: &mut dyn Visitor) {
        match self {
            BindingReference::Declarative { cell, .. } => v.visit_cell(cell),
            BindingReference::Object { base, .. } => v.visit_value(base),
            BindingReference::Unresolvable { .. } => {}
        }
    }
}

// ===== DynamicEnvironment =====

impl Trace for HashMap<String, DynamicBinding> {
    fn trace(&self, v: &mut dyn Visitor) {
        for b in self.values() {
            v.visit_cell(&b.cell);
        }
    }
}
impl GcObject for HashMap<String, DynamicBinding> {}

// ===== BindingCell(私有类型,在 value.rs 内实现,此处仅文档引用)=====
// 见 value.rs:impl Trace for BindingCell —— Direct(BindingState.value) 与
// Indirect(target)。

// ===== Realm(持久根:由 root provider / PersistentVmState.realms 遍历)=====

impl Trace for crate::realm::Realm {
    fn trace(&self, v: &mut dyn Visitor) {
        v.visit_object(&self.global_object);
        for val in self.globals.values() {
            v.visit_value(val);
        }
        // RegExp.input and the subject of the last successful match may
        // differ after a legacy input setter. Both are strong roots.
        {
            let statics = self.legacy_regexp_statics.borrow();
            v.visit_js_string(&statics.input);
            if let Some(record) = &statics.match_record {
                v.visit_js_string(&record.subject);
            }
        }
        for (_name, cell) in self.global_lexical.borrow().iter() {
            v.visit_cell(cell);
        }
        for val in self.error_prototypes.values() {
            v.visit_value(val);
        }
        v.visit_opt_object(&self.object_proto);
        v.visit_opt_value(&self.function_proto);
        v.visit_opt_value(&self.intrinsic_eval);
        v.visit_opt_value(&self.abstract_module_source);
        v.visit_opt_object(&self.generator_function_proto);
        v.visit_opt_object(&self.generator_proto);
        v.visit_opt_object(&self.async_function_proto);
        v.visit_opt_object(&self.async_generator_function_proto);
        v.visit_opt_object(&self.async_generator_proto);
        v.visit_opt_object(&self.array_proto);
        v.visit_opt_object(&self.regexp_proto);
        v.visit_opt_object(&self.date_proto);
        for prototype in self.intl_prototypes.values() {
            v.visit_object(prototype);
        }
        v.visit_opt_object(&self.temporal_plain_date_proto);
        v.visit_opt_object(&self.temporal_plain_month_day_proto);
        v.visit_opt_object(&self.temporal_plain_year_month_proto);
        v.visit_opt_object(&self.temporal_plain_date_time_proto);
        v.visit_opt_object(&self.temporal_plain_time_proto);
        v.visit_opt_object(&self.temporal_instant_proto);
        v.visit_opt_object(&self.temporal_duration_proto);
        v.visit_opt_object(&self.temporal_zoned_date_time_proto);
        v.visit_opt_object(&self.weak_ref_proto);
        v.visit_opt_object(&self.finalization_registry_proto);
        v.visit_opt_object(&self.iterator_proto);
        v.visit_opt_object(&self.iterator_helper_proto);
        v.visit_opt_object(&self.iterator_wrapper_proto);
        v.visit_opt_object(&self.array_iterator_proto);
        v.visit_opt_object(&self.string_iterator_proto);
        v.visit_opt_object(&self.regexp_string_iterator_proto);
        v.visit_opt_object(&self.map_iterator_proto);
        v.visit_opt_object(&self.set_iterator_proto);
        v.visit_opt_object(&self.map_proto);
        v.visit_opt_object(&self.set_proto);
        v.visit_opt_object(&self.weak_map_proto);
        v.visit_opt_object(&self.weak_set_proto);
        v.visit_opt_object(&self.typed_array_proto);
        for o in self.typed_array_protos.values() {
            v.visit_object(o);
        }
        v.visit_opt_object(&self.array_buffer_proto);
        v.visit_opt_object(&self.shared_array_buffer_proto);
        v.visit_opt_object(&self.data_view_proto);
        v.visit_opt_object(&self.string_proto);
        v.visit_opt_object(&self.number_proto);
        v.visit_opt_object(&self.boolean_proto);
        v.visit_opt_object(&self.symbol_proto);
        v.visit_opt_object(&self.bigint_proto);
        v.visit_opt_value(&self.promise_ctor);
        v.visit_opt_object(&self.promise_proto);
        v.visit_opt_object(&self.async_iterator_proto);
        v.visit_opt_object(&self.async_from_sync_proto);
        v.visit_opt_object(&self.abstract_module_source_proto);
        v.visit_opt_object(&self.disposable_stack_proto);
        v.visit_opt_object(&self.async_disposable_stack_proto);
        v.visit_opt_object(&self.shadow_realm_proto);
        v.visit_opt_value(&self.throw_type_error);
        v.visit_opt_value(&self.array_iterator_fn);
        // `$DONE(err)` 记录的错误对象:仅由此字段持有时必须在根里,否则
        // 同次 execute 后续 opcode 边界的 GC 会回收它,runner 在 execute
        // 返回后读取即是 UAF(interp.rs `mark_test262_done` 写入)。
        v.visit_opt_value(&self.test262_done_error);
    }
}

impl Trace for crate::value::GeneratorTryState {
    fn trace(&self, v: &mut dyn Visitor) {
        if let Self::Finalizer(Some(saved)) = self {
            saved.completion.trace(v);
        }
    }
}
