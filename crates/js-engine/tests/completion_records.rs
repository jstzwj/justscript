//! Permanent gates for ECMAScript statement Completion Records.
//!
//! Statement values are VM control state, not operand-stack leftovers. These
//! tests cover UpdateEmpty through blocks, branches, iterations, switch, and
//! abrupt break/continue across source-level finally regions.

use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn blocks_preserve_empty_but_if_initializes_undefined() {
    assert!(sync_pass(
        r#"
        assert.sameValue(eval('1; {}'), 1);
        assert.sameValue(eval('1; { 2; {} }'), 2);
        assert.sameValue(eval('1; if (false) 2;'), undefined);
        assert.sameValue(eval('1; if (true) {}'), undefined);
        assert.sameValue(eval('1; if (false) {} else { 3; }'), 3);
        "#,
    ));
}

#[test]
fn iterations_keep_the_last_non_empty_body_value() {
    assert!(sync_pass(
        r#"
        assert.sameValue(eval('1; while (false) { 2; }'), undefined);
        assert.sameValue(eval('var i=0; while (i++ < 2) { i; }'), 2);
        assert.sameValue(eval('1; do {} while (false)'), undefined);
        assert.sameValue(eval('var x; 2; for (x of [0]) { 3; break; }'), 3);
        assert.sameValue(eval('var x; 2; for (x of [0]) { break; }'), undefined);
        assert.sameValue(eval('var x; 2; for (x in {}) { 3; }'), undefined);
        "#,
    ));
}

#[test]
fn switch_tracks_fallthrough_and_empty_abrupt_values() {
    assert!(sync_pass(
        r#"
        assert.sameValue(eval('1; switch (0) {}'), undefined);
        assert.sameValue(eval('1; switch (0) { case 0: 2; default: 3; }'), 3);
        assert.sameValue(eval('1; switch (0) { case 0: 2; break; default: 3; }'), 2);
        assert.sameValue(eval('1; switch (0) { case 0: break; default: 3; }'), undefined);
        "#,
    ));
}

#[test]
fn normal_finally_restores_try_or_catch_completion() {
    assert!(sync_pass(
        r#"
        assert.sameValue(eval('1; try { 2; } finally { 3; }'), 2);
        assert.sameValue(eval('1; try {} finally { 3; }'), undefined);
        assert.sameValue(eval('1; try { 2; throw 0; } catch (e) {} finally { 3; }'), undefined);
        assert.sameValue(eval('1; try { throw 0; } catch (e) { 4; } finally { 3; }'), 4);
        "#,
    ));
}

#[test]
fn abrupt_finally_uses_its_own_update_empty_value() {
    assert!(sync_pass(
        r#"
        assert.sameValue(
          eval('99; do { try { 1; } finally { 42; break; -1; } } while (false)'),
          42
        );
        assert.sameValue(
          eval('99; do { try { 1; } finally { break; -1; } } while (false)'),
          undefined
        );
        "#,
    ));
}

#[test]
fn break_and_continue_cross_nested_finally_in_order() {
    assert!(sync_pass(
        r#"
        var log = [];
        var value = eval(`
          99;
          outer: do {
            try {
              try { 7; break outer; }
              finally { log.push('inner'); }
            } finally { log.push('outer'); }
          } while (false)
        `);
        assert.sameValue(value, 7);
        assert.compareArray(log, ['inner', 'outer']);

        log = [];
        value = eval(`
          var i = 0;
          outer: while (i++ < 1) {
            try { 8; continue outer; }
            finally { log.push('continue'); }
          }
        `);
        assert.sameValue(value, 8);
        assert.compareArray(log, ['continue']);
        "#,
    ));
}

#[test]
fn jump_discards_crossed_catch_only_handler() {
    assert!(sync_pass(
        r#"
        outer: {
          try { break outer; }
          catch (unreachable) { throw new Test262Error('stale catch ran'); }
        }
        var caught = false;
        try { throw 1; } catch (e) { caught = e === 1; }
        assert.sameValue(caught, true);
        "#,
    ));
}

#[test]
fn generator_jump_completion_survives_yield_in_finally() {
    assert!(sync_pass(
        r#"
        function* g() {
          outer: while (true) {
            try { break outer; }
            finally { yield 1; }
          }
          return 2;
        }
        var it = g();
        assert.sameValue(it.next().value, 1);
        var done = it.next();
        assert.sameValue(done.value, 2);
        assert.sameValue(done.done, true);
        "#,
    ));
}
