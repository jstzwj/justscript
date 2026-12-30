//! Multi-agent operations exercise independent heaps in the same host process.
use js_engine::{Engine, EngineConfig, ExecutionMode};

fn run_both(script: &str, after_jobs: &str) {
    for mode in [
        ExecutionMode::Interpret,
        #[cfg(feature = "jit")]
        ExecutionMode::Jit,
    ] {
        let mut engine = Engine::new(EngineConfig {
            mode,
            max_steps: 5_000_000,
            jit_threshold: 1,
            ..EngineConfig::default()
        });
        engine.install_test262_harness();
        engine.install_test262_agents(true, true);
        for source in [script, after_jobs] {
            engine
                .run(source)
                .unwrap_or_else(|e| panic!("{mode:?}: {e:?}"));
        }
    }
}

#[test]
fn agents_share_bytes_and_increment_under_contention() {
    run_both(
        r#"
        const host = $262.agent, words = new Int32Array(new SharedArrayBuffer(16));
        for (let i = 0; i < 4; i++) {
            host.start(`
                $262.agent.receiveBroadcast(function(buffer, tag) {
                    let data = new Int32Array(buffer);
                    Atomics.add(data, 0, 1);
                    while (Atomics.load(data, 0) !== 4) Atomics.wait(data, 0, 0, 1);
                    for (let j = 0; j < 3000; j++) Atomics.add(data, 1, 1);
                    $262.gc();
                    $262.agent.report(tag);
                    $262.agent.leaving();
                });
            `);
        }
        host.broadcast(words.buffer, 42);
        for (let n = 0; n < 4; n++) {
            let result;
            while ((result = host.getReport()) == null) host.sleep(1);
            assert.sameValue(result, '42');
        }
        assert.sameValue(Atomics.load(words, 1), 12000);
    "#,
        "",
    );
}

#[test]
fn notify_preserves_fifo_and_unmatched_waits_across_views() {
    run_both(
        r#"
        const buf = new SharedArrayBuffer(24);
        const ints = new Int32Array(buf), big = new BigInt64Array(buf, 8);
        let results = [];
        for (let i = 0; i < 3; i++) {
            Atomics.waitAsync(ints, 2, 0).value.then(status => results.push(i + status));
        }
        assert.sameValue(Atomics.notify(ints, 1), 0);
        assert.sameValue(Atomics.notify(big, 0, 0), 0);
        assert.sameValue(Atomics.notify(big, 0, 1), 1);
        assert.sameValue(Atomics.notify(ints, 2, 10), 2);
        assert.sameValue(Atomics.notify(ints, 2), 0);
        Atomics.waitAsync(big, 1, 0n, 10).value.then(s => results.push(s));
        assert.sameValue(results.length, 0);
    "#,
        "assert.sameValue(results.join(), '0ok,1ok,2ok,timed-out');",
    );
}

#[test]
fn atomic_conversions_precede_the_memory_transaction() {
    run_both(
        r#"
        const a = new Uint8Array(new SharedArrayBuffer(8));
        assert.sameValue(Atomics.add(a,0,{ valueOf(){a[0]=7; return 4;} }), 7);
        assert.sameValue(a[0], 11);
        assert.sameValue(Atomics.compareExchange(a,0,100,{valueOf(){a[0]=100; return 20;}}),100);
        assert.sameValue(a[0], 20);
        let called = false;
        Atomics.compareExchange(a,0,45,{valueOf(){called=true; return 1;}});
        assert.sameValue(called, true);
        const b = new BigUint64Array(a.buffer);
        const large = (1n << 80n) + 123n;
        assert.sameValue(Atomics.store(b, 0, large), large);
        assert.sameValue(Atomics.load(b, 0), 123n);
        assert.throws(TypeError, () => Atomics.add(b,0,42));
    "#,
        "",
    );
}

#[test]
fn closing_the_cluster_interrupts_blocked_and_running_agents() {
    run_both(
        r#"
        const a = $262.agent;
        a.start(`$262.agent.report(1); $262.agent.receiveBroadcast(() => {});`);
        a.start(`
            const words = new Int32Array(new SharedArrayBuffer(4));
            $262.agent.report(2);
            Atomics.wait(words, 0, 0);
        `);
        // Wait for both blockers before starting the busy worker. A hot
        // empty loop can otherwise exhaust the worker's budget while a
        // sibling thread is still initializing. A worker's own reports
        // are FIFO, so the ready message precedes any subsequent fault.
        let seen = 0;
        while (seen !== 3) {
            let r = a.getReport();
            if (r == null) a.sleep(1);
            else seen |= 1 << (Number(r)-1);
        }
        a.start(`$262.agent.report(3); for(;;) {}`);
        let running;
        while ((running = a.getReport()) == null) a.sleep(1);
        assert.sameValue(running, "3");
    "#,
        "",
    );
}

#[test]
fn worker_fault_is_reported_after_prior_messages() {
    run_both(
        r#"
        const host = $262.agent;
        host.start(`$262.agent.report("ready"); for (;;) {}`);
        let r;
        while ((r = host.getReport()) == null) host.sleep(1);
        assert.sameValue(r, "ready");
        let message;
        try {
            while (host.getReport() == null) host.sleep(1);
        } catch (error) {
            message = error.message;
        }
        assert.sameValue(message.includes("step budget exceeded"), true);
        "#,
        "",
    );
}
