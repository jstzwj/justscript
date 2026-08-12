use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

fn assert_pass(source: &str) {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    let outcome = engine.execute(source);
    assert!(
        matches!(outcome, ExecutionOutcome::Completed(_)),
        "unexpected execution outcome: {outcome:?}"
    );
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

#[test]
fn typed_array_copy_within_preserves_bits_and_argument_order() {
    assert!(pass(
        r#"
        const log = [];
        const values = new Uint8Array([0, 1, 2, 3]);
        const arg = name => ({ valueOf() { log.push(name); return name === "target" ? 1 : name === "start" ? 0 : 3; } });
        assert.sameValue(values.copyWithin(arg("target"), arg("start"), arg("end")), values);
        assert.compareArray(log, ["target", "start", "end"]);
        assert.compareArray(Array.from(values), [0, 0, 1, 2]);

        const bits = new Uint32Array([0x7fa12345, 0]);
        const floats = new Float32Array(bits.buffer);
        floats.copyWithin(1, 0, 1);
        assert.sameValue(bits[1], 0x7fa12345);
        "#,
    ));
}

#[test]
fn typed_array_copy_within_revalidates_after_rab_resize() {
    assert!(pass(
        r#"
        const buffer = new ArrayBuffer(4, { maxByteLength: 4 });
        const values = new Uint8Array(buffer);
        values.set([0, 1, 2, 3]);
        const target = { valueOf() { buffer.resize(3); return 2; } };
        values.copyWithin(target, 0);
        assert.compareArray(Array.from(values), [0, 1, 0]);

        const fixedBuffer = new ArrayBuffer(4, { maxByteLength: 4 });
        const fixed = new Uint8Array(fixedBuffer, 0, 4);
        const shrink = { valueOf() { fixedBuffer.resize(2); return 0; } };
        assert.throws(TypeError, () => fixed.copyWithin(shrink, 1));
        "#,
    ));
}

#[test]
fn typed_array_reverse_preserves_bits_and_to_reversed_ignores_species() {
    assert!(pass(
        r#"
        const bits = new Uint32Array([0x7fa12345, 0x7fc54321]);
        const floats = new Float32Array(bits.buffer);
        assert.sameValue(floats.reverse(), floats);
        assert.sameValue(bits[0], 0x7fc54321);
        assert.sameValue(bits[1], 0x7fa12345);

        const source = new Uint16Array([1, 2, 3]);
        source.constructor = {
          get [Symbol.species]() { throw new Test262Error("species must not be read"); }
        };
        const result = source.toReversed();
        assert.sameValue(result instanceof Uint16Array, true);
        assert.compareArray(Array.from(result), [3, 2, 1]);
        assert.compareArray(Array.from(source), [1, 2, 3]);
        "#,
    ));
}

#[test]
fn typed_array_surface_brand_checks_and_tracks_rab_during_iteration() {
    assert!(pass(
        r#"
        assert.throws(TypeError, () => Uint8Array.prototype.values.call([]));
        const shared = Object.getPrototypeOf(Uint8Array.prototype);
        assert.sameValue(
          Object.getOwnPropertyDescriptor(shared, Symbol.toStringTag).get.call({}),
          undefined
        );
        assert.sameValue(new Uint16Array()[Symbol.toStringTag], "Uint16Array");

        const buffer = new ArrayBuffer(2, { maxByteLength: 4 });
        const values = new Uint8Array(buffer);
        values.set([1, 2]);
        const iterator = values.values();
        assert.sameValue(iterator.next().value, 1);
        buffer.resize(4);
        values.set([3, 4], 2);
        assert.compareArray(
          [iterator.next().value, iterator.next().value, iterator.next().value],
          [2, 3, 4]
        );

        const joinBuffer = new ArrayBuffer(3, { maxByteLength: 3 });
        const joined = new Uint8Array(joinBuffer);
        joined.set([1, 2, 3]);
        const separator = { toString() { joinBuffer.resize(1); return "-"; } };
        assert.sameValue(joined.join(separator), "1--");
        let calls = 0;
        assert.sameValue(
          [1, 2].join({ toString() { ++calls; return "/"; } }),
          "1/2"
        );
        assert.sameValue(calls, 1);
        "#,
    ));
}

#[test]
fn typed_array_subarray_uses_buffer_view_species_arguments() {
    assert!(pass(
        r#"
        const source = new Uint8Array([1, 2]);
        const result = source.subarray(0);
        assert.sameValue(result instanceof Uint8Array, true);
        assert.sameValue(result.buffer, source.buffer);
        assert.compareArray(Array.from(result), [1, 2]);

        let seen;
        source.constructor = {
          [Symbol.species]: function(...args) {
            seen = args;
            return new Uint8Array(...args);
          }
        };
        const selected = source.subarray(1);
        assert.sameValue(seen.length, 3);
        assert.sameValue(seen[0], source.buffer);
        assert.sameValue(seen[1], 1);
        assert.sameValue(seen[2], 1);
        assert.compareArray(Array.from(selected), [2]);
        "#,
    ));
}

#[test]
fn typed_array_slice_copies_forward_when_species_aliases_source_buffer() {
    assert_pass(
        r#"
        const values = new Uint8Array([10, 20, 30, 40, 50, 60]);
        values.constructor = {
          [Symbol.species]: function() {
            return new Uint8Array(values.buffer, 2);
          }
        };
        const result = values.slice(1, 4);
        assert.compareArray(result, [20, 20, 20, 60]);

        const immutable = new Uint8Array([10, 20, 30, 40, 50, 60])
          .buffer.transferToImmutable();
        const immutableValues = new Uint8Array(immutable);
        immutableValues.constructor = {
          [Symbol.species]: function() {
            return new Uint8Array(immutable, 2);
          }
        };
        assert.throws(TypeError, () => immutableValues.slice(1, 4));
        "#,
    );
}

#[test]
fn typed_array_sort_is_numeric_stable_and_bigint_aware() {
    assert_pass(
        r#"
        const floats = new Float64Array([2, NaN, -0, 0, -Infinity, Infinity, 1]);
        assert.sameValue(floats.sort(), floats);
        assert.sameValue(floats[0], -Infinity);
        assert.sameValue(Object.is(floats[1], -0), true);
        assert.sameValue(Object.is(floats[2], 0), true);
        assert.compareArray(Array.from(floats.slice(3, 6)), [1, 2, Infinity]);
        assert.sameValue(Number.isNaN(floats[6]), true);

        const big = new BigInt64Array([3n, -2n, 1n]);
        assert.compareArray(Array.from(big.sort()), [-2n, 1n, 3n]);

        const stable = new Uint8Array([3, 1, 2, 4]);
        stable.sort((a, b) => (a & 1) - (b & 1));
        assert.compareArray(Array.from(stable), [2, 4, 3, 1]);
        "#,
    );
}

#[test]
fn typed_array_sort_snapshots_values_and_copying_methods_ignore_species() {
    assert_pass(
        r#"
        const buffer = new ArrayBuffer(4, { maxByteLength: 4 });
        const source = new Uint8Array(buffer);
        source.set([4, 3, 2, 1]);
        let calls = 0;
        source.sort((a, b) => {
          if (++calls === 1) buffer.resize(2);
          return a - b;
        });
        assert.sameValue(source.length, 2);
        assert.sameValue(calls > 0, true);

        const immutable = new Uint8Array([3, 1, 2]);
        immutable.constructor = { get [Symbol.species]() { throw new Error("unused"); } };
        assert.compareArray(Array.from(immutable.toSorted()), [1, 2, 3]);
        assert.compareArray(Array.from(immutable.toReversed()), [2, 1, 3]);
        "#,
    );
}

#[test]
fn typed_array_with_coerces_in_order_and_revalidates_live_index() {
    assert_pass(
        r#"
        const log = [];
        const values = new Uint8Array([1, 2]);
        values.constructor = { get [Symbol.species]() { throw new Error("unused"); } };
        const result = values.with(
          { valueOf() { log.push("index"); return 1; } },
          { valueOf() { log.push("value"); return 9; } }
        );
        assert.compareArray(log, ["index", "value"]);
        assert.compareArray(Array.from(result), [1, 9]);
        assert.compareArray(Array.from(values), [1, 2]);

        const buffer = new ArrayBuffer(2, { maxByteLength: 4 });
        const tracking = new Uint8Array(buffer);
        assert.throws(RangeError, () => tracking.with(-1, {
          valueOf() { buffer.resize(0); return 7; }
        }));
        "#,
    );
}

#[test]
fn typed_array_to_locale_string_invokes_live_primitive_methods() {
    assert_pass(
        r#"
        const original = Number.prototype.toLocaleString;
        const seen = [];
        Number.prototype.toLocaleString = function() {
          seen.push(this.valueOf());
          return "n" + this;
        };
        try {
          assert.sameValue(new Uint8Array([1, 2]).toLocaleString(), "n1,n2");
          assert.compareArray(seen, [1, 2]);
          assert.sameValue(["", ""].toLocaleString(), ",");
        } finally {
          Number.prototype.toLocaleString = original;
        }
        "#,
    );
}

#[test]
fn typed_array_from_and_of_ignore_indices_invalidated_by_resize() {
    assert_pass(
        r#"
        const fromBuffer = new ArrayBuffer(3, { maxByteLength: 5 });
        const fromTarget = new Int8Array(fromBuffer);
        const fromResult = Int32Array.from.call(
          function() { return fromTarget; },
          [0, 1, 2],
          value => {
            if (value === 1) fromBuffer.resize(1);
            return value + 10;
          }
        );
        assert.sameValue(fromResult, fromTarget);
        assert.compareArray(Array.from(fromResult), [10]);

        const ofBuffer = new ArrayBuffer(3, { maxByteLength: 4 });
        const ofTarget = new Int8Array(ofBuffer);
        const one = { valueOf() { ofBuffer.resize(0); return 1; } };
        const two = { valueOf() { ofBuffer.resize(4); return 2; } };
        const ofResult = Int8Array.of.call(function() { return ofTarget; }, one, two, 3);
        assert.sameValue(ofResult, ofTarget);
        assert.compareArray(Array.from(ofTarget), [0, 2, 3, 0]);
        "#,
    );
}
