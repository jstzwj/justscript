use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn plain_date_constructor_fields_and_string_forms() {
    assert!(pass(
        r#"
const date = new Temporal.PlainDate(2024, 2, 29);
assert.sameValue(date.year, 2024);
assert.sameValue(date.month, 2);
assert.sameValue(date.monthCode, "M02");
assert.sameValue(date.day, 29);
assert.sameValue(date.dayOfWeek, 4);
assert.sameValue(date.dayOfYear, 60);
assert.sameValue(date.daysInWeek, 7);
assert.sameValue(date.daysInMonth, 29);
assert.sameValue(date.daysInYear, 366);
assert.sameValue(date.monthsInYear, 12);
assert.sameValue(date.inLeapYear, true);
assert.sameValue(date.calendarId, "iso8601");
assert.sameValue(date.toString(), "2024-02-29");
assert.sameValue(date.toJSON(), "2024-02-29");
assert.sameValue(Object.getPrototypeOf(date), Temporal.PlainDate.prototype);
assert.sameValue(Object.prototype.toString.call(date), "[object Temporal.PlainDate]");
"#,
    ));
}

#[test]
fn temporal_intrinsic_descriptors_are_not_ordinary_assignments() {
    assert!(pass(
        r#"
assert.sameValue(Object.prototype.toString.call(Temporal), "[object Temporal]");
assert.sameValue(Object.keys(Temporal).length, 0);

for (const name of ["PlainDate", "PlainDateTime", "PlainTime", "Instant", "Duration", "ZonedDateTime"]) {
  const desc = Object.getOwnPropertyDescriptor(Temporal, name);
  assert.sameValue(desc.writable, true);
  assert.sameValue(desc.enumerable, false);
  assert.sameValue(desc.configurable, true);
}

assert.sameValue(Temporal.PlainDate.name, "PlainDate");
assert.sameValue(Temporal.PlainDate.length, 3);
assert.sameValue(Temporal.PlainDate.from.name, "from");
assert.sameValue(Temporal.PlainDate.from.length, 1);
assert.sameValue(Temporal.PlainDate.compare.length, 2);
assert.sameValue(Temporal.Duration.name, "Duration");
assert.sameValue(Temporal.Duration.length, 0);
assert.sameValue(Temporal.Duration.compare.length, 2);
assert.sameValue(Temporal.PlainDateTime.name, "PlainDateTime");
assert.sameValue(Temporal.PlainDateTime.length, 3);
assert.sameValue(Temporal.PlainDateTime.compare.length, 2);
assert.sameValue(Temporal.PlainTime.name, "PlainTime");
assert.sameValue(Temporal.PlainTime.length, 0);
assert.sameValue(Temporal.PlainTime.compare.length, 2);
assert.sameValue(Temporal.Instant.name, "Instant");
assert.sameValue(Temporal.Instant.length, 1);
assert.sameValue(Temporal.Instant.compare.length, 2);
assert.sameValue(Temporal.ZonedDateTime.name, "ZonedDateTime");
assert.sameValue(Temporal.ZonedDateTime.length, 2);
assert.sameValue(Temporal.ZonedDateTime.compare.length, 2);

const year = Object.getOwnPropertyDescriptor(Temporal.PlainDate.prototype, "year");
assert.sameValue(typeof year.get, "function");
assert.sameValue(year.set, undefined);
assert.sameValue(year.enumerable, false);
assert.sameValue(year.configurable, true);
"#,
    ));
}

#[test]
fn plain_date_time_core_and_zoned_projection_use_internal_slots() {
    assert!(pass(
        r#"
const dt = new Temporal.PlainDateTime(2024, 2, 29, 23, 58, 57, 123, 456, 789);
assert.sameValue(dt.year, 2024);
assert.sameValue(dt.month, 2);
assert.sameValue(dt.monthCode, "M02");
assert.sameValue(dt.day, 29);
assert.sameValue(dt.hour, 23);
assert.sameValue(dt.minute, 58);
assert.sameValue(dt.second, 57);
assert.sameValue(dt.millisecond, 123);
assert.sameValue(dt.microsecond, 456);
assert.sameValue(dt.nanosecond, 789);
assert.sameValue(dt.dayOfWeek, 4);
assert.sameValue(dt.dayOfYear, 60);
assert.sameValue(dt.daysInMonth, 29);
assert.sameValue(dt.daysInYear, 366);
assert.sameValue(dt.calendarId, "iso8601");
assert.sameValue(dt.toString(), "2024-02-29T23:58:57.123456789");
assert.sameValue(dt.toJSON(), dt.toString());
assert.sameValue(dt.toPlainDate().toString(), "2024-02-29");
assert.sameValue(Object.getPrototypeOf(dt), Temporal.PlainDateTime.prototype);
assert.sameValue(Object.prototype.toString.call(dt), "[object Temporal.PlainDateTime]");

const clone = Temporal.PlainDateTime.from(dt);
assert.notSameValue(clone, dt);
assert.sameValue(clone.equals(dt), true);
assert.sameValue(Temporal.PlainDateTime.compare(dt, clone), 0);
assert.sameValue(Temporal.PlainDateTime.compare(dt, dt.add({ nanoseconds: 1 })), -1);
assert.sameValue(dt.add({ days: 1 }).toString(), "2024-03-01T23:58:57.123456789");
assert.sameValue(dt.subtract({ hours: 24 }).toString(), "2024-02-28T23:58:57.123456789");

const zdt = new Temporal.ZonedDateTime(1710055800123456789n, "America/New_York");
const projected = zdt.toPlainDateTime();
assert.sameValue(projected.toString(), "2024-03-10T03:30:00.123456789");
assert.sameValue(Temporal.PlainDateTime.from(zdt).equals(projected), true);
assert.throws(TypeError, () => Temporal.PlainDateTime(2024, 2, 29));
assert.throws(TypeError, () => Temporal.PlainDateTime.prototype.year);
assert.throws(TypeError, () => Temporal.PlainDateTime.prototype.valueOf.call(dt));
assert.throws(RangeError, () => new Temporal.PlainDateTime(2023, 2, 29));
"#,
    ));
}

#[test]
fn plain_time_core_and_temporal_projections_share_internal_slots() {
    assert!(pass(
        r#"
const time = new Temporal.PlainTime(23, 58, 57, 123, 456, 789);
assert.sameValue(time.hour, 23);
assert.sameValue(time.minute, 58);
assert.sameValue(time.second, 57);
assert.sameValue(time.millisecond, 123);
assert.sameValue(time.microsecond, 456);
assert.sameValue(time.nanosecond, 789);
assert.sameValue(time.toString(), "23:58:57.123456789");
assert.sameValue(time.toJSON(), time.toString());
assert.sameValue(Object.getPrototypeOf(time), Temporal.PlainTime.prototype);
assert.sameValue(Object.prototype.toString.call(time), "[object Temporal.PlainTime]");

const clone = Temporal.PlainTime.from(time);
assert.notSameValue(clone, time);
assert.sameValue(clone.equals(time), true);
assert.sameValue(Temporal.PlainTime.compare(time, clone), 0);
assert.sameValue(time.add({ minutes: 2 }).toString(), "00:00:57.123456789");
assert.sameValue(time.subtract({ hours: 24 }).equals(time), true);

const dt = new Temporal.PlainDateTime(2024, 2, 29, 23, 58, 57, 123, 456, 789);
assert.sameValue(dt.toPlainTime().equals(time), true);
assert.sameValue(dt.withPlainTime({ hour: 4, nanosecond: 9 }).toString(),
                 "2024-02-29T04:00:00.000000009");
assert.sameValue(dt.withPlainTime().toString(), "2024-02-29T00:00:00");

const zdt = new Temporal.ZonedDateTime(1710055800123456789n, "America/New_York");
assert.sameValue(zdt.toPlainTime().toString(), "03:30:00.123456789");
assert.sameValue(zdt.withPlainTime({ hour: 1, minute: 30 }).hour, 1);
assert.sameValue(zdt.withPlainTime().hour, 0);
assert.throws(TypeError, () => Temporal.PlainTime());
assert.throws(TypeError, () => Temporal.PlainTime.prototype.hour);
assert.throws(TypeError, () => Temporal.PlainTime.prototype.valueOf.call(time));
assert.throws(RangeError, () => new Temporal.PlainTime(24));
"#,
    ));
}

#[test]
fn instant_core_preserves_exact_time_across_zones() {
    assert!(pass(
        r#"
const epoch = 1710055800123456789n;
const instant = new Temporal.Instant(epoch);
assert.sameValue(instant.epochNanoseconds, epoch);
assert.sameValue(instant.epochMilliseconds, 1710055800123);
assert.sameValue(instant.toString(), "2024-03-10T07:30:00.123456789Z");
assert.sameValue(instant.toJSON(), instant.toString());
assert.sameValue(Object.getPrototypeOf(instant), Temporal.Instant.prototype);
assert.sameValue(Object.prototype.toString.call(instant), "[object Temporal.Instant]");

const clone = Temporal.Instant.from(instant);
assert.notSameValue(clone, instant);
assert.sameValue(clone.equals(instant), true);
assert.sameValue(Temporal.Instant.compare(instant, clone), 0);
assert.sameValue(Temporal.Instant.fromEpochNanoseconds(epoch).equals(instant), true);
let calls = 0;
const fromObject = Temporal.Instant.from({
  toString() { calls++; return "2024-03-10T07:30:00.123456789Z"; }
});
assert.sameValue(fromObject.equals(instant), true);
assert.sameValue(calls, 1);
assert.sameValue(Temporal.Instant.fromEpochMilliseconds(-1).epochNanoseconds, -1000000n);
assert.sameValue(new Temporal.Instant(-1n).epochMilliseconds, -1);
assert.sameValue(instant.add({ nanoseconds: 11 }).epochNanoseconds, epoch + 11n);
assert.sameValue(instant.subtract({ milliseconds: 1 }).epochNanoseconds,
                 epoch - 1000000n);

const ny = instant.toZonedDateTimeISO("America/New_York");
const utc = instant.toZonedDateTimeISO("UTC");
assert.sameValue(ny.hour, 3);
assert.sameValue(utc.hour, 7);
assert.sameValue(ny.toInstant().equals(instant), true);
assert.sameValue(utc.toInstant().equals(instant), true);
assert.throws(TypeError, () => Temporal.Instant(epoch));
assert.throws(TypeError, () => new Temporal.Instant(1));
assert.throws(TypeError, () => Temporal.Instant.prototype.epochNanoseconds);
assert.throws(TypeError, () => Temporal.Instant.prototype.valueOf.call(instant));
"#,
    ));
}

#[test]
fn zoned_date_time_uses_internal_slots_and_compiled_time_zone_data() {
    assert!(pass(
        r#"
const epoch = 1710055800123456789n;
const utc = new Temporal.ZonedDateTime(epoch, "UTC");
assert.sameValue(utc.epochNanoseconds, epoch);
assert.sameValue(typeof utc.epochNanoseconds, "bigint");
assert.sameValue(utc.epochMilliseconds, 1710055800123);
assert.sameValue(utc.timeZoneId, "UTC");
assert.sameValue(utc.calendarId, "iso8601");
assert.sameValue(utc.offset, "+00:00");
assert.sameValue(utc.offsetNanoseconds, 0);
assert.sameValue(utc.year, 2024);
assert.sameValue(utc.month, 3);
assert.sameValue(utc.monthCode, "M03");
assert.sameValue(utc.day, 10);
assert.sameValue(utc.hour, 7);
assert.sameValue(utc.minute, 30);
assert.sameValue(utc.second, 0);
assert.sameValue(utc.millisecond, 123);
assert.sameValue(utc.microsecond, 456);
assert.sameValue(utc.nanosecond, 789);

const ny = new Temporal.ZonedDateTime(epoch, "America/New_York");
assert.sameValue(ny.timeZoneId, "America/New_York");
assert.sameValue(ny.offset, "-04:00");
assert.sameValue(ny.hour, 3);
assert.sameValue(ny.toPlainDate().toString(), "2024-03-10");
assert.sameValue(Temporal.PlainDate.from(ny).toString(), "2024-03-10");
const beforeDst = new Temporal.ZonedDateTime(1710048600000000000n, "America/New_York");
assert.sameValue(beforeDst.hour, 0);
assert.sameValue(Temporal.Duration.compare({ days: 1 }, { hours: 23 }, {
  relativeTo: beforeDst
}), 0);

const clone = Temporal.ZonedDateTime.from(ny);
assert.notSameValue(clone, ny);
assert.sameValue(clone.equals(ny), true);
assert.sameValue(Temporal.ZonedDateTime.compare(utc, ny), 0);
assert.sameValue(ny.add({ hours: 1 }).epochNanoseconds, epoch + 3600000000000n);
assert.sameValue(ny.subtract({ hours: 1 }).epochNanoseconds, epoch - 3600000000000n);
assert.sameValue(typeof ny.toString(), "string");
assert.sameValue(Object.getPrototypeOf(ny), Temporal.ZonedDateTime.prototype);
assert.sameValue(Object.prototype.toString.call(ny), "[object Temporal.ZonedDateTime]");
assert.throws(TypeError, () => Temporal.ZonedDateTime(epoch, "UTC"));
assert.throws(TypeError, () => Temporal.ZonedDateTime.prototype.year);
assert.throws(TypeError, () => Temporal.ZonedDateTime.prototype.valueOf.call(ny));
assert.throws(TypeError, () => new Temporal.ZonedDateTime(1, "UTC"));
assert.throws(RangeError, () => new Temporal.ZonedDateTime(0n, "Not/AZone"));
"#,
    ));
}

#[test]
fn zoned_date_time_from_observes_property_bag_and_error_ordering() {
    assert!(pass(
        r#"
const log = [];
const bag = {};
for (const [name, value] of Object.entries({
  calendar: "iso8601", day: 18, hour: 15, microsecond: 6,
  millisecond: 5, minute: 23, month: 11, monthCode: "M11",
  nanosecond: 7, offset: "-05:00", second: 30,
  timeZone: "America/New_York", year: 1976
})) {
  Object.defineProperty(bag, name, { get() { log.push(name); return value; } });
}
const result = Temporal.ZonedDateTime.from(bag);
assert.compareArray(log, [
  "calendar", "day", "hour", "microsecond", "millisecond", "minute",
  "month", "monthCode", "nanosecond", "offset", "second", "timeZone", "year"
]);
assert.sameValue(result.toPlainDate().toString(), "1976-11-18");
assert.sameValue(result.hour, 15);

const sourceZone = new Temporal.ZonedDateTime(0n, "America/New_York");
const fromObjectZone = Temporal.ZonedDateTime.from({
  year: 1976, month: 11, day: 18, timeZone: sourceZone
});
assert.sameValue(fromObjectZone.timeZoneId, "America/New_York");
assert.sameValue(fromObjectZone.withTimeZone("UTC").timeZoneId, "UTC");

for (const value of [5, 5n, false, null, Symbol()]) {
  assert.throws(TypeError, () => Temporal.ZonedDateTime.from({
    year: 1976, month: 11, monthCode: value, day: 18, timeZone: "UTC"
  }));
  assert.throws(TypeError, () => Temporal.ZonedDateTime.from({
    year: 1976, month: 11, day: 18, offset: value, timeZone: "UTC"
  }));
}
assert.throws(TypeError, () => Temporal.ZonedDateTime.from({
  year: 1976, month: 11, monthCode: { toString() { return 5; } },
  day: 18, timeZone: "UTC"
}));
assert.throws(RangeError, () => Temporal.ZonedDateTime.from({
  year: 1976, month: 11, day: 18, offset: {}, timeZone: "UTC"
}));
assert.throws(RangeError, () => Temporal.ZonedDateTime.from("1976-11-18Z", null));
assert.throws(TypeError, () => Temporal.ZonedDateTime.from(
  "1976-11-18T00:00[UTC]", null
));
"#,
    ));
}

#[test]
fn plain_date_from_compare_equals_and_brand_checks() {
    assert!(pass(
        r#"
const leap = Temporal.PlainDate.from("2024-02-29");
const same = Temporal.PlainDate.from({ year: 2024, month: 2, day: 29 });
const later = Temporal.PlainDate.from("2024-03-01");
assert.sameValue(leap === Temporal.PlainDate.from(leap), false);
assert.sameValue(leap.equals(same), true);
assert.sameValue(leap.equals(later), false);
assert.sameValue(Temporal.PlainDate.compare(leap, same), 0);
assert.sameValue(Temporal.PlainDate.compare(leap, later), -1);
assert.sameValue(Temporal.PlainDate.compare(later, leap), 1);
assert.throws(TypeError, () => Temporal.PlainDate(2024, 2, 29));
assert.throws(TypeError, () => Temporal.PlainDate.prototype.year);
assert.throws(TypeError, () => Temporal.PlainDate.prototype.valueOf.call(leap));
assert.throws(RangeError, () => new Temporal.PlainDate(2023, 2, 29));
"#,
    ));
}

#[test]
fn duration_internal_slots_and_plain_date_arithmetic() {
    assert!(pass(
        r#"
const duration = new Temporal.Duration(1, 2, 3, 4, 5, 6, 7, 8, 9, 10);
assert.sameValue(duration.years, 1);
assert.sameValue(duration.months, 2);
assert.sameValue(duration.weeks, 3);
assert.sameValue(duration.days, 4);
assert.sameValue(duration.hours, 5);
assert.sameValue(duration.minutes, 6);
assert.sameValue(duration.seconds, 7);
assert.sameValue(duration.milliseconds, 8);
assert.sameValue(duration.microseconds, 9);
assert.sameValue(duration.nanoseconds, 10);
assert.sameValue(duration.sign, 1);
assert.sameValue(duration.blank, false);
assert.sameValue(new Temporal.Duration().blank, true);
assert.sameValue(Temporal.Duration.from("P1Y2M3W4DT5H6M7.00800901S").toString(),
                 "P1Y2M3W4DT5H6M7.00800901S");
assert.sameValue(duration.negated().years, -1);
assert.sameValue(duration.negated().abs().years, 1);
const time = Temporal.Duration.from({ days: 1, minutes: 5 });
assert.sameValue(time.add({ hours: 12, minutes: 5 }).toString(), "P1DT12H10M");
assert.sameValue(time.subtract({ minutes: 5 }).toString(), "P1D");
assert.sameValue(time.with({ days: 2, minutes: 10 }).toString(), "P2DT10M");
assert.sameValue(typeof time.toLocaleString(), "string");
assert.sameValue(Temporal.Duration.compare({ hours: 1 }, { minutes: 60 }), 0);
assert.sameValue(Temporal.Duration.compare({ hours: 2 }, { minutes: 60 }), 1);
assert.sameValue(Temporal.Duration.compare({ months: 1 }, { days: 31 }, {
  relativeTo: Temporal.PlainDate.from("2024-01-01")
}), 0);
assert.throws(RangeError, () => Temporal.Duration.compare({ months: 1 }, { days: 31 }));
assert.throws(TypeError, () => time.with({}));
assert.throws(RangeError, () => time.with({ minutes: -1 }));
assert.throws(RangeError, () => time.add({ months: 1 }));
assert.sameValue(Object.getPrototypeOf(duration), Temporal.Duration.prototype);
assert.sameValue(Object.prototype.toString.call(duration), "[object Temporal.Duration]");
assert.throws(TypeError, () => Temporal.Duration());
assert.throws(TypeError, () => Temporal.Duration.prototype.years);
assert.throws(RangeError, () => new Temporal.Duration(1, -1));

const jan31 = Temporal.PlainDate.from("2024-01-31");
assert.sameValue(jan31.add({ months: 1 }).toString(), "2024-02-29");
assert.sameValue(jan31.add(new Temporal.Duration(0, 1)).toString(), "2024-02-29");
assert.sameValue(jan31.subtract({ days: 31 }).toString(), "2023-12-31");
assert.throws(RangeError, () => jan31.add({ months: 1 }, { overflow: "reject" }));
"#,
    ));
}

#[test]
fn temporal_round_and_to_string_options_share_observable_coercion() {
    assert!(pass(
        r#"
const time = new Temporal.PlainTime(10, 15, 30, 500);
assert.sameValue(time.round({ smallestUnit: "minute", roundingMode: "halfExpand" }).toString(),
                 "10:16:00");
assert.sameValue(time.toString({ fractionalSecondDigits: 2 }), "10:15:30.50");

const dateTime = new Temporal.PlainDateTime(2024, 2, 29, 23, 59, 31);
assert.sameValue(dateTime.round("minute").toString(), "2024-03-01T00:00:00");
assert.sameValue(dateTime.toString({ smallestUnit: "minute" }), "2024-02-29T23:59");

const instant = Temporal.Instant.from("1970-01-01T00:00:30.500Z");
assert.sameValue(instant.round({ smallestUnit: "minute", roundingMode: "halfExpand" })
                        .epochNanoseconds, 60000000000n);
assert.sameValue(instant.toString({ fractionalSecondDigits: 3 }),
                 "1970-01-01T00:00:30.500Z");

const zoned = new Temporal.ZonedDateTime(30500500000n, "UTC");
assert.sameValue(zoned.round({ smallestUnit: "minute", roundingMode: "halfExpand" })
                       .epochNanoseconds, 60000000000n);
assert.sameValue(zoned.toString({
  fractionalSecondDigits: 2, offset: "never", timeZoneName: "never"
}), "1970-01-01T00:00:30.50");

const log = [];
const options = {};
for (const [name, value] of [
  ["roundingIncrement", 1], ["roundingMode", "halfExpand"], ["smallestUnit", "second"]
]) {
  Object.defineProperty(options, name, { get() { log.push(name); return value; } });
}
time.round(options);
assert.compareArray(log, ["roundingIncrement", "roundingMode", "smallestUnit"]);
"#,
    ));
}

#[test]
fn temporal_difference_methods_share_settings_and_observable_order() {
    assert!(pass(
        r#"
const time = new Temporal.PlainTime(10);
assert.sameValue(time.until(new Temporal.PlainTime(11, 30)).toString(), "PT1H30M");
assert.sameValue(time.since(new Temporal.PlainTime(9, 30)).toString(), "PT30M");

const dateTime = new Temporal.PlainDateTime(2024, 2, 28, 12);
const laterDateTime = new Temporal.PlainDateTime(2024, 3, 1, 13, 30);
assert.sameValue(dateTime.until(laterDateTime, { largestUnit: "days" }).toString(),
                 "P2DT1H30M");
assert.sameValue(laterDateTime.since(dateTime, { largestUnit: "days" }).toString(),
                 "P2DT1H30M");

const epoch = new Temporal.Instant(0n);
const later = new Temporal.Instant(3661500000000n);
assert.sameValue(epoch.until(later, { largestUnit: "hours" }).toString(), "PT1H1M1.5S");
assert.sameValue(later.since(epoch, { smallestUnit: "minute", roundingMode: "halfExpand" })
                            .toString(), "PT61M");

const beforeDst = Temporal.ZonedDateTime.from("2024-03-10T00:00-05:00[America/New_York]");
const afterDst = Temporal.ZonedDateTime.from("2024-03-11T00:00-04:00[America/New_York]");
assert.sameValue(beforeDst.until(afterDst, { largestUnit: "hours" }).toString(), "PT23H");
assert.sameValue(beforeDst.until(afterDst, { largestUnit: "days" }).toString(), "P1D");

const log = [];
const other = { toString() { log.push("other"); return "1970-01-01T01:00Z"; } };
const options = {};
for (const [name, value] of [
  ["largestUnit", "hours"], ["roundingIncrement", 1],
  ["roundingMode", "trunc"], ["smallestUnit", "minutes"]
]) {
  Object.defineProperty(options, name, { get() { log.push(name); return value; } });
}
epoch.until(other, options);
assert.compareArray(log, [
  "other", "largestUnit", "roundingIncrement", "roundingMode", "smallestUnit"
]);
"#,
    ));
}

#[test]
fn temporal_duration_slots_canonicalize_to_float64_precision() {
    assert!(pass(
        r#"
const start = new Temporal.Instant(0n);
const end = new Temporal.Instant(18446744073709551616n);
const result = start.until(end, { largestUnit: "microseconds" });
assert.sameValue(result.microseconds, 18446744073709552);
assert.sameValue(result.toString(), "PT18446744073.709552616S");
assert.sameValue(Temporal.Duration.compare(result.add({ microseconds: 1 }), result), 0);
"#,
    ));
}

#[test]
fn temporal_with_calendar_zone_and_transition_methods_preserve_slots() {
    assert!(pass(
        r#"
const time = new Temporal.PlainTime(12, 34, 56, 987, 654, 321);
assert.sameValue(time.with({ minute: 5 }).toString(), "12:05:56.987654321");

const dateTime = new Temporal.PlainDateTime(2024, 2, 29, 12, 34, 56, 987, 654, 321);
assert.sameValue(dateTime.with({ year: 2023 }, { overflow: "constrain" }).toString(),
                 "2023-02-28T12:34:56.987654321");
assert.sameValue(dateTime.withCalendar("ISO8601").calendarId, "iso8601");

const zoned = dateTime.toZonedDateTime("America/New_York");
assert.sameValue(zoned.timeZoneId, "America/New_York");
assert.sameValue(zoned.with({ hour: 1 }).hour, 1);
assert.sameValue(zoned.withCalendar("iso8601").calendarId, "iso8601");
assert.sameValue(zoned.startOfDay().hour, 0);
const transition = zoned.getTimeZoneTransition("next");
assert.sameValue(transition instanceof Temporal.ZonedDateTime, true);
assert.sameValue(new Temporal.ZonedDateTime(0n, "UTC")
  .getTimeZoneTransition({ direction: "next" }), null);

const log = [];
const fields = {};
for (const [name, value] of [
  ["calendar", undefined], ["timeZone", undefined], ["day", 1], ["hour", 2],
  ["microsecond", 3], ["millisecond", 4], ["minute", 5], ["month", 2],
  ["monthCode", "M02"], ["nanosecond", 7], ["offset", zoned.offset],
  ["second", 8], ["year", 2024]
]) {
  Object.defineProperty(fields, name, { get() { log.push(name); return value; } });
}
zoned.with(fields);
assert.compareArray(log, [
  "calendar", "timeZone", "day", "hour", "microsecond", "millisecond",
  "minute", "month", "monthCode", "nanosecond", "offset", "second", "year"
]);
"#,
    ));
}

#[test]
fn plain_date_to_zoned_date_time_reads_bag_before_converting_time() {
    assert!(pass(
        r#"
const log = [];
const plainTime = {};
for (const [name, value] of [
  ["hour", 2], ["microsecond", 3], ["millisecond", 4], ["minute", 30],
  ["nanosecond", 5], ["second", 6]
]) {
  Object.defineProperty(plainTime, name, {
    get() { log.push(`time.${name}`); return value; }
  });
}
const item = {};
Object.defineProperty(item, "timeZone", {
  get() { log.push("item.timeZone"); return "UTC"; }
});
Object.defineProperty(item, "plainTime", {
  get() { log.push("item.plainTime"); return plainTime; }
});
const result = new Temporal.PlainDate(2024, 2, 29).toZonedDateTime(item);
assert.sameValue(result.toString(), "2024-02-29T02:30:06.004003005+00:00[UTC]");
assert.compareArray(log, [
  "item.timeZone", "item.plainTime", "time.hour", "time.microsecond",
  "time.millisecond", "time.minute", "time.nanosecond", "time.second"
]);
"#,
    ));
}

#[test]
fn zoned_constructor_and_property_bag_use_distinct_time_zone_parsers() {
    assert!(pass(
        r#"
assert.throws(RangeError,
  () => new Temporal.ZonedDateTime(0n, "1997-12-04T12:34[+01:00]"));

const bag = {
  year: 1970, month: 1, day: 1,
  timeZone: "1997-12-04T12:34[+01:00]"
};
assert.sameValue(Temporal.ZonedDateTime.from(bag).timeZoneId, "+01:00");
"#,
    ));
}

#[test]
fn temporal_month_day_and_year_month_use_internal_slots_and_calendar_algorithms() {
    assert!(pass(
        r#"
const monthDay = new Temporal.PlainMonthDay(2, 29);
assert.sameValue(monthDay.monthCode, "M02");
assert.sameValue(monthDay.day, 29);
assert.sameValue(monthDay.calendarId, "iso8601");
assert.sameValue(monthDay.toString(), "02-29");
assert.sameValue(monthDay.with({ day: 28 }).toString(), "02-28");
assert.sameValue(monthDay.toPlainDate({ year: 2024 }).toString(), "2024-02-29");
assert.sameValue(Object.keys(monthDay).length, 0);
assert.sameValue(Object.getPrototypeOf(monthDay), Temporal.PlainMonthDay.prototype);

const yearMonth = new Temporal.PlainYearMonth(2024, 2);
assert.sameValue(yearMonth.year, 2024);
assert.sameValue(yearMonth.month, 2);
assert.sameValue(yearMonth.monthCode, "M02");
assert.sameValue(yearMonth.daysInMonth, 29);
assert.sameValue(yearMonth.inLeapYear, true);
assert.sameValue(yearMonth.add({ months: 11 }).toString(), "2025-01");
assert.sameValue(yearMonth.until(new Temporal.PlainYearMonth(2025, 4)).toString(), "P1Y2M");
assert.sameValue(yearMonth.toPlainDate({ day: 29 }).toString(), "2024-02-29");
assert.sameValue(Object.keys(yearMonth).length, 0);
assert.sameValue(Object.getPrototypeOf(yearMonth), Temporal.PlainYearMonth.prototype);

for (const value of [monthDay, yearMonth]) {
  assert.throws(TypeError, () => monthDay.with(value));
  assert.throws(TypeError, () => yearMonth.with(value));
}
"#,
    ));
}

#[test]
fn temporal_now_uses_precise_instants_and_date_now_uses_integer_milliseconds() {
    assert!(pass(
        r#"
const before = Date.now();
const instant = Temporal.Now.instant();
const after = Date.now();
const milliseconds = Number(instant.epochNanoseconds / 1000000n);
assert.sameValue(Number.isInteger(before), true);
assert.sameValue(Number.isInteger(after), true);
assert(milliseconds >= before);
assert(milliseconds <= after);
assert.sameValue(instant instanceof Temporal.Instant, true);
assert.sameValue(Temporal.Now.zonedDateTimeISO("UTC") instanceof Temporal.ZonedDateTime, true);
assert.sameValue(Temporal.Now.plainDateTimeISO("UTC") instanceof Temporal.PlainDateTime, true);
assert.sameValue(Temporal.Now.plainDateISO("UTC") instanceof Temporal.PlainDate, true);
assert.sameValue(Temporal.Now.plainTimeISO("UTC") instanceof Temporal.PlainTime, true);
assert.sameValue(typeof Temporal.Now.timeZoneId(), "string");
"#,
    ));
}

#[test]
fn plain_date_conversion_reads_zoned_internal_slots_without_getters() {
    assert!(pass(
        r#"
const zoned = new Temporal.ZonedDateTime(0n, "UTC");
for (const property of ["year", "month", "monthCode", "day", "calendar"]) {
  Object.defineProperty(Temporal.ZonedDateTime.prototype, property, {
    get() { throw new Test262Error(`must not read ${property}`); },
    configurable: true,
  });
}
assert.sameValue(Temporal.PlainDate.from(zoned).toString(), "1970-01-01");
assert.sameValue(Temporal.PlainDate.compare(zoned, new Temporal.PlainDate(1970, 1, 1)), 0);
"#,
    ));
}
