//! Side effects across collection operations, bound calls and changes of object layout.
use js_engine::{Engine, EngineConfig, ExecutionMode, ExecutionOutcome};

fn check(source: &str) {
    for mode in [ExecutionMode::Interpret, ExecutionMode::Jit] {
        if mode == ExecutionMode::Jit && !cfg!(feature = "jit") {
            continue;
        }
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..Default::default()
        });
        engine.install_test262_harness();
        let result = engine.execute(source);
        assert!(
            matches!(result, ExecutionOutcome::Completed(_)),
            "{mode:?} {result:?}"
        );
    }
}

#[test]
fn repeating_empty_strings_still_converts_and_validates_the_count() {
    check(r#"
        let calls = 0;
        assert.sameValue("".repeat({valueOf(){ calls++; return Number.MAX_VALUE; }}), "");
        assert.sameValue(calls, 1);
        assert.throws(RangeError, () => "".repeat(Infinity));
        assert.throws(RangeError, () => "".repeat(-1));
        assert.throws(TypeError, () => "".repeat(1n));
        assert.sameValue("x".repeat(-0.9), "");
        assert.sameValue("a\uD800".repeat(5), "a\uD800a\uD800a\uD800a\uD800a\uD800");
    "#);
}

#[test]
fn enumeration_boxes_once_and_observes_inherited_keys_on_primitives() {
    check(r#"
        let names = [];
        Object.defineProperties(String.prototype, {
            extra: {value: 42, enumerable: true, configurable: true},
            late: {value: 99, enumerable: true, configurable: true},
            3: {value: 7, enumerable: true, configurable: true},
        });
        for (const key in "💧") {
            names.push(key);
            delete String.prototype.late;
        }
        assert.compareArray(names, ["0", "1", "3", "extra"]);
        assert.sameValue("💧"[3], 7);
        assert.sameValue(delete "💧"[1], false);
        assert.sameValue(delete "💧"["01"], true);
        assert.sameValue(delete "💧".length, false);
        assert.throws(TypeError, () => { "use strict"; delete "💧"[0]; });
        assert.sameValue(delete "💧"[3], true);
        Number.prototype.extra = 1;
        let log = "";
        for (let key in 123) log += key;
        for (let key in null) log += key;
        assert.sameValue(log, "extra");
        assert.throws(TypeError, () => "0" in "abc");
    "#);
}

#[test]
fn sloppy_eval_distinguishes_catch_parameters_block_functions_and_outer_vars() {
    check(r#"
        var x = "global";
        function caller() {
            try { throw 8; } catch (x) {
                eval("var x = 42");
                assert.sameValue(x, 42);
            }
            assert.sameValue(x, undefined);
            x = 3;
            eval("{ function later(){} }");
            const later = 4;
            eval("var q; assert.sameValue(delete q, true);"
                + "{ function q(){return 9;} assert.sameValue(delete q, false); }");
            return x + later + q();
        }
        assert.sameValue(caller(), 16);
        assert.sameValue(x, "global");
        function reuse(x) {
            try { throw 7; } catch (x) { eval("var x = 2"); }
            return x;
        }
        assert.sameValue(reuse(8), 8);
    "#);
}

#[test]
fn labelled_block_functions_follow_declaration_order() {
    check(r#"
        function f() {
            const r = before();
            first: second: function before() { return 6; }
            { assert.sameValue(g(), 5); function g() { return 2; } third: function g() { return 5; } }
            return r * g();
        }
        assert.sameValue(f(), 30);
        assert.sameValue(eval("{ g(); a: b: function g(){ return 7; } }"), 7);
    "#);
}

#[test]
fn guarded_math_wrappers_recheck_the_target_and_convert_once() {
    check(r#"
        let calls = 0;
        function root(x) { return Math.sqrt(x); }
        let receiver = {root};
        for (let i = 0; i < 600; ++i) assert.sameValue(receiver.root(4), 2);
        assert.sameValue(receiver.root(-0), -0);
        assert.sameValue(receiver.root(-1), NaN);
        assert.sameValue(receiver.root({ valueOf() { ++calls; return 9; } }), 3);
        assert.throws(TypeError, () => receiver.root(1n));
        let sqrt = Math.sqrt;
        Math.sqrt = sqrt.bind(Math, 25);
        assert.sameValue(receiver.root(16), 5);
        Math.sqrt = new Proxy(sqrt, {apply() { ++calls; return 42; }});
        assert.sameValue(receiver.root(16), 42);
        Object.defineProperty(Math, 'sqrt', { get() { ++calls; return Math.ceil; } });
        assert.sameValue(receiver.root(3.5), 4);
        assert.sameValue(calls, 3);
    "#);
}

#[test]
fn failed_step_and_failed_consumer_have_different_close_rules() {
    check(
        r#"
        for (let key of ['done', 'value']) {
            let closed = 0;
            const source = {
                [Symbol.iterator]() { return this },
                next() {
                    return Object.defineProperty({}, key, { get() { throw new RangeError } });
                },
                return() { ++closed; return {} }
            };
            for (let use of [
                x => Array.from(x), x => new Map(x), x => new Set(x),
                x => Object.fromEntries(x), x => Object.groupBy(x, Boolean),
                x => Uint8Array.from(x), x => Math.sumPrecise(x),
                x => Iterator.from(x).filter(Boolean).next(),
            ]) {
                assert.throws(RangeError, () => use(source));
                assert.sameValue(closed, 0);
            }
        }
        let closed = 0;
        let source = {
            [Symbol.iterator]() { return this },
            next() { return { value: 3 } },
            return() { ++closed; throw new TypeError }
        };
        const throwingKey = { toString() { throw new RangeError } };
        assert.throws(RangeError, () => Object.groupBy(source, () => throwingKey));
        assert.sameValue(closed, 1);
        assert.throws(SyntaxError, () => Map.groupBy(source, () => { throw new SyntaxError }));
        assert.sameValue(closed, 2);
    "#,
    );
}

#[test]
fn iterator_from_observes_prototype_and_forwards_raw_results() {
    check(
        r#"
        let probes = 0;
        const proxy = new Proxy({
            next() { return 12 },
            return() { return 14 },
        }, { getPrototypeOf() { probes++; return null } });
        const it = Iterator.from(proxy);
        assert.sameValue(probes, 1);
        assert.sameValue(it.next(), 12);
        assert.sameValue(it.return(), 14);
    "#,
    );
}

#[test]
fn bound_calls_keep_the_original_target_and_observable_traps() {
    check(
        r#"
        let trace = '';
        function F(a,b,c) {
            if (new.target) { this.target = new.target; this.n = a+b+c; return }
            return this.n + a*100 + b*10 + c;
        }
        const first = F.bind({n: 4}, 1);
        const second = first.bind({n: 40}, 2);
        assert.sameValue(second(3), 127);
        let o = new second(3);
        assert.sameValue(o.n, 6);
        assert.sameValue(o.target, F);
        const proxy = new Proxy(second, {
            getPrototypeOf(t) { trace += 'p'; return Reflect.getPrototypeOf(t) },
            get(t,k) { trace += k; return Reflect.get(t,k) },
            apply(t,r,args) { trace += 'a'; return Reflect.apply(t,r,args) }
        });
        const last = Function.prototype.bind.call(proxy, null, 7);
        assert.sameValue(trace, 'plengthname');
        assert.sameValue(last(), 131);
        assert.sameValue(trace, 'plengthnamea');
    "#,
    );
}

#[test]
fn set_operations_observe_live_mutation_and_close_errors() {
    check(
        r#"
        for (const op of ['union', 'symmetricDifference']) {
            let s = new Set([1,2]);
            let other = { size: 0, has() {}, keys() {
                return { get next() { s.clear(); s.add(3); return () => ({done: true}) } };
            }};
            assert.sameValue([...s[op](other)].join(','), '3');
        }
        let s = new Set([1,2,3]), seen = [];
        let result = s.intersection({ size: 5, keys() {}, has(x) {
            seen.push(x);
            if (x === 1) { s.delete(2); s.add(4); }
            return true;
        }});
        assert.sameValue(seen.join(','), '1,3,4');
        assert.sameValue([...result].join(','), '1,3,4');
        assert.throws(RangeError, () => s.isSupersetOf({ size: 1, has() {}, keys() {
            return { next() { return {value: 7} }, return() { throw new RangeError } };
        }}));
    "#,
    );
}

#[test]
fn changing_storage_preserves_the_order_of_surviving_keys() {
    check(
        r#"
        for (const op of ['delete', 'freeze', 'accessor', 'extend']) {
            let o = {}, names = [];
            for (let i = 0; i < 16; i++) {
                let name = 'label' + (31 - i);
                names.push(name);
                o[name] = i;
            }
            if (op === 'delete') { delete o.label23; names.splice(8,1); }
            if (op === 'freeze') Object.freeze(o);
            if (op === 'accessor') Object.defineProperty(o, 'label23', {get() {return 99}});
            if (op === 'extend') {
                for (let i = 0; i < 35; i++) { names.push('more' + i); o['more' + i] = i; }
            }
            assert.sameValue(Reflect.ownKeys(o).join(','), names.join(','));
        }
    "#,
    );
}

#[test]
fn typed_views_read_internal_lengths_after_coercion() {
    check(
        r#"
        let buffer = new ArrayBuffer(2, {maxByteLength: 8});
        let v = new Uint8Array(buffer);
        Object.defineProperty(v, 'length', {get() {throw 42}});
        let iterator = v.values();
        assert.sameValue(iterator.next().value, 0);
        v.set([4,5], {valueOf() {buffer.resize(3); return 1}});
        assert.sameValue(iterator.next().value, 4);
        assert.sameValue(iterator.next().value, 5);
        assert.sameValue(iterator.next().done, true);
        let target = new Proxy(function() {}, { get() { throw new SyntaxError } });
        assert.throws(SyntaxError, () => Reflect.construct(Uint8Array,
            [buffer, {valueOf() {throw 42}}], target));
    "#,
    );
}

#[test]
fn with_falls_back_to_the_live_lexical_binding_at_each_site() {
    check(
        r#"
        var x = 10;
        let obj = {x: 99, f: 0, [Symbol.unscopables]: {x: true, f: true}};
        {
            let x = 4;
            let f = () => x;
            with (obj) {
                assert.sameValue(x, 4);
                assert.sameValue(typeof f, "function");
                assert.sameValue(f(), 4);
                assert.sameValue(delete x, false);
                x += 5;
                x = f() + 1;
            }
            assert.sameValue(x, 10);
        }
        {
            let x = 'local';
            with (obj) {
                assert.sameValue(x, 'local');
                obj[Symbol.unscopables].x = false;
                x = 42;
            }
            assert.sameValue(x, 'local');
        }
        assert.sameValue(obj.x, 42);
        assert.sameValue(x, 10);
    "#,
    );
}

#[test]
fn global_assignment_rechecks_descriptor_and_keeps_the_reference() {
    check(
        r#"
        globalThis.observable = 0;
        function add(f) { observable += f() }
        for (let i = 0; i < 220; ++i) add(() => 1);
        let calls = 0, stored;
        add(() => {
            Object.defineProperty(globalThis, 'observable', {
                configurable: true, get() { throw 42 },
                set(v) { ++calls; stored = v }
            });
            return 2;
        });
        assert.sameValue(calls, 1);
        assert.sameValue(stored, 222);
        Object.defineProperty(globalThis, 'observable', {configurable: true, value: 4, writable: true});
        function strict(f) { 'use strict'; observable = f() }
        assert.throws(ReferenceError, () => strict(() => {
            delete globalThis.observable;
            return 6;
        }));
        globalThis.observable = 7;
        const iter = (function* () { observable += yield 1 })();
        iter.next();
        Object.defineProperty(globalThis, 'observable', {
            set(v) { ++calls; stored = v }
        });
        iter.next(8);
        assert.sameValue(calls, 2);
        assert.sameValue(stored, 15);
    "#,
    );
}

#[test]
fn binding_a_wrapped_function_preserves_its_realm_boundary() {
    check(
        r#"
        const realm = new ShadowRealm();
        const call = realm.evaluate('(fn, arg) => fn(arg)');
        const wrapped = call.bind(null, value => value).bind(null);
        const checked = realm.evaluate('fn => Object.getPrototypeOf(fn) === Function.prototype');
        const result = realm.evaluate('() => ({})').bind(null);
        $262.gc();
        assert.sameValue(checked.bind(null)(() => {}), true);
        assert.sameValue(wrapped(42), 42);
        assert.throws(TypeError, () => wrapped({}));
        assert.throws(TypeError, () => result());
        assert.throws(TypeError, () => { new wrapped() });
    "#,
    );
}

#[test]
fn math_coercions_use_number_hint_once_and_in_order() {
    check(
        r#"
        let calls = [];
        function input(key) {
            return { [Symbol.toPrimitive](hint) { calls.push(key + ':' + hint); return 0.5 } };
        }
        for (const fn of [Math.sin, Math.exp, Math.acos, Math.asin, Math.atan, Math.cos, Math.log]) {
            calls = [];
            assert.sameValue(fn(input('x')), fn(0.5));
            assert.compareArray(calls, ['x:number']);
        }
        calls = [];
        assert.sameValue(Math.atan2(input('y'), input('x')), Math.atan2(0.5, 0.5));
        assert.compareArray(calls, ['y:number', 'x:number']);
        assert.sameValue(Math.atanh(-0), -0);
        assert.sameValue(Math.atanh(-0.999999), -Math.atanh(0.999999));
        assert.throws(TypeError, () => Math.cos(1n));
        assert.throws(TypeError, () => Math.log(Symbol()));
    "#,
    );
}

#[test]
fn json_parse_preserves_tokens_utf16_and_container_identity() {
    check(
        r#"
        for (const input of ['01', '-01', '1.', '.5', '1e', '1e+', '-', '{x":2}', '[1,]', '{"k":1,}']) {
            assert.throws(SyntaxError, () => JSON.parse(input));
            assert.throws(SyntaxError, () => JSON.rawJSON(input));
        }
        const lone = String.fromCharCode(0xd800);
        assert.sameValue(JSON.parse('"' + lone + '"'), lone);
        assert.sameValue(JSON.parse('"\\ud800"'), lone);
        assert.sameValue(JSON.parse('"\\ud83e\\udd80"'), '🦀');
        assert.sameValue(JSON.stringify([1e20, -0, 1e-9]), '[100000000000000000000,0,1e-9]');
        assert.sameValue(Object.isFrozen(JSON.rawJSON('1')), true);

        const sources = [];
        const value = JSON.parse('{"a":1,"a":2e+3,"b":{"x":3},"c":-0,"d":"a","__proto__":1}', function(k,v,ctx) {
            if (k === 'a') {
                this.b = { x: 3 };
                this.c = 0;
                this.d = 'a';
                $262.gc();
            }
            sources.push(ctx.source);
            return v;
        });
        assert.sameValue(Object.getPrototypeOf(value), Object.prototype);
        assert.sameValue(Object.hasOwn(value, '__proto__'), true);
        assert.sameValue(value.__proto__, 1);
        assert.compareArray(sources, ['2e+3', undefined, undefined, undefined, '"a"', '1', undefined]);
    "#,
    );
}

#[test]
fn json_reviver_observes_proxy_traps_and_uses_an_explicit_stack() {
    check(
        r#"
        let count = 0;
        const text = '['.repeat(2500) + '4' + ']'.repeat(2500);
        const value = JSON.parse(text, function(k, v) { ++count; return v });
        assert.sameValue(count, 2501);
        assert.sameValue(Array.isArray(value), true);
        assert.throws(RangeError, () => JSON.parse('[1,2]', function (k, v) {
            if (k === '0') this[1] = this;
            return v;
        }));
        assert.throws(SyntaxError, () => JSON.parse('[1,2]', function (k, v) {
            if (k === '0') this[1] = new Proxy({x: 1}, {
                getOwnPropertyDescriptor() { throw new SyntaxError }
            });
            return v;
        }));
        let calls = 0;
        const obj = JSON.parse('[1,2]', new Proxy(function(k,v) {
            if (k === '0') this[1] = new Proxy({x: 1}, {
                defineProperty() { ++calls; return false }
            });
            return k === 'x' ? 9 : v;
        }, {}));
        assert.sameValue(obj[1].x, 1);
        assert.sameValue(calls, 1);
    "#,
    );
}

#[test]
fn inferred_names_follow_property_keys_and_identifier_grammar() {
    check(
        r#"
        const symbol = Symbol('s');
        let converted = 0;
        const key = { toString() { ++converted; return 'computed' } };
        class C {
            "constructor"() { this.done = true }
            [key] = () => 17;
            [symbol] = function() {};
            2 = function named() {};
            1e20 = () => 1;
            static [0] = async () => 2;
            static async 0x10000000000000001n() {}
            get 1() { return 1 }
        }
        const first = new C(), second = new C();
        assert.sameValue(converted, 1);
        assert.sameValue(first.done, true);
        assert.sameValue(first.computed.name, 'computed');
        assert.sameValue(second[symbol].name, '[s]');
        assert.sameValue(first[2].name, 'named');
        assert.sameValue(first[1e20].name, '100000000000000000000');
        assert.sameValue(C[0].name, '0');
        assert.sameValue(C[18446744073709551617n].name, '18446744073709551617');
        assert.sameValue(Object.getOwnPropertyDescriptor(C.prototype, '1').get.name, 'get 1');
        const x = { 1e20: 42, 1e-7: true, 1e21: 3, async 2n(){}, [8]: () => 1 };
        assert.sameValue(x['100000000000000000000'], 42);
        assert.sameValue(x['1e-7'], true);
        assert.sameValue(x['1e+21'], 3);
        assert.sameValue(x[2].name, '2');
        assert.sameValue(x[8].name, '8');
        let a, b;
        (a) ??= () => 1;
        b ||= function() {};
        x.f ||= () => 1;
        assert.sameValue(a.name, '');
        assert.sameValue(b.name, 'b');
        assert.sameValue(x.f.name, '');
        for (var initial = () => 1 in {}) {}
        assert.sameValue(initial.name, 'initial');
    "#,
    );
}

#[test]
fn nested_global_references_survive_suspension_and_gc() {
    check(
        r#"
        globalThis.outerKey = 10;
        globalThis.innerKey = 20;
        function* update() {
            outerKey += (innerKey += yield 1);
            outerKey += yield 2;
        }
        const iter = update();
        assert.sameValue(iter.next().value, 1);
        $262.gc();
        assert.sameValue(iter.next(3).value, 2);
        assert.sameValue(innerKey, 23);
        assert.sameValue(outerKey, 33);
        let out = 0;
        Object.defineProperty(globalThis, 'outerKey', { set(v) { out = v } });
        $262.gc();
        assert.sameValue(iter.next(9).done, true);
        assert.sameValue(out, 42);
    "#,
    );
}

#[test]
fn eval_keeps_grouped_references_and_promotes_live_frame_slots() {
    check(
        r#"
        var marker="global";
        function test(arg) {
            let marker="local", n=1;
            const f=(((eval)))("()=>++n");
            const before=(eval)(...["marker"]);
            n=arg;
            const next=f();
            const indirect=(0,eval)("marker");
            const optional=(eval)?.("marker");
            const conditional=(true ? eval : null)("marker");
            return [before,next,n,indirect,optional,conditional].join(",");
        }
        for (let i=0; i<64; ++i) {
            assert.sameValue(test(i), ["local",i+1,i+1,"global","global","global"].join(","));
        }
        function useOther(eval) { let local=3; return (eval)("local") }
        assert.sameValue(useOther(x=>x), "local");
        "#,
    );
}

#[test]
fn nested_direct_eval_uses_the_enclosing_constructor_environment() {
    check(
        r#"
        assert.throws(SyntaxError, () => eval("new.target"));
        function ordinary() {
            const target=new.target;
            return () => [eval("new.target"),eval("eval('new.target')"),target];
        }
        for(const v of ordinary()()) assert.sameValue(v,undefined);
        for(const v of (new ordinary())()) assert.sameValue(v,ordinary);
        let initialized=0;
        class Base {constructor(v){this.x=v}}
        class Derived extends Base {
            #count=++initialized;
            constructor(v) {
                assert.sameValue(eval("17"),17);
                assert.throws(SyntaxError,()=>eval("if ("));
                assert.throws(ReferenceError,()=>eval("this"));
                let before=eval("()=>this");
                let make=()=>eval("eval('super(v)')");
                const made=make();
                assert.sameValue(made,this);
                assert.sameValue(before(),this);
                assert.sameValue(this.#count,1);
                assert.sameValue(this.x,v);
                assert.throws(ReferenceError,()=>eval("super()"));
                assert.sameValue(initialized,1);
            }
        }
        new Derived(41);
        function plain(){ return eval("super()") }
        assert.throws(SyntaxError,plain);
        "#,
    );
}

#[test]
fn with_objects_observe_only_names_outside_their_lexical_scope() {
    check(
        r#"
        let read,run;
        const outer=new Proxy({},{
            has(t,k){ if (k==="x"||k==="f") throw "hidden lookup"; return false }
        });
        with(outer){
            let x=40;
            let f=function(){"use strict";return this===undefined?2:-5};
            read=()=>x;
            run=function(o){
                with(o){
                    const first=eval("x");
                    x+=f();
                    const next=eval("eval('x')");
                    const type=typeof x;
                    const removed=delete x;
                    return [first,next,type,removed].join(",");
                }
            };
        }
        assert.sameValue(run({}),"40,42,number,false");
        assert.sameValue(read(),42);
        const inner={x:4,f(){return this.x}};
        assert.sameValue(run(inner),"4,8,number,true");
        assert.sameValue("x" in inner,false);
        inner.x=12;
        inner[Symbol.unscopables]={x:true,f:true};
        assert.sameValue(run(inner),"42,44,number,false");
        assert.sameValue(inner.x,12);
        assert.sameValue(read(),44);
        "#,
    );
}
