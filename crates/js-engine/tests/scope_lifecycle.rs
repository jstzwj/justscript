//! Environment lifetime gates whose closures distinguish adjacent lexical
//! records with the same source binding name.

use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn c_style_for_creates_an_environment_before_the_first_test() {
    assert!(sync_pass(
        r#"
var before, test, body, increment;
var run = true;
for (
  let value = 'initial', _ = before = function() { return value; };
  run && (value = 'iteration', test = function() { return value; });
  increment = function() { return value; }
) {
  body = function() { return value; };
  run = false;
}
assert.sameValue(before(), 'initial');
assert.sameValue(test(), 'iteration');
assert.sameValue(body(), 'iteration');
assert.sameValue(increment(), 'iteration');
"#,
    ));
}

#[test]
fn catch_parameter_and_body_use_distinct_lexical_environments() {
    assert!(sync_pass(
        r#"
var parameterProbe, bodyProbe;
let value = 'outer';
try {
  throw [];
} catch ([_ = parameterProbe = function() { return value; }]) {
  bodyProbe = function() { return value; };
  let value = 'body';
}
assert.sameValue(parameterProbe(), 'outer');
assert.sameValue(bodyProbe(), 'body');
"#,
    ));
}
