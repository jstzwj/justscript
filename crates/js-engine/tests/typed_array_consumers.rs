use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn typed_array_searches_use_snapshot_length_and_live_elements() {
    assert!(pass(
        r#"
        function shrinkingView() {
          const buffer = new ArrayBuffer(4, { maxByteLength: 4 });
          const values = new Uint8Array(buffer);
          values.fill(7);
          return { buffer, values };
        }
        {
          const { buffer, values } = shrinkingView();
          const from = { valueOf() { buffer.resize(2); return Infinity; } };
          assert.sameValue(values.lastIndexOf(7, from), 1);
        }
        {
          const { buffer, values } = shrinkingView();
          const from = { valueOf() { buffer.resize(2); return 2; } };
          assert.sameValue(values.includes(undefined, from), true);
        }
        {
          const { buffer, values } = shrinkingView();
          const from = { valueOf() { buffer.resize(2); return 2; } };
          assert.sameValue(values.indexOf(undefined, from), -1);
        }
        "#,
    ));
}

#[test]
fn typed_array_callbacks_observe_live_undefined_after_detach() {
    assert!(pass(
        r#"
        const buffer = new ArrayBuffer(3);
        const values = new Uint8Array(buffer);
        values.fill(5);
        const seen = [];
        values.forEach((value, index, receiver) => {
          assert.sameValue(receiver, values);
          seen.push(value);
          if (index === 0) buffer.transfer();
        });
        assert.compareArray(seen, [5, undefined, undefined]);
        "#,
    ));
}

#[test]
fn typed_array_callbacks_and_bigint_reduce_share_spec_arguments() {
    assert!(pass(
        r#"
        const values = new BigInt64Array([1n, 2n, 3n]);
        assert.sameValue(values.every((v, i, a) => v === BigInt(i + 1) && a === values), true);
        assert.sameValue(values.some(v => v === 2n), true);
        assert.sameValue(values.findLast(v => v < 3n), 2n);
        assert.sameValue(values.findIndex(v => v === 3n), 2);
        assert.sameValue(values.reduce((a, v) => a + v, 0n), 6n);
        assert.sameValue(values.reduceRight((a, v) => a - v), 0n);
        "#,
    ));
}

#[test]
fn typed_array_fill_coerces_once_and_array_unshift_empty_is_well_formed() {
    assert!(pass(
        r#"
        let calls = 0;
        const values = new Uint8Array(3);
        const result = values.fill({ valueOf() { ++calls; return 9; } });
        assert.sameValue(result, values);
        assert.sameValue(calls, 1);
        assert.compareArray(Array.from(values), [9, 9, 9]);
        const array = [1, 2];
        assert.sameValue(array.unshift(), 2);
        assert.compareArray(array, [1, 2]);
        Object.defineProperty(array, "length", { writable: false });
        assert.throws(TypeError, () => array.unshift());
        "#,
    ));
}
