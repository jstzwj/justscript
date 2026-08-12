use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn map_is_lazy_and_captures_next_once() {
    assert!(pass(
        r#"
        let gets = 0, calls = 0;
        const source = {
          get next() {
            ++gets;
            let i = 0;
            return () => (++calls, i++ < 2
              ? { value: i, done: false }
              : { value: undefined, done: true });
          }
        };
        const mapped = Iterator.prototype.map.call(source, x => x * 10);
        assert.sameValue(gets, 1);
        assert.sameValue(calls, 0);
        assert.sameValue(mapped.next().value, 10);
        assert.sameValue(mapped.next().value, 20);
        assert.sameValue(mapped.next().done, true);
        assert.sameValue(gets, 1);
        assert.sameValue(calls, 3);
        "#,
    ));
}

#[test]
fn callback_throw_closes_once_and_original_throw_wins() {
    assert!(pass(
        r#"
        const original = {};
        let closes = 0;
        const source = {
          next() { return { value: 1, done: false }; },
          return() { ++closes; throw new Error('close'); }
        };
        const mapped = Iterator.prototype.map.call(source, () => { throw original; });
        let caught;
        try { mapped.next(); } catch (error) { caught = error; }
        assert.sameValue(caught, original);
        assert.sameValue(closes, 1);
        assert.sameValue(mapped.next().done, true);
        "#,
    ));
}

#[test]
fn filter_take_drop_and_terminal_methods_compose() {
    assert!(pass(
        r#"
        function* values() { yield 1; yield 2; yield 3; yield 4; yield 5; }
        const result = values()
          .drop(1)
          .filter(x => x % 2 === 0)
          .map(x => x * 3)
          .take(2)
          .toArray();
        assert.compareArray(result, [6, 12]);
        assert.sameValue(values().some(x => x === 4), true);
        assert.sameValue(values().every(x => x < 6), true);
        assert.sameValue(values().find(x => x > 3), 4);
        assert.sameValue(values().reduce((a, x) => a + x, 0), 15);
        "#,
    ));
}

#[test]
fn flat_map_closes_inner_before_outer() {
    assert!(pass(
        r#"
        const log = [];
        const outer = {
          yielded: false,
          next() {
            if (this.yielded) return { done: true };
            this.yielded = true;
            return { value: 1, done: false };
          },
          return() { log.push('outer'); return {}; }
        };
        const helper = Iterator.prototype.flatMap.call(outer, () => ({
          next() { return { value: 2, done: false }; },
          return() { log.push('inner'); return {}; }
        }));
        assert.sameValue(helper.next().value, 2);
        helper.return();
        assert.compareArray(log, ['inner', 'outer']);
        "#,
    ));
}

#[test]
fn iterator_from_preserves_intrinsic_iterators_and_wraps_plain_ones() {
    assert!(pass(
        r#"
        function* generator() { yield 1; }
        const intrinsic = generator();
        assert.sameValue(Iterator.from(intrinsic), intrinsic);

        let gets = 0;
        const plain = {
          get next() {
            ++gets;
            return () => ({ done: true, value: undefined });
          }
        };
        const wrapped = Iterator.from(plain);
        assert.notSameValue(wrapped, plain);
        assert.sameValue(gets, 1);
        assert.sameValue(wrapped.next().done, true);
        assert.sameValue(gets, 1);
        "#,
    ));
}

#[test]
fn concat_opens_iterables_only_as_needed() {
    assert!(pass(
        r#"
        const log = [];
        const make = (name, value) => ({
          [Symbol.iterator]() {
            log.push(name);
            let done = false;
            return { next: () => done
              ? { done: true }
              : (done = true, { value, done: false }) };
          }
        });
        const helper = Iterator.concat(make('a', 1), make('b', 2));
        assert.compareArray(log, []);
        assert.sameValue(helper.next().value, 1);
        assert.compareArray(log, ['a']);
        assert.sameValue(helper.next().value, 2);
        assert.compareArray(log, ['a', 'b']);
        assert.sameValue(helper.next().done, true);
        "#,
    ));
}

#[test]
fn zip_modes_share_iteration_and_close_semantics() {
    assert!(pass(
        r#"
        const shortest = Iterator.zip([[1, 2], [3, 4]]).toArray();
        assert.sameValue(shortest.length, 2);
        assert.compareArray(shortest[0], [1, 3]);
        assert.compareArray(shortest[1], [2, 4]);
        const longest = Iterator.zip(
          [[1], [2, 3]], { mode: 'longest', padding: ['x', 'y'] }
        ).toArray();
        assert.sameValue(longest.length, 2);
        assert.compareArray(longest[0], [1, 2]);
        assert.compareArray(longest[1], ['x', 3]);
        assert.throws(TypeError, () =>
          Iterator.zip([[1], [2, 3]], { mode: 'strict' }).toArray());

        const log = [];
        const make = name => ({
          next() { return { value: name, done: false }; },
          return() { log.push(name); return {}; }
        });
        const helper = Iterator.zip([make('a'), make('b'), make('c')]);
        helper.return();
        assert.compareArray(log, ['c', 'b', 'a']);
        "#,
    ));
}

#[test]
fn zip_keyed_observes_live_descriptors_and_preserves_symbols() {
    assert!(pass(
        r#"
        const symbol = Symbol('s');
        const inputs = Object.create(null, {
          a: { enumerable: true, get() {
            Object.defineProperty(inputs, 'b', { enumerable: true });
            return [1];
          }},
          b: { enumerable: false, configurable: true, value: [2] },
          [symbol]: { enumerable: true, value: [3] }
        });
        const value = Iterator.zipKeyed(inputs).next().value;
        assert.sameValue(Object.getPrototypeOf(value), null);
        assert.compareArray(Reflect.ownKeys(value), ['a', 'b', symbol]);
        assert.sameValue(value.a, 1);
        assert.sameValue(value.b, 2);
        assert.sameValue(value[symbol], 3);
        "#,
    ));
}

#[test]
fn zip_abrupt_completion_closes_only_open_peers() {
    assert!(pass(
        r#"
        const original = {};
        const log = [];
        const failing = {
          next() { throw original; },
          return() { log.push('failing'); return {}; }
        };
        const peer = {
          next() { return { value: 1, done: false }; },
          return() { log.push('peer'); throw new Error('ignored'); }
        };
        let caught;
        try { Iterator.zip([failing, peer]).next(); } catch (error) { caught = error; }
        assert.sameValue(caught, original);
        assert.compareArray(log, ['peer']);
        "#,
    ));
}
