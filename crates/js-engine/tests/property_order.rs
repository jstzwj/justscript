use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn class_prototype_keys_preserve_constructor_and_method_creation_order() {
    assert!(sync_pass(
        "class C { a() {} [1]() {} c() {} [2]() {} }
         assert.compareArray(
           Object.getOwnPropertyNames(C.prototype),
           ['1', '2', 'constructor', 'a', 'c']
         );"
    ));
}

#[test]
fn deleting_and_readding_property_moves_it_to_end_of_for_in_order() {
    assert!(sync_pass(
        "var object = { p1: 1, p2: 2, p3: 3 };
         object.p4 = 4;
         object[2] = 2;
         object[0] = 0;
         object[1] = 1;
         delete object.p1;
         delete object.p3;
         object.p1 = 1;
         var keys = [];
         for (var key in object) keys.push(key);
         assert.compareArray(keys, ['0', '1', '2', 'p2', 'p4', 'p1']);"
    ));
}

#[test]
fn for_in_skips_array_length_and_non_enumerable_prototype_methods() {
    assert!(sync_pass(
        "var values = new Array();
         values[0] = 'a';
         values[1] = 'b';
         values[2] = 'c';
         Array.prototype.reduce = function () {};
         var keys = [];
         for (var key in values) keys.push(key);
         assert.compareArray(keys, ['0', '1', '2']);"
    ));
}
