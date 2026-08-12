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

#[test]
fn typed_array_map_and_filter_observe_distinct_species_ordering() {
    assert!(pass(
        r#"
        const mapLog = [];
        const mappedSource = new Uint8Array([1, 2]);
        mappedSource.constructor = {
          get [Symbol.species]() {
            mapLog.push("species");
            return Uint16Array;
          }
        };
        const mapped = mappedSource.map((value, index, receiver) => {
          mapLog.push("callback:" + index);
          assert.sameValue(receiver, mappedSource);
          return value + 10;
        });
        assert.compareArray(mapLog, ["species", "callback:0", "callback:1"]);
        assert.sameValue(mapped instanceof Uint16Array, true);
        assert.compareArray(Array.from(mapped), [11, 12]);

        const filterLog = [];
        const filteredSource = new Uint8Array([1, 2, 3]);
        filteredSource.constructor = {
          get [Symbol.species]() {
            filterLog.push("species");
            return Uint16Array;
          }
        };
        const filtered = filteredSource.filter((value, index, receiver) => {
          filterLog.push("callback:" + index);
          assert.sameValue(receiver, filteredSource);
          return value !== 2;
        });
        assert.compareArray(filterLog, ["callback:0", "callback:1", "callback:2", "species"]);
        assert.sameValue(filtered instanceof Uint16Array, true);
        assert.compareArray(Array.from(filtered), [1, 3]);
        "#,
    ));
}

#[test]
fn typed_array_map_species_resize_uses_snapshot_length_and_live_values() {
    assert!(pass(
        r#"
        const buffer = new ArrayBuffer(4, { maxByteLength: 4 });
        const source = new Uint8Array(buffer);
        source.set([1, 2, 3, 4]);
        source.constructor = {
          [Symbol.species]: function(length) {
            assert.sameValue(length, 4);
            buffer.resize(2);
            return new Uint8Array(length);
          }
        };
        const seen = [];
        const result = source.map(value => {
          seen.push(value);
          return value === undefined ? 9 : value;
        });
        assert.compareArray(seen, [1, 2, undefined, undefined]);
        assert.compareArray(Array.from(result), [1, 2, 9, 9]);
        "#,
    ));
}

#[test]
fn typed_array_filter_bigint_and_species_validation() {
    assert!(pass(
        r#"
        const source = new BigInt64Array([1n, 2n, 3n]);
        const result = source.filter(value => value !== 2n);
        assert.sameValue(result instanceof BigInt64Array, true);
        assert.compareArray(Array.from(result), [1n, 3n]);

        source.constructor = { [Symbol.species]: Uint8Array };
        assert.throws(TypeError, () => source.filter(() => true));

        const numeric = new Uint8Array([1, 2]);
        numeric.constructor = {
          [Symbol.species]: function() { return new Uint8Array(1); }
        };
        assert.throws(TypeError, () => numeric.map(value => value));
        "#,
    ));
}

#[test]
fn typed_array_constructors_inherit_identity_species_accessor() {
    assert!(pass(
        r#"
        class Custom extends Uint8Array {}
        assert.sameValue(Uint8Array[Symbol.species], Uint8Array);
        assert.sameValue(Custom[Symbol.species], Custom);
        const descriptor = Object.getOwnPropertyDescriptor(
          Object.getPrototypeOf(Uint8Array), Symbol.species
        );
        assert.sameValue(typeof descriptor.get, "function");
        assert.sameValue(descriptor.set, undefined);
        assert.sameValue(descriptor.enumerable, false);
        assert.sameValue(descriptor.configurable, true);
        "#,
    ));
}
