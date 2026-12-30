//! Legacy script semantics must also hold after the first call has been compiled.
use js_engine::{Engine, EngineConfig, ExecutionMode};

fn check(source: &str) {
    for mode in [
        ExecutionMode::Interpret,
        #[cfg(feature = "jit")]
        ExecutionMode::Jit,
    ] {
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..EngineConfig::default()
        });
        engine.install_test262_harness();
        engine
            .run(source)
            .unwrap_or_else(|e| panic!("{mode:?}: {e:?}"));
    }
}

#[test]
fn lexical_function_and_outer_var_are_distinct_bindings() {
    check(
        r#"
        function run(enter) {
            let outer = () => fn;
            assert.sameValue(outer(), undefined);
            if (enter) {
                assert.sameValue(fn(), 1);
                fn = () => 2;
                assert.sameValue(outer(), undefined);
                function fn() { return 1; }
                assert.sameValue(outer()(), 2);
                fn = () => 3;
                assert.sameValue(outer()(), 2);
            }
            return outer();
        }
        assert.sameValue(run(false), undefined);
        assert.sameValue(run(true)(), 2);
        function blocked(x) {
            { function x() {} }
            for (let y of [41]) {
                { function y() {} }
                assert.sameValue(y, 41);
            }
            assert.throws(ReferenceError, () => y);
            return x;
        }
        assert.sameValue(blocked(42), 42);
    "#,
    );
}

#[test]
fn eval_closes_over_active_lexical_and_catch_environments() {
    check(
        r#"
        try { throw 40; }
        catch (error) {
            let offset = 1;
            eval('function read() { return error + offset; }');
            offset++;
        }
        assert.sameValue(read(), 42);
        let seen = '';
        for (var key = (seen += 'a') in (seen += 'b', {})) seen += 'c';
        assert.sameValue(seen, 'ab');
        assert.sameValue(key, 'a');
    "#,
    );
}

#[test]
fn falsy_host_object_is_callable_but_is_not_nullish() {
    check(
        r#"
        const value = $262.IsHTMLDDA;
        function check(x) {
            return !x && x == null && undefined == x && x !== null && x !== undefined &&
                typeof x === 'undefined' && (x ?? 1) === x && x?.('') === null;
        }
        for (let i = 0; i < 300; i++) assert.sameValue(check(value), true);
        for (const wrapper of [new Proxy(value, {}), Function.prototype.bind.call(value, null)]) {
            assert.sameValue(typeof wrapper, 'function');
            assert.sameValue(Boolean(wrapper), true);
            assert.sameValue(wrapper == null, false);
            assert.sameValue(wrapper(), null);
        }
    "#,
    );
}

#[test]
fn legacy_escapes_use_whole_pattern_capture_count() {
    check(
        r#"
        for (const [re, s] of [[/\1(a)/, 'a'], [/\400/, ' 0'], [/\777/, '?7'],
               [/[\c1]/, '\x11'], [/\c/, '\\c'], [/\8/, '8'], [/\18/, '\x018'],
               [/(a)\1/, 'aa'], [/\999999999999999999999/, '999999999999999999999']]) {
            assert.sameValue(re.exec(s)[0], s);
            assert.sameValue(new RegExp(re.source).exec(s)[0], s);
        }
        assert.throws(SyntaxError, () => new RegExp('\\400', 'u'));
        assert.throws(SyntaxError, () => new RegExp('\\2(a)', 'u'));
    "#,
    );
}

#[test]
fn recompilation_observes_the_specified_commit_order() {
    check(
        r#"
        let r = /old/g, arg = /new/i;
        r.lastIndex = 2;
        Object.defineProperty(arg, 'source', {get() { throw 0; }});
        assert.throws(SyntaxError, () => r.compile('['));
        assert.sameValue(r.source, 'old');
        assert.sameValue(r.lastIndex, 2);
        assert.sameValue(r.compile(arg), r);
        assert.sameValue(r.lastIndex, 0);
        assert.sameValue(r.test('NEW'), true);
        Object.defineProperty(r, 'lastIndex', {writable: false});
        assert.throws(TypeError, () => r.compile('changed', 'm'));
        assert.sameValue(r.source, 'changed');
        assert.sameValue(r.flags, 'm');
        assert.sameValue(r.test('changed'), true);
        class Derived extends RegExp {}
        assert.throws(TypeError, () => new Derived('a').compile('b'));
        const other = $262.createRealm().global.RegExp;
        assert.throws(TypeError, () => RegExp.prototype.compile.call(new other('x'), 'y'));
        assert.sameValue(Date.prototype.toGMTString, Date.prototype.toUTCString);
    "#,
    );
}

#[test]
fn recreated_block_cells_and_rebound_intrinsics_remain_live() {
    check(
        r#"
        const saved = eval;
        const reads = [];
        for (let i = 0; i < 3; i++) {
            let x = i;
            reads.push(eval('() => x'));
            x += 10;
        }
        assert.sameValue(reads.map(f => f()).join(','), '10,11,12');
        function again(x) { return eval('x'); }
        eval = s => 'changed';
        assert.sameValue(again(1), 'changed');
        Object.defineProperty(globalThis, 'eval', {
            configurable: true, get() { throw new RangeError(); }
        });
        assert.throws(RangeError, () => again(0));
        assert.throws(RangeError, () => typeof eval);
        delete globalThis.eval;
        assert.sameValue(typeof eval, 'undefined');
        assert.throws(ReferenceError, () => again(0));
        globalThis.eval = saved;
        assert.sameValue(again(42), 42);
    "#,
    );
}

#[test]
fn tail_calls_transfer_results_while_preserving_handlers_and_closures() {
    check(
        r#"
        'use strict';
        let count = 0;
        function left(n, read) { return n ? right(n-1, read || (() => n)) : read(); }
        function right(n, read) { return left(n-1,read); }
        function fail(n) { if (!n) throw 42; return fail(n-1); }
        function guarded(n) {
            try { return fail(n); }
            catch (e) { return e; }
            finally { count++; }
        }
        assert.sameValue(left(8000, null), 8000);
        assert.sameValue(guarded(8000), 42);
        assert.sameValue(count, 1);
        function keep() {
            using resource = { [Symbol.dispose]() { count++; } };
            return left(3000, null);
        }
        assert.sameValue(keep(), 3000);
        assert.sameValue(count, 2);
    "#,
    );
}

#[test]
fn function_source_uses_the_exact_original_token_range() {
    check(
        r#"
        const s = Function.prototype.toString;
        const f = ((a) /* arrow */ => (a + 1));
        assert.sameValue(s.call(f), '(a) /* arrow */ => (a + 1)');
        class C { static /* ignored */ m /* comment */ () {} }
        assert.sameValue(s.call(C), 'class C { static /* ignored */ m /* comment */ () {} }');
        assert.sameValue(s.call(C.m), 'm /* comment */ () {}');
        const privateSource = eval('(function(){/*\ud800*/})');
        assert.sameValue(s.call(privateSource), 'function(){/*\ud800*/}');
        assert.sameValue(Object.getPrototypeOf(Array.prototype.map), Function.prototype);
        assert.sameValue(s.call(f.bind(null)).includes('[native code]'), true);
        assert.sameValue(s.call(new Proxy(f, {})).includes('[native code]'), true);
    "#,
    );
}
