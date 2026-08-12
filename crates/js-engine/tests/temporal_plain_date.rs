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

for (const name of ["PlainDate", "Duration"]) {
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

const year = Object.getOwnPropertyDescriptor(Temporal.PlainDate.prototype, "year");
assert.sameValue(typeof year.get, "function");
assert.sameValue(year.set, undefined);
assert.sameValue(year.enumerable, false);
assert.sameValue(year.configurable, true);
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
