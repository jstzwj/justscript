use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn string_search_clamps_infinite_and_out_of_range_positions() {
    assert!(pass(
        r#"
assert.sameValue('word'.indexOf('w', 99), -1);
assert.sameValue('word'.includes('', Infinity), true);
assert.sameValue('word'.includes('d', Infinity), false);
assert.sameValue('word'.startsWith('', Infinity), true);
assert.sameValue('word'.startsWith('w', -Infinity), true);
assert.sameValue('word'.endsWith('', -Infinity), true);
"#,
    ));
}

#[test]
fn string_search_uses_utf16_indices_and_observable_conversion() {
    assert!(pass(
        r#"
assert.sameValue('a😀b'.indexOf('b'), 3);
assert.sameValue('a😀b'.startsWith('😀', 1), true);
assert.sameValue('a😀b'.endsWith('😀', 3), true);
let calls = 0;
const position = { valueOf() { calls++; return 1.9; } };
assert.sameValue('abc'.indexOf('b', position), 1);
assert.sameValue(calls, 1);
"#,
    ));
}

#[test]
fn string_at_uses_observable_conversion_and_utf16_code_units() {
    assert!(pass(
        r#"
let thisCalls = 0;
let indexCalls = 0;
const receiver = { toString() { thisCalls++; return "A\u{1F600}B"; } };
const index = { valueOf() { indexCalls++; return 1.9; } };
assert.sameValue(String.prototype.at.call(receiver, index), "\uD83D");
assert.sameValue(thisCalls, 1);
assert.sameValue(indexCalls, 1);
assert.sameValue("A\u{1F600}B".at(2), "\uDE00");
assert.sameValue("abc".at(-1), "c");
assert.sameValue("abc".at(Infinity), undefined);
assert.throws(TypeError, () => String.prototype.at.call(null, 0));
assert.throws(TypeError, () => "abc".at(Symbol()));
"#,
    ));
}

#[test]
fn object_constructor_boxes_only_for_direct_construction() {
    assert!(pass(
        r#"
const boxed = new Object(42);
assert.sameValue(boxed.valueOf(), 42);
assert.sameValue(Object.getPrototypeOf(boxed), Number.prototype);

function NewTarget() {}
const reflected = Reflect.construct(Object, [42], NewTarget);
assert.sameValue(Object.getPrototypeOf(reflected), NewTarget.prototype);
assert.sameValue(reflected.valueOf(), reflected);

class Derived extends Object {}
const derived = new Derived(42);
assert.sameValue(Object.getPrototypeOf(derived), Derived.prototype);
assert.sameValue(derived instanceof Derived, true);
"#,
    ));
}

#[test]
fn generic_string_transformations_share_observable_coercion_and_utf16() {
    assert!(pass(
        r#"
let calls = 0;
const receiver = { toString() { calls++; return " \u{1F600}a "; } };
assert.sameValue(String.prototype.trim.call(receiver), "\u{1F600}a");
assert.sameValue(calls, 1);
assert.sameValue(String.prototype.concat.call(12, { toString() { return "3"; } }), "123");
assert.sameValue(String.prototype.repeat.call("\uD800", 2), "\uD800\uD800");
assert.sameValue("\u{1F600}".padStart(3, "x"), "x\u{1F600}");
assert.throws(RangeError, () => "x".repeat(Infinity));
assert.throws(TypeError, () => "x".padStart(2, Symbol()));
assert.throws(TypeError, () => String.prototype.toLowerCase.call(null));
"#,
    ));
}

#[test]
fn string_regexp_guards_use_observable_is_regexp() {
    assert!(pass(
        r#"
for (const name of ['startsWith', 'endsWith', 'includes']) {
  let gets = 0;
  const search = Object.defineProperty({}, Symbol.match, {
    get() { gets++; return true; }
  });
  assert.throws(TypeError, () => String.prototype[name].call('abc', search));
  assert.sameValue(gets, 1);
  const regexp = /a/;
  regexp[Symbol.match] = false;
  assert.sameValue(String.prototype[name].call('/a/', regexp), true);
}
assert.sameValue('ABBABAB'.lastIndexOf('AB', { valueOf() { return NaN; } }), 5);
"#,
    ));
}

#[test]
fn string_regexp_protocol_dispatch_precedes_receiver_coercion() {
    assert!(pass(
        r#"
for (const [name, symbol, argc] of [
  ['match', Symbol.match, 1],
  ['search', Symbol.search, 1],
  ['replace', Symbol.replace, 2],
  ['split', Symbol.split, 2],
]) {
  const log = [];
  const receiver = { toString() { log.push('receiver'); return 'abc'; } };
  const pattern = { [symbol](...args) {
    log.push(name);
    assert.sameValue(this, pattern);
    assert.sameValue(args[0], receiver);
    assert.sameValue(args.length, argc);
    return 42;
  }};
  assert.sameValue(String.prototype[name].call(receiver, pattern, 'x'), 42);
  assert.compareArray(log, [name]);
}
"#,
    ));
}

#[test]
fn regexp_symbol_match_and_search_share_builtin_execution() {
    assert!(pass(
        r#"
assert.sameValue(typeof Symbol.match, 'symbol');
assert.sameValue(typeof Symbol.search, 'symbol');
assert.sameValue(typeof Symbol.replace, 'symbol');
assert.sameValue(typeof Symbol.split, 'symbol');
assert.compareArray('ababa'.match(/a/g), ['a', 'a', 'a']);
const re = /b/g;
re.lastIndex = 4;
assert.sameValue('abc'.search(re), 1);
assert.sameValue(re.lastIndex, 4);
assert.sameValue(RegExp.prototype[Symbol.match].length, 1);
assert.sameValue(RegExp.prototype[Symbol.search].length, 1);
"#,
    ));
}

#[test]
fn regexp_replace_uses_exec_sticky_and_capture_substitution_rules() {
    assert!(pass(
        r#"
assert.sameValue('foo-x-bar'.replace(/(x)/, '|$01|'), 'foo-|x|-bar');
assert.sameValue('foo-x-bar'.replace(/(x)/, '|$10|'), 'foo-|x0|-bar');
assert.sameValue('foo-x-bar'.replace(/(x)($^)?/, '|$02|'), 'foo-||-bar');
assert.sameValue('abc abc'.replace(/b/gy, 'z'), 'abc abc');
assert.sameValue(new RegExp('.', 'iyg').flags, 'giy');
assert.sameValue('abcabcabcabc'.replaceAll(/a(b)(ca)/g, '$2-$1'), 'ca-bbcca-bbc');
"#,
    ));
}

#[test]
fn string_well_formed_and_normalization_preserve_utf16_semantics() {
    assert!(pass(
        r#"
const pair = "\uD83D\uDCA9";
assert.sameValue(pair.isWellFormed(), true);
assert.sameValue(pair.slice(0, 1).isWellFormed(), false);
assert.sameValue(("a\uD800b\uDC00c").toWellFormed(), "a\uFFFDb\uFFFDc");
assert.sameValue("\u1E9B\u0323".normalize("NFC"), "\u1E9B\u0323");
assert.sameValue("\u1E9B\u0323".normalize("NFD"), "\u017F\u0323\u0307");
assert.sameValue("\u1E9B\u0323".normalize("NFKC"), "\u1E69");
assert.sameValue("\u1E9B\u0323".normalize("NFKD"), "s\u0323\u0307");
assert.sameValue("\uD800\u00C5".normalize(), "\uD800\u00C5");
let calls = 0;
assert.sameValue("x".normalize({ toString() { calls++; return "NFC"; } }), "x");
assert.sameValue(calls, 1);
assert.throws(RangeError, () => "x".normalize("invalid"));
assert.throws(TypeError, () => String.prototype.isWellFormed.call(null));
"#,
    ));
}

#[test]
fn string_matchall_dispatches_custom_protocol_before_receiver_coercion() {
    assert!(pass(
        r#"
// 1. custom Symbol.matchAll is invoked before the receiver is ToString'd.
let log = [];
const receiver = { toString() { log.push('receiver'); return 'abc'; } };
const pattern = {};
pattern[Symbol.matchAll] = function(str) {
  log.push('matchAll');
  assert.sameValue(this, pattern);
  assert.sameValue(str, receiver);
  return 42;
};
assert.sameValue(String.prototype.matchAll.call(receiver, pattern), 42);
assert.compareArray(log, ['matchAll']);

// 2. primitive regexp arg never consults the primitive prototype's @@matchAll.
let primitiveGets = 0;
Object.defineProperty(String.prototype, Symbol.matchAll, {
  get() { primitiveGets++; return () => {}; }
});
assert.sameValue(Array.from("a,b,c".matchAll(",")).length, 2);
assert.sameValue(primitiveGets, 0);
delete String.prototype[Symbol.matchAll];

// 3. non-global RegExp throws TypeError.
assert.throws(TypeError, () => "abc".matchAll(/a/));
"#,
    ));
}

#[test]
fn regexp_matchall_iterator_is_lazy_and_preserves_lastindex() {
    assert!(pass(
        r#"
// 4/5. @@matchAll returns a lazy iterator; the source RegExp's lastIndex is not
// consumed, and the clone matcher copies the initial lastIndex.
let regexp = /./g;
regexp.lastIndex = { valueOf() { return 2; } };
let iter = regexp[Symbol.matchAll]('abcd');
assert.sameValue(typeof iter.next, 'function');
regexp.lastIndex = 0;
let results = Array.from(iter, m => m[0]);
assert.compareArray(results, ['c', 'd']);
assert.sameValue(regexp.lastIndex, 0);

// 6. done stickiness: after exhaustion next() stays done.
let done = iter.next();
assert.sameValue(done.done, true);
assert.sameValue(done.value, undefined);
assert.sameValue(iter.next().done, true);
"#,
    ));
}

#[test]
fn regexp_matchall_advances_utf16_empty_matches_by_flag() {
    assert!(pass(
        r#"
// 7. global empty match advances per AdvanceStringIndex.
assert.compareArray(Array.from("ab".matchAll(/(?:)/g), m => m.index), [0, 1, 2]);

// 8. u/v advance a surrogate pair by 2 code units; non-unicode advances by 1.
let astral = "\u{1F600}a";
assert.compareArray(Array.from(astral.matchAll(/(?:)/gu), m => m.index), [0, 2, 3]);
assert.compareArray(Array.from(astral.matchAll(/(?:)/g), m => m.index), [0, 1, 2, 3]);

// 9. custom exec is observable on each next(); a non-object/non-null throw.
// The matcher produced by @@matchAll is a species construct; to observe a
// custom `exec`, the species must return an object carrying its own exec.
let calls = 0;
let custom = /x/g;
custom.constructor = {
  [Symbol.species]: function() {
    return {
      flags: 'g',
      lastIndex: 0,
      exec: function(str) {
        calls++;
        if (calls === 1) return { 0: 'x', index: 1, input: str };
        return null;
      }
    };
  }
};
let it = custom[Symbol.matchAll]('axa');
let r1 = it.next();
assert.sameValue(r1.done, false);
assert.sameValue(r1.value[0], 'x');
assert.sameValue(calls, 1);
assert.sameValue(it.next().done, true);
assert.sameValue(calls, 2);

let bad = /x/g;
bad.constructor = {
  [Symbol.species]: function() {
    return { flags: 'g', lastIndex: 0, exec: () => 42 };
  }
};
assert.throws(TypeError, () => bad[Symbol.matchAll]('ax').next());
"#,
    ));
}

#[test]
fn regexp_prototype_source_and_flags_are_brand_checked_accessors() {
    assert!(pass(
        r#"
// source/flags and the boolean flag getters are brand-checked ACCESSORS:
// (1) %RegExpPrototype% itself returns the sentinel, not an internal-slot read.
var getSource = Object.getOwnPropertyDescriptor(RegExp.prototype, 'source').get;
var getFlags = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags').get;
assert.sameValue(getSource.call(RegExp.prototype), '(?:)');
assert.sameValue(getFlags.call(RegExp.prototype), '');
assert.sameValue(Object.getOwnPropertyDescriptor(RegExp.prototype, 'global').get.call(RegExp.prototype), undefined);

// (2) a non-RegExp receiver throws TypeError (brand check).
assert.throws(TypeError, () => getSource.call({}));
assert.throws(TypeError, () => getSource.call(undefined));
assert.throws(TypeError, () => getFlags.call(null));

// (3) flags is GENERIC: it composes from observable Gets in fixed order.
assert.sameValue(getFlags.call({ dotAll: 1 }), 's');
assert.sameValue(getFlags.call({ global: 1, unicode: 1, sticky: '' }), 'gu');
let order = '';
getFlags.call({ get hasIndices() { order += 'd'; }, get global() { order += 'g'; },
                get ignoreCase() { order += 'i'; }, get multiline() { order += 'm'; },
                get dotAll() { order += 's'; }, get unicode() { order += 'u'; },
                get unicodeSets() { order += 'v'; }, get sticky() { order += 'y'; } });
assert.sameValue(order, 'dgimsuvy');

// (4) source escapes '/' and line terminators (EscapeRegExpPattern).
assert.sameValue(new RegExp('/').source, '\\/');
assert.sameValue(new RegExp('\n').source, '\\n');
var re = eval('/' + new RegExp('a/b').source + '/');
assert.sameValue(re.test('a/b'), true);

// (5) an own `flags` accessor via defineProperty is observable (matchAll).
var regex = /a/g;
Object.defineProperty(regex, 'flags', { value: undefined });
assert.throws(TypeError, () => ''.matchAll(regex));
Object.defineProperty(RegExp.prototype, 'flags', { get: function () { return undefined; } });
assert.throws(TypeError, () => ''.matchAll(/a/g));
delete RegExp.prototype.flags;
"#,
    ));
}

#[test]
fn regexp_matchall_species_constructor_is_observable() {
    assert!(pass(
        r#"
// 10. SpeciesConstructor runs Get(constructor) then Get(@@species), constructs
// with (R, flags), and global/unicode derive from the ORIGINAL flags.
let callCount = 0, callArgs;
let regexp = /\d/u;
regexp.constructor = {
  [Symbol.species]: function() {
    callCount++;
    callArgs = arguments;
    return /\w/g;
  }
};
let iter = regexp[Symbol.matchAll]('a*b');
assert.sameValue(callCount, 1);
assert.sameValue(callArgs.length, 2);
assert.sameValue(callArgs[0], regexp);
assert.sameValue(callArgs[1], 'u');
let matches = Array.from(iter, m => m[0]);
assert.compareArray(matches, ['a']);

// 10b. iterator protocol contract: @@iterator identity + toStringTag.
let proto = Object.getPrototypeOf(regexp[Symbol.matchAll](''));
assert.sameValue(proto[Symbol.iterator](), proto);
assert.sameValue(proto[Symbol.toStringTag], 'RegExp String Iterator');
assert.sameValue(proto.next.length, 0);
assert.sameValue(proto.next.name, 'next');
"#,
    ));
}

#[test]
fn regexp_symbol_replace_ignores_decrementing_position_without_panic() {
    assert!(pass(
        r#"
// A custom exec that returns a DECREASING position must not panic: the
// @@replace accumulator ignores any match whose position < nextSourcePosition
// (ECMA-262 22.2.5.8 step 16.p). Only the first (position 3) match applies;
// the second (position 1) is skipped, and exec is called once more to exhaust.
var r = /./g;
var callCount = 0;
r.exec = function() {
  callCount += 1;
  if (callCount === 1) return { index: 3, length: 1, 0: 0 };
  if (callCount === 2) return { index: 1, length: 1, 0: 0 };
  return null;
};
assert.sameValue(r[Symbol.replace]('abcde', 'X'), 'abcXe');
assert.sameValue(callCount, 3);
"#,
    ));
}

#[test]
fn regexp_symbol_replace_propagates_groups_null_to_object_typeerror() {
    assert!(pass(
        r#"
// A match result whose `groups` is null is coerced with ToObject for the
// non-functional replacement path, so null (→ TypeError) must propagate
// (ECMA-262 22.2.5.8 step 14.l.i).
var r = /./;
r.exec = function() {
  return { length: 1, 0: '', index: 0, groups: null };
};
assert.throws(TypeError, function() {
  r[Symbol.replace]('bar', '');
});
"#,
    ));
}

#[test]
fn regexp_symbol_replace_requires_object_receiver() {
    assert!(pass(
        r#"
// @@replace's receiver must be an Object (ECMA-262 22.2.5.8 step 1): a
// primitive `this` — including the implicit undefined of a bare call — throws.
assert.throws(TypeError, function() {
  RegExp.prototype[Symbol.replace].call();
});
assert.throws(TypeError, function() {
  RegExp.prototype[Symbol.replace].call(undefined);
});
assert.throws(TypeError, function() {
  RegExp.prototype[Symbol.replace].call(null);
});
assert.throws(TypeError, function() {
  RegExp.prototype[Symbol.replace].call(true);
});
assert.throws(TypeError, function() {
  RegExp.prototype[Symbol.replace].call('string');
});
assert.throws(TypeError, function() {
  RegExp.prototype[Symbol.replace].call(Symbol.replace);
});
assert.throws(TypeError, function() {
  RegExp.prototype[Symbol.replace].call(86);
});
"#,
    ));
}

#[test]
fn regexp_symbol_search_rejects_non_object_exec_result() {
    assert!(pass(
        r#"
// @@search calls the receiver's own `exec` through the generic RegExpExec,
// which throws a TypeError when exec returns a non-object, non-null value
// (ECMA-262 22.2.5.2.1 step 5.c).
var retVal;
var fakeRe = {
  exec: function() { return retVal; }
};
for (const bad of [undefined, 86, 'string', true, Symbol()]) {
  retVal = bad;
  assert.throws(TypeError, function() {
    RegExp.prototype[Symbol.search].call(fakeRe, 'a');
  });
}
"#,
    ));
}

#[test]
fn regexp_symbol_match_propagates_non_writable_lastindex_set() {
    assert!(pass(
        r#"
// @@match must Set(lastIndex) via an observable, fallible write after a global
// match success (ECMA-262 22.2.5.6 + 22.2.5.2.2 step 18). Making lastIndex
// non-writable inside the `exec` getter makes that Set throw a TypeError.
var r = /b/g;
Object.defineProperty(r, 'exec', {
  get: function() {
    Object.defineProperty(r, 'lastIndex', { writable: false });
  }
});
assert.throws(TypeError, function() {
  r[Symbol.match]('abc');
});
"#,
    ));
}

#[test]
fn regexp_constructor_rejects_mutually_exclusive_u_and_v_flags() {
    assert!(pass(
        r#"
// The `u` and `v` flags are mutually exclusive: constructing a RegExp with
// both throws a SyntaxError (ECMA-262 22.2.4.1 / ParsePattern).
assert.throws(SyntaxError, function() {
  new RegExp('.', 'uv');
});
assert.throws(SyntaxError, function() {
  new RegExp('.', 'vu');
});
"#,
    ));
}

#[test]
fn regexp_replace_unicode_coercion_preserves_lone_surrogates_without_panic() {
    assert!(pass(
        r#"
var r = /^|\udf06/g;
Object.defineProperty(r, 'unicode', { writable: true });
r.unicode = false;
assert.sameValue(r[Symbol.replace]('\ud834\udf06', 'XXX'), 'XXX\ud834XXX');
r.unicode = true;
assert.sameValue(r[Symbol.replace]('\ud834\udf06', 'XXX'), 'XXX\ud834\udf06');
"#,
    ));
}

#[test]
fn string_from_code_point_observes_conversion_and_emits_utf16() {
    assert!(pass(
        r#"
assert.sameValue(String.fromCodePoint.length, 1);
assert.sameValue(String.fromCodePoint(), '');
assert.sameValue(String.fromCodePoint(0x41, 0x1f600), 'A\ud83d\ude00');
var log = [];
assert.sameValue(String.fromCodePoint(
  { valueOf: function() { log.push('a'); return 66; } },
  { valueOf: function() { log.push('b'); return 67; } }
), 'BC');
assert.sameValue(log.join(','), 'a,b');
for (const invalid of [-1, 0x110000, 1.5, NaN, Infinity]) {
  assert.throws(RangeError, function() { String.fromCodePoint(invalid); });
}
assert.throws(TypeError, function() { String.fromCodePoint(Symbol()); });
"#,
    ));
}
