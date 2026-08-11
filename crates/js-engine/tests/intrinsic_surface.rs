use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn intrinsic_bindings_are_real_global_object_properties() {
    assert!(pass(
        "for (var name of ['Object', 'Function', 'Array', 'String', 'Number',\n\
                            'Boolean', 'RegExp', 'Math', 'parseInt']) {\n\
           assert.notSameValue(this[name], undefined, name);\n\
           assert.sameValue(this[name], globalThis[name], name);\n\
         }"
    ));
}

#[test]
fn string_wrapper_has_exotic_indices_length_and_methods() {
    assert!(pass(
        "var value = new String('abc');\n\
         assert.sameValue(value.length, 3);\n\
         assert.sameValue(value[1], 'b');\n\
         assert.sameValue(value.charAt(2), 'c');\n\
         assert.sameValue(typeof String.prototype.charCodeAt, 'function');\n\
         assert.sameValue(typeof String.prototype.lastIndexOf, 'function');\n\
         var length = Object.getOwnPropertyDescriptor(value, 'length');\n\
         assert.sameValue(length.writable, false);\n\
         assert.sameValue(length.enumerable, false);\n\
         assert.sameValue(length.configurable, false);"
    ));
}

#[test]
fn core_array_prototype_methods_are_materialized() {
    assert!(pass(
        "for (var name of ['join', 'reverse', 'sort']) {\n\
           assert.sameValue(typeof Array.prototype[name], 'function', name);\n\
           assert.sameValue(Object.prototype.propertyIsEnumerable.call(\n\
             Array.prototype, name), false, name);\n\
         }"
    ));
}

#[test]
fn es5_math_surface_is_present_and_operational() {
    assert!(pass(
        "for (var name of ['acos','asin','atan','atan2','cos','exp','log','random','sin','tan']) {\n\
           assert.sameValue(typeof Math[name], 'function', name);\n\
         }\n\
         for (var name of ['LOG2E','LOG10E','SQRT1_2','SQRT2']) {\n\
           assert.sameValue(typeof Math[name], 'number', name);\n\
         }\n\
         assert.sameValue(Math.cos(0), 1);\n\
         assert.sameValue(Math.log(1), 0);"
    ));
}

#[test]
fn math_constants_are_non_writable_non_enumerable_and_non_configurable() {
    assert!(pass(
        "for (var name of ['E','LN10','LN2','LOG10E','LOG2E','PI','SQRT1_2','SQRT2']) {
           var descriptor = Object.getOwnPropertyDescriptor(Math, name);
           assert.sameValue(descriptor.writable, false, name);
           assert.sameValue(descriptor.enumerable, false, name);
           assert.sameValue(descriptor.configurable, false, name);
         }
         var before = Math.E;
         Math.E = 1;
         assert.sameValue(Math.E, before);
         assert.throws(TypeError, function() {
           'use strict';
           Math.PI = 20;
         });"
    ));
}
