//! Coercion, observable property access and job ordering on builtin paths.
use js_engine::{Engine, EngineConfig, ExecutionMode};

fn check(script: &str, after_jobs: &str) {
    for mode in [
        ExecutionMode::Interpret,
        #[cfg(feature = "jit")]
        ExecutionMode::Jit,
    ] {
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..Default::default()
        });
        engine.install_test262_harness();
        for src in [script, after_jobs] {
            engine
                .run(src)
                .unwrap_or_else(|e| panic!("{mode:?}: {e:?}"));
        }
    }
}

#[test]
fn bigint_truncation_respects_operand_order_sign_and_width() {
    check(
        r#"
        let seen = '';
        const width = { valueOf() { seen += 'w'; return 65; } };
        const operand = { valueOf() { seen += 'v'; return '18446744073709551616'; } };
        assert.sameValue(BigInt.asIntN(width, operand), -18446744073709551616n);
        assert.sameValue(seen, 'wv');
        assert.sameValue(BigInt.asIntN(2**52, -17n), -17n);
        assert.sameValue(BigInt.asUintN(64, -1n), 18446744073709551615n);
        assert.throws(TypeError, () => BigInt.asUintN(0, 0));
        assert.throws(TypeError, () => BigInt.asIntN(128, Object(42)));
        assert.throws(RangeError, () => BigInt.asIntN(-1, operand));
        assert.sameValue(seen, 'wv');
    "#,
        "",
    );
}

#[test]
fn proxy_get_checks_the_descriptor_after_running_the_trap() {
    check(
        r#"
        const target = {};
        const proxy = new Proxy(target, {
            get(o,k) {
                Object.defineProperty(o,k,{value:-0,writable:false,configurable:false});
                return 0;
            }
        });
        assert.throws(TypeError, () => proxy.x);
        const noGet = Object.defineProperty({}, 'x', {get:undefined, configurable:false});
        assert.throws(TypeError, () => new Proxy(noGet,{get(){return 42;}}).x);
        const {revoke} = Proxy.revocable({}, {});
        assert.sameValue(Object.getPrototypeOf(revoke), Function.prototype);
        revoke();
        revoke();
    "#,
        "",
    );
}

#[test]
fn async_iterators_are_acquired_once_and_keyed_promises_keep_null_prototypes() {
    check(
        r#"
        let log = '', completed = 0;
        const source = {
            get [Symbol.asyncIterator]() { log += 'a'; return undefined; },
            get [Symbol.iterator]() { log += 's'; return () => [Promise.resolve(21)].values(); }
        };
        Array.fromAsync(source, x => x * 2).then(result => {
            if (result[0] === 42 && log === 'as') completed++;
        });
        for (const p of [Promise.allKeyed({}), Promise.allSettledKeyed({})]) {
            p.then(o => { if (Object.getPrototypeOf(o) === null) completed++; });
        }
        assert.sameValue(completed, 0);
    "#,
        "assert.sameValue(log,'as'); assert.sameValue(completed,3);",
    );
}

#[test]
fn calendar_fields_are_observed_in_order_and_resolved_in_the_selected_calendar() {
    check(
        r#"
        const reads = [];
        const fields = new Proxy({calendar:"gregory", day:1, era:"bce", eraYear:1, month:1},
           {get(o,k){ reads.push(k); return o[k]; }});
        if (Temporal.PlainDate.from(fields).year !== 0 ||
            reads.join() !== "calendar,day,era,eraYear,month,monthCode,year")
            throw new Error(reads.join());
        const date = Temporal.PlainDate.from({calendar:"hebrew", year:5784, month:13, day:1},
                                             {overflow:"reject"});
        if (date.month !== 13 || date.monthCode !== "M12") throw new Error("leap year");
        if (Temporal.PlainYearMonth.from(date).calendarId !== "hebrew") throw new Error("calendar");
        const iso = Temporal.PlainDate.from({year:2020, month:1, day:1, get era(){ throw "era"; }});
        if (iso.year !== 2020) throw new Error("ISO");
        "#,
        r#"
        const dst = Temporal.ZonedDateTime.from("2000-04-02T12:00:00[America/Vancouver]");
        if (dst.with({hour:2, minute:30}).hour !== 3) throw new Error("DST gap");
        "#,
    );
}
