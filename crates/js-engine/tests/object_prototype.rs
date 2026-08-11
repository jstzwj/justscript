use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn is_prototype_of_walks_function_and_instance_chains() {
    assert!(pass(
        "function Base() {}\n\
         function Factory() {}\n\
         Factory.prototype = Base;\n\
         var value = new Factory();\n\
         assert.sameValue(Base.isPrototypeOf(value), true);\n\
         assert.sameValue(Function.prototype.isPrototypeOf(Base), true);\n\
         assert.sameValue(Object.prototype.isPrototypeOf(value), true);\n\
         assert.sameValue(Base.isPrototypeOf(1), false);"
    ));
}

#[test]
fn is_prototype_of_rejects_nullish_receiver() {
    assert!(pass(
        "assert.throws(TypeError, function () {\n\
           Object.prototype.isPrototypeOf.call(null, {});\n\
         });"
    ));
}

#[test]
fn math_sin_supports_closure_numeric_workloads() {
    assert!(pass(
        "function derivative(f, dx) {\n\
           return function (x) { return (f(x + dx) - f(x)) / dx; };\n\
         }\n\
         var d = derivative(Math.sin, 0.0001);\n\
         assert.sameValue(Math.abs(d(0) - d(2 * Math.PI)) < 1 / 65536, true);"
    ));
}
