//! Permanent regression test for the test262 harness (`Test262Error` /
//! `assert` / `$DONE`) shipped by `install_test262_harness`. This is the
//! standalone gate for the harness fix that back-links
//! `Test262Error.prototype.constructor = Test262Error`, so the fix's commit is
//! independently verifiable WITHOUT pulling in the for-await-of / async-iteration
//! machinery (those live in `for_await.rs`).

use js_engine::Engine;

/// Run a script whose async work calls `$DONE()` on success or `$DONE(error)`
/// on failure. Returns `true` only when the async test completed without
/// reporting an error (the contract holds). The harness machinery (`$DONE`)
/// drains the microtask queue, so each test drives the async function to
/// completion inside `engine.execute`.
fn async_pass(src: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    engine.execute(src);
    engine.test262_done_called() && engine.test262_done_error().is_none()
}

/// `(new Test262Error()).constructor === Test262Error` — the harness installs
/// the `prototype.constructor` back-link so an instance's `.constructor`
/// resolves to the Test262Error constructor (not `Object`, which it would be
/// without the link since `%Test262ErrorPrototype%` has no own `constructor`).
/// Many `assert.sameValue(e.constructor, Test262Error)` tests depend on this.
#[test]
fn test262_error_prototype_constructor_identity() {
    assert!(async_pass(
        "assert.sameValue((new Test262Error()).constructor, Test262Error);\n\
         assert.sameValue((new Test262Error('x')).constructor, Test262Error);\n\
         var e = null;\n\
         try { throw new Test262Error('boom'); } catch (x) { e = x; }\n\
         assert.sameValue(e.constructor, Test262Error);\n\
         $DONE();"
    ));
}

#[test]
fn host_hooks_preserve_async_flag_through_first_script() {
    for asynchronous in [false, true] {
        let mut engine = Engine::default_interpreter();
        engine.install_test262_host(asynchronous);
        let expected = if asynchronous { "function" } else { "undefined" };
        engine.run(&format!(r#"
            if (typeof $262 !== "object" || typeof assert !== "undefined" ||
                typeof Test262Error !== "undefined" || typeof $DONE !== "{expected}") {{
                throw new Error("host hooks overwritten during initialization");
            }}
        "#)).unwrap();
    }
}

#[test]
fn assert_throws_checks_constructor_identity_across_realms() {
    assert!(async_pass(r#"
        const other = $262.createRealm().global;
        assert.throws(Test262Error, () => {
            assert.throws(TypeError, () => { throw new other.TypeError(); });
        });
        assert.throws(other.TypeError, () => { throw new other.TypeError(); });
        const noCtor = other.eval("() => {}");
        assert.throws(TypeError, () => new noCtor());
        const badReturn = other.eval("(class extends Object { constructor() { return 1; } })");
        const noThis = other.eval("(class extends Object { constructor() {} })");
        assert.throws(TypeError, () => new badReturn());
        assert.throws(ReferenceError, () => new noThis());
        $DONE();
    "#));
}
