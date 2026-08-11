use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn date_value_is_a_non_reflectable_branded_internal_slot() {
    assert!(pass(
        "var d = new Date(0);\n\
         assert.compareArray(Object.getOwnPropertyNames(d), []);\n\
         assert.sameValue(d.getTime(), 0);\n\
         assert.throws(TypeError, function () { Date.prototype.getTime(); });\n\
         assert.throws(TypeError, function () { Date.prototype.getTime.call({}); });"
    ));
}

#[test]
fn date_component_constructor_normalizes_and_decomposes_utc_calendar() {
    assert!(pass(
        "var d = new Date(1859, 10, 24, 11, 12, 13, 14);\n\
         assert.sameValue(d.getFullYear(), 1859);\n\
         assert.sameValue(d.getMonth(), 10);\n\
         assert.sameValue(d.getDate(), 24);\n\
         assert.sameValue(d.getHours(), 11);\n\
         var overflow = new Date(Date.UTC(2020, 12, 1));\n\
         assert.sameValue(overflow.getUTCFullYear(), 2021);\n\
         assert.sameValue(overflow.getUTCMonth(), 0);\n\
         assert.sameValue(overflow.getUTCDate(), 1);"
    ));
}

#[test]
fn date_subclass_allocation_keeps_date_slot_and_new_target_prototype() {
    assert!(pass(
        "class D extends Date {}\n\
         var d = new D(0);\n\
         assert.sameValue(d instanceof D, true);\n\
         assert.sameValue(d instanceof Date, true);\n\
         assert.sameValue(d.getTime(), 0);"
    ));
}

#[test]
fn date_iso_parse_and_time_clip_share_the_same_time_value_core() {
    assert!(pass(
        "var d = new Date('1970-01-02T03:04:05.006Z');\n\
         assert.sameValue(d.getTime(), 97445006);\n\
         assert.sameValue(d.toISOString(), '1970-01-02T03:04:05.006Z');\n\
         assert.sameValue(Date.parse(d.toISOString()), d.getTime());\n\
         assert.sameValue(new Date(8.64e15 + 1).toString(), 'Invalid Date');\n\
         assert.throws(RangeError, function () { new Date(NaN).toISOString(); });"
    ));
}

#[test]
fn date_setters_update_the_internal_time_value_with_overflow_normalization() {
    assert!(pass(
        "var d = new Date(0);\n\
         d.setUTCFullYear(2000, 1, 29);\n\
         d.setUTCHours(12, 34, 56, 789);\n\
         assert.sameValue(d.toISOString(), '2000-02-29T12:34:56.789Z');\n\
         d.setUTCMonth(12);\n\
         assert.sameValue(d.getUTCFullYear(), 2001);\n\
         assert.sameValue(d.getUTCMonth(), 0);"
    ));
}

#[test]
fn date_default_primitive_hint_is_string_but_numeric_hint_reads_time() {
    assert!(pass(
        "var d = new Date(0);\n\
         assert.sameValue(typeof (d + ''), 'string');\n\
         assert.sameValue(d - 0, 0);\n\
         assert.sameValue(Date.prototype[Symbol.toPrimitive].call(d, 'number'), 0);\n\
         assert.throws(TypeError, function () {\n\
           Date.prototype[Symbol.toPrimitive].call(d, 'invalid');\n\
         });"
    ));
}
