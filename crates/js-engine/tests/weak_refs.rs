use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn aggregate_error_materializes_iterable_once_with_non_enumerable_errors() {
    assert!(pass(
        "var calls = 0;\n\
         var input = { [Symbol.iterator]() { return { next() {\n\
           calls++; return calls < 3 ? { value: calls, done: false } : { done: true };\n\
         } }; } };\n\
         var error = new AggregateError(input, 'message');\n\
         assert.compareArray(error.errors, [1, 2]);\n\
         assert.sameValue(calls, 3);\n\
         assert.sameValue(Object.keys(error).length, 0);\n\
         var desc = Object.getOwnPropertyDescriptor(error, 'errors');\n\
         assert.sameValue(desc.writable, true);\n\
         assert.sameValue(desc.enumerable, false);\n\
         assert.sameValue(desc.configurable, true);"
    ));
}

#[test]
fn aggregate_error_closes_iterator_on_abrupt_value_read() {
    assert!(pass(
        "var closed = 0; var original = new Test262Error('value');\n\
         var input = { [Symbol.iterator]() { return {\n\
           next() { return { done: false, get value() { throw original; } }; },\n\
           return() { closed++; return {}; }\n\
         }; } };\n\
         var caught; try { new AggregateError(input); } catch (e) { caught = e; }\n\
         assert.sameValue(caught, original);\n\
         assert.sameValue(closed, 1);"
    ));
}

#[test]
fn aggregate_error_observable_order_is_message_cause_then_errors() {
    assert!(pass(
        "var log = [];\n\
         var message = { toString() { log.push('message'); return 'm'; } };\n\
         var options = { get cause() { log.push('cause'); return 1; } };\n\
         var errors = { [Symbol.iterator]() { log.push('errors'); return [][Symbol.iterator](); } };\n\
         new AggregateError(errors, message, options);\n\
         assert.compareArray(log, ['message', 'cause', 'errors']);"
    ));
}

#[test]
fn weak_ref_target_is_non_reflectable_and_brand_checked() {
    assert!(pass(
        "var target = {}; var ref = new WeakRef(target);\n\
         assert.sameValue(ref.deref(), target);\n\
         assert.compareArray(Object.getOwnPropertyNames(ref), []);\n\
         assert.compareArray(Object.getOwnPropertySymbols(ref), []);\n\
         assert.throws(TypeError, function () { WeakRef.prototype.deref.call({}); });\n\
         assert.throws(TypeError, function () { new WeakRef(Symbol.for('registered')); });\n\
         var symbol = Symbol('local');\n\
         assert.sameValue(new WeakRef(symbol).deref(), symbol);"
    ));
}

#[test]
fn weak_intrinsic_fallback_uses_new_target_realm() {
    assert!(pass(
        "var other = $262.createRealm().global;\n\
         var nt = new other.Function(); nt.prototype = undefined;\n\
         var ref = Reflect.construct(WeakRef, [{}], nt);\n\
         var registry = Reflect.construct(FinalizationRegistry, [function () {}], nt);\n\
         var aggregate = Reflect.construct(AggregateError, [[]], nt);\n\
         assert.sameValue(Object.getPrototypeOf(ref), other.WeakRef.prototype);\n\
         assert.sameValue(Object.getPrototypeOf(registry), other.FinalizationRegistry.prototype);\n\
         assert.sameValue(Object.getPrototypeOf(aggregate), other.AggregateError.prototype);"
    ));
}

#[test]
fn finalization_registry_cells_are_internal_and_unregister_by_same_value() {
    assert!(pass(
        "var registry = new FinalizationRegistry(function () {});\n\
         var a = {}, b = {}, token = {};\n\
         assert.sameValue(registry.register(a, 'a', token), undefined);\n\
         assert.sameValue(registry.register(b, 'b', token), undefined);\n\
         assert.compareArray(Object.getOwnPropertyNames(registry), []);\n\
         assert.sameValue(registry.unregister(token), true);\n\
         assert.sameValue(registry.unregister(token), false);\n\
         assert.throws(TypeError, function () { registry.register(a, a); });"
    ));
}

#[test]
fn weak_constructors_enforce_call_and_callback_contracts() {
    assert!(pass(
        "assert.throws(TypeError, function () { WeakRef({}); });\n\
         assert.throws(TypeError, function () { FinalizationRegistry(function () {}); });\n\
         assert.throws(TypeError, function () { new FinalizationRegistry({}); });"
    ));
}
