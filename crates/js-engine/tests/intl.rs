//! Intl data must be independent of public globals and survive a GC cycle.
use js_engine::{Engine, EngineConfig, ExecutionMode};

fn check(before: &str, after: &str) {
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
        engine
            .run(before)
            .unwrap_or_else(|e| panic!("{mode:?} before GC: {e:?}"));
        engine.collect_garbage();
        engine
            .run(after)
            .unwrap_or_else(|e| panic!("{mode:?} after GC: {e:?}"));
    }
}

#[test]
fn locale_slots_and_realm_prototypes_are_unobservable() {
    check(
        r#"
        const locale = new Intl.Locale('iw-il-u-kn', {firstDayOfWeek: 7});
        locale.toString = () => {throw "unexpected conversion"};
        if (Intl.getCanonicalLocales([locale, "he-IL-u-fw-sun-kn-true"]).join() !== 'he-IL-u-fw-sun-kn')
            throw "locale";
        const other = $262.createRealm().global;
        const target = new other.Function();
        target.prototype = null;
        const copy = Reflect.construct(Intl.Locale, [locale], target);
        if (Object.getPrototypeOf(copy) !== other.Intl.Locale.prototype) throw "realm";
        const ctor = Intl.Locale;
        const proto = Intl.Locale.prototype;
        Intl = null;
    "#,
        r#"
        if (Object.getPrototypeOf(new ctor("en")) !== proto ||
            copy.language !== "he" || locale.getWeekInfo().firstDay !== 7)
            throw "lost intrinsic";
    "#,
    );
}

#[test]
fn segment_iterators_share_utf16_input_but_advance_independently() {
    check(
        r#"
        const text = "\ud800a\u0301\ud83d\udc4d";
        const parts = new Intl.Segmenter().segment(text);
        const a = parts[Symbol.iterator](), b = parts[Symbol.iterator]();
        if (a.next().value.segment !== "\ud800" || parts.containing(4).index !== 3)
            throw "UTF-16";
    "#,
        r#"
        const item = a.next().value;
        if (item.index !== 1 || item.segment !== "a\u0301" || item.input !== text ||
            b.next().value.index !== 0 || a.next().value.index !== 3 || !a.next().done)
            throw "iterator";
    "#,
    );
}

#[test]
fn bound_comparison_and_list_elements_keep_their_original_values() {
    check(
        r#"
        const cmp = new Intl.Collator("en", {numeric:true}).compare;
        const fmt = new Intl.ListFormat("es", {style:"long"});
    "#,
        r#"
        if (cmp.call(null,"x2","x10") >= 0 || "i".toLocaleUpperCase("tr") !== "İ")
            throw "collation";
        if (fmt.format(["España","Italia"]) !== "España e Italia" ||
            fmt.formatToParts(["\udfff","a"])[0].value !== "\udfff") throw "list";
    "#,
    );
}

#[test]
fn formatting_bound_functions_and_input_types_survive_collection() {
    check(
        r#"
        const dt = new Intl.DateTimeFormat("en-US", {timeZone:"+05:30", hour:"numeric",
            minute:"numeric", hour12:false}).format;
        const decimal = new Intl.NumberFormat("en-US", {useGrouping:false}).format;
        const local = new Temporal.PlainDateTime(1970, 1, 1, 1, 2);
        const instant = new Temporal.Instant(0n);
        "#,
        r#"
        if (dt(local) !== "01:02" || dt(0) !== "05:30" || dt(instant) !== "05:30")
            throw "plain and zoned inputs";
        if (decimal(9007199254740993n) !== "9007199254740993")
            throw "lost integer precision";
        "#,
    );
}

#[test]
fn formatting_preserves_observable_order_and_unicode() {
    check(
        r#"
        const fmt = new Intl.DateTimeFormat("en", {
            year:"numeric", month:"short", day:"numeric", timeZone:"UTC"});
        const calls = [];
        const values = [{toLocaleString(...args) {
            calls.push(...args); values[1] = null; return "\ud800";
        }}, 0];
        "#,
        r#"
        if (values.toLocaleString("de", 2, 3) !== "\ud800," || calls.join("/") !== "de/2")
            throw "wrong order or UTF-16";
        const parts = fmt.formatRangeToParts(0, 86400000);
        if (parts.map(p => p.value).join("") !== fmt.formatRange(0, 86400000) ||
            parts.find(p => p.type === "month").source !== "shared" ||
            parts.filter(p => p.type === "day").map(p => p.source).join() !== "startRange,endRange")
            throw "inconsistent date interval";
        "#,
    );
}

#[test]
fn supplemental_data_and_number_parts_are_reusable() {
    check(
        r#"
        const names = new Intl.DisplayNames("en", {type:"region"});
        const duration = new Intl.DurationFormat("en", {style:"digital"});
        const relative = new Intl.RelativeTimeFormat("en", {numeric:"auto"});
        const plural = new Intl.PluralRules("ar");
        "#,
        r#"
        if (names.of("JP") !== "Japan" || plural.select(2) !== "two" ||
            relative.format(-1,"day") !== "yesterday") throw "CLDR selection";
        const value = {hours:1, minutes:2, seconds:3};
        if (duration.format(value) !== "1:02:03" ||
            duration.formatToParts(value).map(p => p.value).join("") !== duration.format(value))
            throw "duration";
        "#,
    );
}
