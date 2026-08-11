use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn yield_star_forwards_incomplete_iterator_result_without_reading_value() {
    assert!(pass(
        "var reads = 0;
         var result = Object.defineProperty({ done: false }, 'value', {
           get: function () { reads++; return 1; }
         });
         var iterable = { [Symbol.iterator]: function () {
           return { next: function () { return result; } };
         }};
         var iterator = (function* () { yield* iterable; })();
         assert.sameValue(iterator.next(), result);
         assert.sameValue(reads, 0);"
    ));
}

#[test]
fn delegated_return_without_return_method_runs_finally() {
    assert!(pass(
        "var finalized = false;
         var iterable = { [Symbol.iterator]: function () {
           return { next: function () { return { done: false }; } };
         }};
         function* values() { try { yield* iterable; } finally { finalized = true; } }
         var iterator = values(); iterator.next();
         var result = iterator.return(42);
         assert.sameValue(finalized, true);
         assert.sameValue(result.value, 42);
         assert.sameValue(result.done, true);"
    ));
}

#[test]
fn delegated_return_result_runs_finally_with_inner_value() {
    assert!(pass(
        "var finalized = false;
         var iterable = { [Symbol.iterator]: function () { return {
           next: function () { return { done: false }; },
           return: function () { return { done: true, value: 9 }; }
         }; }};
         function* values() { try { yield* iterable; } finally { finalized = true; } }
         var iterator = values(); iterator.next();
         var result = iterator.return(42);
         assert.sameValue(finalized, true);
         assert.sameValue(result.value, 9);
         assert.sameValue(result.done, true);"
    ));
}

#[test]
fn primitive_getv_observes_current_realm_prototype_properties() {
    assert!(pass(
        "Boolean.prototype[Symbol.iterator] = function* () { yield this.valueOf(); };
         var iterator = (function* () { yield* true; })();
         assert.sameValue(iterator.next().value, true);"
    ));
}
