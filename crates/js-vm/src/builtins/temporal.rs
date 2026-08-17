//! Temporal 全家桶（PlainDate/Time/DateTime/Duration/Instant/ZonedDateTime/Now/Calendar/TimeZone）（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


pub(crate) fn install_temporal_intrinsics(realm: &mut js_runtime::Realm) {
    use id::*;
    let function_proto = realm.function_proto.clone();
    let prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = prototype.borrow_mut();
        data.class = "Temporal.PlainDate";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let constructor = native_fn_with_length("PlainDate", TEMPORAL_PLAIN_DATE_CTOR, 3);
    if let Some(function) = constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_PLAIN_DATE_FROM, 1),
            ("compare", TEMPORAL_PLAIN_DATE_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: Attribute {
                        writable: true,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
    }
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    {
        let mut data = prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_DATE_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_DATE_WITH, 1),
            ("withCalendar", TEMPORAL_PLAIN_DATE_WITH_CALENDAR, 1),
            ("until", TEMPORAL_PLAIN_DATE_UNTIL, 1),
            ("since", TEMPORAL_PLAIN_DATE_SINCE, 1),
            ("add", TEMPORAL_PLAIN_DATE_ADD, 1),
            ("subtract", TEMPORAL_PLAIN_DATE_SUBTRACT, 1),
            ("toPlainDateTime", TEMPORAL_PLAIN_DATE_TO_PLAIN_DATE_TIME, 0),
            ("toPlainMonthDay", TEMPORAL_PLAIN_DATE_TO_PLAIN_MONTH_DAY, 0),
            (
                "toPlainYearMonth",
                TEMPORAL_PLAIN_DATE_TO_PLAIN_YEAR_MONTH,
                0,
            ),
            ("toZonedDateTime", TEMPORAL_PLAIN_DATE_TO_ZONED_DATE_TIME, 1),
            ("toString", TEMPORAL_PLAIN_DATE_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_DATE_TO_JSON, 0),
            ("toLocaleString", TEMPORAL_PLAIN_DATE_TO_LOCALE_STRING, 0),
            ("valueOf", TEMPORAL_PLAIN_DATE_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("year", TEMPORAL_PLAIN_DATE_YEAR),
            ("month", TEMPORAL_PLAIN_DATE_MONTH),
            ("monthCode", TEMPORAL_PLAIN_DATE_MONTH_CODE),
            ("day", TEMPORAL_PLAIN_DATE_DAY),
            ("dayOfWeek", TEMPORAL_PLAIN_DATE_DAY_OF_WEEK),
            ("dayOfYear", TEMPORAL_PLAIN_DATE_DAY_OF_YEAR),
            ("weekOfYear", TEMPORAL_PLAIN_DATE_WEEK_OF_YEAR),
            ("yearOfWeek", TEMPORAL_PLAIN_DATE_YEAR_OF_WEEK),
            ("daysInWeek", TEMPORAL_PLAIN_DATE_DAYS_IN_WEEK),
            ("daysInMonth", TEMPORAL_PLAIN_DATE_DAYS_IN_MONTH),
            ("daysInYear", TEMPORAL_PLAIN_DATE_DAYS_IN_YEAR),
            ("monthsInYear", TEMPORAL_PLAIN_DATE_MONTHS_IN_YEAR),
            ("inLeapYear", TEMPORAL_PLAIN_DATE_IN_LEAP_YEAR),
            ("calendarId", TEMPORAL_PLAIN_DATE_CALENDAR_ID),
            ("era", TEMPORAL_PLAIN_DATE_ERA),
            ("eraYear", TEMPORAL_PLAIN_DATE_ERA_YEAR),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainDate"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_date_proto = Some(prototype);

    let duration_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = duration_prototype.borrow_mut();
        data.class = "Temporal.Duration";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let duration_constructor = native_fn_with_length("Duration", TEMPORAL_DURATION_CTOR, 0);
    if let Some(function) = duration_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(duration_prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        let from = native_fn_with_length("from", TEMPORAL_DURATION_FROM, 1);
        if let Some(function) = from.as_function() {
            function.object.borrow_mut().proto = function_proto.clone();
        }
        object.insert_string_property(
            "from".into(),
            PropertyDescriptor::Data {
                value: from,
                attr: method_attr,
            },
        );
        let compare = native_fn_with_length("compare", TEMPORAL_DURATION_COMPARE, 2);
        if let Some(function) = compare.as_function() {
            function.object.borrow_mut().proto = function_proto.clone();
        }
        object.insert_string_property(
            "compare".into(),
            PropertyDescriptor::Data {
                value: compare,
                attr: method_attr,
            },
        );
    }
    {
        let mut data = duration_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: duration_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("add", TEMPORAL_DURATION_ADD, 1),
            ("subtract", TEMPORAL_DURATION_SUBTRACT, 1),
            ("with", TEMPORAL_DURATION_WITH, 1),
            ("round", TEMPORAL_DURATION_ROUND, 1),
            ("total", TEMPORAL_DURATION_TOTAL, 1),
            ("negated", TEMPORAL_DURATION_NEGATED, 0),
            ("abs", TEMPORAL_DURATION_ABS, 0),
            ("toString", TEMPORAL_DURATION_TO_STRING, 0),
            ("toJSON", TEMPORAL_DURATION_TO_JSON, 0),
            ("toLocaleString", TEMPORAL_DURATION_TO_LOCALE_STRING, 0),
            ("valueOf", TEMPORAL_DURATION_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("years", TEMPORAL_DURATION_YEARS),
            ("months", TEMPORAL_DURATION_MONTHS),
            ("weeks", TEMPORAL_DURATION_WEEKS),
            ("days", TEMPORAL_DURATION_DAYS),
            ("hours", TEMPORAL_DURATION_HOURS),
            ("minutes", TEMPORAL_DURATION_MINUTES),
            ("seconds", TEMPORAL_DURATION_SECONDS),
            ("milliseconds", TEMPORAL_DURATION_MILLISECONDS),
            ("microseconds", TEMPORAL_DURATION_MICROSECONDS),
            ("nanoseconds", TEMPORAL_DURATION_NANOSECONDS),
            ("sign", TEMPORAL_DURATION_SIGN),
            ("blank", TEMPORAL_DURATION_BLANK),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.Duration"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_duration_proto = Some(duration_prototype);

    let plain_date_time_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = plain_date_time_prototype.borrow_mut();
        data.class = "Temporal.PlainDateTime";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let plain_date_time_constructor =
        native_fn_with_length("PlainDateTime", TEMPORAL_PLAIN_DATE_TIME_CTOR, 3);
    if let Some(function) = plain_date_time_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(plain_date_time_prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_PLAIN_DATE_TIME_FROM, 1),
            ("compare", TEMPORAL_PLAIN_DATE_TIME_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = plain_date_time_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: plain_date_time_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_DATE_TIME_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_DATE_TIME_WITH, 1),
            ("round", TEMPORAL_PLAIN_DATE_TIME_ROUND, 1),
            ("until", TEMPORAL_PLAIN_DATE_TIME_UNTIL, 1),
            ("since", TEMPORAL_PLAIN_DATE_TIME_SINCE, 1),
            ("withCalendar", TEMPORAL_PLAIN_DATE_TIME_WITH_CALENDAR, 1),
            (
                "toZonedDateTime",
                TEMPORAL_PLAIN_DATE_TIME_TO_ZONED_DATE_TIME,
                1,
            ),
            ("add", TEMPORAL_PLAIN_DATE_TIME_ADD, 1),
            ("subtract", TEMPORAL_PLAIN_DATE_TIME_SUBTRACT, 1),
            ("toPlainDate", TEMPORAL_PLAIN_DATE_TIME_TO_PLAIN_DATE, 0),
            ("toPlainTime", TEMPORAL_PLAIN_DATE_TIME_TO_PLAIN_TIME, 0),
            ("withPlainTime", TEMPORAL_PLAIN_DATE_TIME_WITH_PLAIN_TIME, 0),
            ("toString", TEMPORAL_PLAIN_DATE_TIME_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_DATE_TIME_TO_JSON, 0),
            (
                "toLocaleString",
                TEMPORAL_PLAIN_DATE_TIME_TO_LOCALE_STRING,
                0,
            ),
            ("valueOf", TEMPORAL_PLAIN_DATE_TIME_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("year", TEMPORAL_PLAIN_DATE_TIME_YEAR),
            ("month", TEMPORAL_PLAIN_DATE_TIME_MONTH),
            ("monthCode", TEMPORAL_PLAIN_DATE_TIME_MONTH_CODE),
            ("day", TEMPORAL_PLAIN_DATE_TIME_DAY),
            ("hour", TEMPORAL_PLAIN_DATE_TIME_HOUR),
            ("minute", TEMPORAL_PLAIN_DATE_TIME_MINUTE),
            ("second", TEMPORAL_PLAIN_DATE_TIME_SECOND),
            ("millisecond", TEMPORAL_PLAIN_DATE_TIME_MILLISECOND),
            ("microsecond", TEMPORAL_PLAIN_DATE_TIME_MICROSECOND),
            ("nanosecond", TEMPORAL_PLAIN_DATE_TIME_NANOSECOND),
            ("calendarId", TEMPORAL_PLAIN_DATE_TIME_CALENDAR_ID),
            ("dayOfWeek", TEMPORAL_PLAIN_DATE_TIME_DAY_OF_WEEK),
            ("dayOfYear", TEMPORAL_PLAIN_DATE_TIME_DAY_OF_YEAR),
            ("weekOfYear", TEMPORAL_PLAIN_DATE_TIME_WEEK_OF_YEAR),
            ("yearOfWeek", TEMPORAL_PLAIN_DATE_TIME_YEAR_OF_WEEK),
            ("daysInWeek", TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_WEEK),
            ("daysInMonth", TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_MONTH),
            ("daysInYear", TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_YEAR),
            ("monthsInYear", TEMPORAL_PLAIN_DATE_TIME_MONTHS_IN_YEAR),
            ("inLeapYear", TEMPORAL_PLAIN_DATE_TIME_IN_LEAP_YEAR),
            ("era", TEMPORAL_PLAIN_DATE_TIME_ERA),
            ("eraYear", TEMPORAL_PLAIN_DATE_TIME_ERA_YEAR),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainDateTime"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_date_time_proto = Some(plain_date_time_prototype);

    let plain_time_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = plain_time_prototype.borrow_mut();
        data.class = "Temporal.PlainTime";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let plain_time_constructor = native_fn_with_length("PlainTime", TEMPORAL_PLAIN_TIME_CTOR, 0);
    if let Some(function) = plain_time_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(plain_time_prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_PLAIN_TIME_FROM, 1),
            ("compare", TEMPORAL_PLAIN_TIME_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = plain_time_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: plain_time_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_TIME_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_TIME_WITH, 1),
            ("round", TEMPORAL_PLAIN_TIME_ROUND, 1),
            ("until", TEMPORAL_PLAIN_TIME_UNTIL, 1),
            ("since", TEMPORAL_PLAIN_TIME_SINCE, 1),
            ("add", TEMPORAL_PLAIN_TIME_ADD, 1),
            ("subtract", TEMPORAL_PLAIN_TIME_SUBTRACT, 1),
            ("toString", TEMPORAL_PLAIN_TIME_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_TIME_TO_JSON, 0),
            ("toLocaleString", TEMPORAL_PLAIN_TIME_TO_LOCALE_STRING, 0),
            ("valueOf", TEMPORAL_PLAIN_TIME_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("hour", TEMPORAL_PLAIN_TIME_HOUR),
            ("minute", TEMPORAL_PLAIN_TIME_MINUTE),
            ("second", TEMPORAL_PLAIN_TIME_SECOND),
            ("millisecond", TEMPORAL_PLAIN_TIME_MILLISECOND),
            ("microsecond", TEMPORAL_PLAIN_TIME_MICROSECOND),
            ("nanosecond", TEMPORAL_PLAIN_TIME_NANOSECOND),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainTime"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_time_proto = Some(plain_time_prototype);

    let instant_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = instant_prototype.borrow_mut();
        data.class = "Temporal.Instant";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let instant_constructor = native_fn_with_length("Instant", TEMPORAL_INSTANT_CTOR, 1);
    if let Some(function) = instant_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(instant_prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_INSTANT_FROM, 1),
            (
                "fromEpochMilliseconds",
                TEMPORAL_INSTANT_FROM_EPOCH_MILLISECONDS,
                1,
            ),
            (
                "fromEpochNanoseconds",
                TEMPORAL_INSTANT_FROM_EPOCH_NANOSECONDS,
                1,
            ),
            ("compare", TEMPORAL_INSTANT_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = instant_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: instant_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_INSTANT_EQUALS, 1),
            ("round", TEMPORAL_INSTANT_ROUND, 1),
            ("until", TEMPORAL_INSTANT_UNTIL, 1),
            ("since", TEMPORAL_INSTANT_SINCE, 1),
            ("add", TEMPORAL_INSTANT_ADD, 1),
            ("subtract", TEMPORAL_INSTANT_SUBTRACT, 1),
            (
                "toZonedDateTimeISO",
                TEMPORAL_INSTANT_TO_ZONED_DATE_TIME_ISO,
                1,
            ),
            ("toString", TEMPORAL_INSTANT_TO_STRING, 0),
            ("toJSON", TEMPORAL_INSTANT_TO_JSON, 0),
            ("toLocaleString", TEMPORAL_INSTANT_TO_LOCALE_STRING, 0),
            ("valueOf", TEMPORAL_INSTANT_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("epochMilliseconds", TEMPORAL_INSTANT_EPOCH_MILLISECONDS),
            ("epochNanoseconds", TEMPORAL_INSTANT_EPOCH_NANOSECONDS),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.Instant"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_instant_proto = Some(instant_prototype);

    let zoned_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = zoned_prototype.borrow_mut();
        data.class = "Temporal.ZonedDateTime";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let zoned_constructor =
        native_fn_with_length("ZonedDateTime", TEMPORAL_ZONED_DATE_TIME_CTOR, 2);
    if let Some(function) = zoned_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(zoned_prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_ZONED_DATE_TIME_FROM, 1),
            ("compare", TEMPORAL_ZONED_DATE_TIME_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = zoned_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: zoned_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_ZONED_DATE_TIME_EQUALS, 1),
            ("with", TEMPORAL_ZONED_DATE_TIME_WITH, 1),
            ("round", TEMPORAL_ZONED_DATE_TIME_ROUND, 1),
            ("until", TEMPORAL_ZONED_DATE_TIME_UNTIL, 1),
            ("since", TEMPORAL_ZONED_DATE_TIME_SINCE, 1),
            ("withCalendar", TEMPORAL_ZONED_DATE_TIME_WITH_CALENDAR, 1),
            ("startOfDay", TEMPORAL_ZONED_DATE_TIME_START_OF_DAY, 0),
            (
                "getTimeZoneTransition",
                TEMPORAL_ZONED_DATE_TIME_GET_TIME_ZONE_TRANSITION,
                1,
            ),
            ("add", TEMPORAL_ZONED_DATE_TIME_ADD, 1),
            ("subtract", TEMPORAL_ZONED_DATE_TIME_SUBTRACT, 1),
            ("withTimeZone", TEMPORAL_ZONED_DATE_TIME_WITH_TIME_ZONE, 1),
            ("toInstant", TEMPORAL_ZONED_DATE_TIME_TO_INSTANT, 0),
            ("toPlainDate", TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_DATE, 0),
            ("toPlainTime", TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_TIME, 0),
            (
                "toPlainDateTime",
                TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_DATE_TIME,
                0,
            ),
            ("withPlainTime", TEMPORAL_ZONED_DATE_TIME_WITH_PLAIN_TIME, 0),
            ("toString", TEMPORAL_ZONED_DATE_TIME_TO_STRING, 0),
            ("toJSON", TEMPORAL_ZONED_DATE_TIME_TO_JSON, 0),
            (
                "toLocaleString",
                TEMPORAL_ZONED_DATE_TIME_TO_LOCALE_STRING,
                0,
            ),
            ("valueOf", TEMPORAL_ZONED_DATE_TIME_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            (
                "epochMilliseconds",
                TEMPORAL_ZONED_DATE_TIME_EPOCH_MILLISECONDS,
            ),
            (
                "epochNanoseconds",
                TEMPORAL_ZONED_DATE_TIME_EPOCH_NANOSECONDS,
            ),
            ("timeZoneId", TEMPORAL_ZONED_DATE_TIME_TIME_ZONE_ID),
            ("calendarId", TEMPORAL_ZONED_DATE_TIME_CALENDAR_ID),
            ("calendar", TEMPORAL_ZONED_DATE_TIME_CALENDAR_ID),
            ("year", TEMPORAL_ZONED_DATE_TIME_YEAR),
            ("month", TEMPORAL_ZONED_DATE_TIME_MONTH),
            ("monthCode", TEMPORAL_ZONED_DATE_TIME_MONTH_CODE),
            ("day", TEMPORAL_ZONED_DATE_TIME_DAY),
            ("hour", TEMPORAL_ZONED_DATE_TIME_HOUR),
            ("minute", TEMPORAL_ZONED_DATE_TIME_MINUTE),
            ("second", TEMPORAL_ZONED_DATE_TIME_SECOND),
            ("millisecond", TEMPORAL_ZONED_DATE_TIME_MILLISECOND),
            ("microsecond", TEMPORAL_ZONED_DATE_TIME_MICROSECOND),
            ("nanosecond", TEMPORAL_ZONED_DATE_TIME_NANOSECOND),
            ("offset", TEMPORAL_ZONED_DATE_TIME_OFFSET),
            (
                "offsetNanoseconds",
                TEMPORAL_ZONED_DATE_TIME_OFFSET_NANOSECONDS,
            ),
            ("dayOfWeek", TEMPORAL_ZONED_DATE_TIME_DAY_OF_WEEK),
            ("dayOfYear", TEMPORAL_ZONED_DATE_TIME_DAY_OF_YEAR),
            ("weekOfYear", TEMPORAL_ZONED_DATE_TIME_WEEK_OF_YEAR),
            ("yearOfWeek", TEMPORAL_ZONED_DATE_TIME_YEAR_OF_WEEK),
            ("daysInWeek", TEMPORAL_ZONED_DATE_TIME_DAYS_IN_WEEK),
            ("daysInMonth", TEMPORAL_ZONED_DATE_TIME_DAYS_IN_MONTH),
            ("daysInYear", TEMPORAL_ZONED_DATE_TIME_DAYS_IN_YEAR),
            ("monthsInYear", TEMPORAL_ZONED_DATE_TIME_MONTHS_IN_YEAR),
            ("inLeapYear", TEMPORAL_ZONED_DATE_TIME_IN_LEAP_YEAR),
            ("hoursInDay", TEMPORAL_ZONED_DATE_TIME_HOURS_IN_DAY),
            ("era", TEMPORAL_ZONED_DATE_TIME_ERA),
            ("eraYear", TEMPORAL_ZONED_DATE_TIME_ERA_YEAR),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.ZonedDateTime"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_zoned_date_time_proto = Some(zoned_prototype);

    let plain_month_day_constructor =
        install_temporal_plain_month_day_intrinsic(realm, &function_proto, method_attr);
    let plain_year_month_constructor =
        install_temporal_plain_year_month_intrinsic(realm, &function_proto, method_attr);
    let temporal_now = install_temporal_now_intrinsic(realm, &function_proto, method_attr);

    let temporal = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = temporal.borrow_mut();
        data.class = "Temporal";
        data.proto = realm.object_proto.clone().map(Value::object);
        for (name, value) in [
            ("PlainDate", constructor),
            ("PlainDateTime", plain_date_time_constructor),
            ("PlainTime", plain_time_constructor),
            ("Instant", instant_constructor),
            ("Duration", duration_constructor),
            ("ZonedDateTime", zoned_constructor),
            ("PlainMonthDay", plain_month_day_constructor),
            ("PlainYearMonth", plain_year_month_constructor),
            ("Now", temporal_now),
        ] {
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value,
                    attr: method_attr,
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm
        .globals
        .insert("Temporal".into(), Value::object(temporal));
}

pub fn install_temporal_now_intrinsic(
    realm: &mut js_runtime::Realm,
    function_proto: &Option<Value>,
    method_attr: Attribute,
) -> Value {
    use id::*;
    let now = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = now.borrow_mut();
        data.class = "Temporal.Now";
        data.proto = realm.object_proto.clone().map(Value::object);
        for (name, native, length) in [
            ("instant", TEMPORAL_NOW_INSTANT, 0),
            ("zonedDateTimeISO", TEMPORAL_NOW_ZONED_DATE_TIME_ISO, 0),
            ("plainDateTimeISO", TEMPORAL_NOW_PLAIN_DATE_TIME_ISO, 0),
            ("plainDateISO", TEMPORAL_NOW_PLAIN_DATE_ISO, 0),
            ("plainTimeISO", TEMPORAL_NOW_PLAIN_TIME_ISO, 0),
            ("timeZoneId", TEMPORAL_NOW_TIME_ZONE_ID, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.Now"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    Value::object(now)
}

pub fn install_temporal_plain_month_day_intrinsic(
    realm: &mut js_runtime::Realm,
    function_proto: &Option<Value>,
    method_attr: Attribute,
) -> Value {
    use id::*;
    let prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = prototype.borrow_mut();
        data.class = "Temporal.PlainMonthDay";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let constructor = native_fn_with_length("PlainMonthDay", TEMPORAL_PLAIN_MONTH_DAY_CTOR, 2);
    if let Some(function) = constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        let from = native_fn_with_length("from", TEMPORAL_PLAIN_MONTH_DAY_FROM, 1);
        if let Some(function) = from.as_function() {
            function.object.borrow_mut().proto = function_proto.clone();
        }
        object.insert_string_property(
            "from".into(),
            PropertyDescriptor::Data {
                value: from,
                attr: method_attr,
            },
        );
    }
    {
        let mut data = prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_MONTH_DAY_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_MONTH_DAY_WITH, 1),
            ("toPlainDate", TEMPORAL_PLAIN_MONTH_DAY_TO_PLAIN_DATE, 1),
            ("toString", TEMPORAL_PLAIN_MONTH_DAY_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_MONTH_DAY_TO_JSON, 0),
            (
                "toLocaleString",
                TEMPORAL_PLAIN_MONTH_DAY_TO_LOCALE_STRING,
                0,
            ),
            ("valueOf", TEMPORAL_PLAIN_MONTH_DAY_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("monthCode", TEMPORAL_PLAIN_MONTH_DAY_MONTH_CODE),
            ("day", TEMPORAL_PLAIN_MONTH_DAY_DAY),
            ("calendarId", TEMPORAL_PLAIN_MONTH_DAY_CALENDAR_ID),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainMonthDay"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_month_day_proto = Some(prototype);
    constructor
}

pub fn install_temporal_plain_year_month_intrinsic(
    realm: &mut js_runtime::Realm,
    function_proto: &Option<Value>,
    method_attr: Attribute,
) -> Value {
    use id::*;
    let prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = prototype.borrow_mut();
        data.class = "Temporal.PlainYearMonth";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let constructor = native_fn_with_length("PlainYearMonth", TEMPORAL_PLAIN_YEAR_MONTH_CTOR, 2);
    if let Some(function) = constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_PLAIN_YEAR_MONTH_FROM, 1),
            ("compare", TEMPORAL_PLAIN_YEAR_MONTH_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_YEAR_MONTH_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_YEAR_MONTH_WITH, 1),
            ("add", TEMPORAL_PLAIN_YEAR_MONTH_ADD, 1),
            ("subtract", TEMPORAL_PLAIN_YEAR_MONTH_SUBTRACT, 1),
            ("until", TEMPORAL_PLAIN_YEAR_MONTH_UNTIL, 1),
            ("since", TEMPORAL_PLAIN_YEAR_MONTH_SINCE, 1),
            ("toPlainDate", TEMPORAL_PLAIN_YEAR_MONTH_TO_PLAIN_DATE, 1),
            ("toString", TEMPORAL_PLAIN_YEAR_MONTH_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_YEAR_MONTH_TO_JSON, 0),
            (
                "toLocaleString",
                TEMPORAL_PLAIN_YEAR_MONTH_TO_LOCALE_STRING,
                0,
            ),
            ("valueOf", TEMPORAL_PLAIN_YEAR_MONTH_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("year", TEMPORAL_PLAIN_YEAR_MONTH_YEAR),
            ("month", TEMPORAL_PLAIN_YEAR_MONTH_MONTH),
            ("monthCode", TEMPORAL_PLAIN_YEAR_MONTH_MONTH_CODE),
            ("daysInMonth", TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_MONTH),
            ("daysInYear", TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_YEAR),
            ("monthsInYear", TEMPORAL_PLAIN_YEAR_MONTH_MONTHS_IN_YEAR),
            ("inLeapYear", TEMPORAL_PLAIN_YEAR_MONTH_IN_LEAP_YEAR),
            ("calendarId", TEMPORAL_PLAIN_YEAR_MONTH_CALENDAR_ID),
            ("era", TEMPORAL_PLAIN_YEAR_MONTH_ERA),
            ("eraYear", TEMPORAL_PLAIN_YEAR_MONTH_ERA_YEAR),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainYearMonth"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_year_month_proto = Some(prototype);
    constructor
}

pub fn temporal_error_value(error: temporal_rs::TemporalError) -> Value {
    use temporal_rs::error::ErrorKind;
    let message = error.to_string();
    match error.kind() {
        ErrorKind::Type => type_error_value(&message),
        ErrorKind::Syntax | ErrorKind::Range => range_error_value(&message),
        ErrorKind::Generic | ErrorKind::Assert => {
            error_ctor(&Value::undefined(), &[Value::string(message)], "Error")
        }
    }
}

pub fn temporal_plain_date_value(this: &Value) -> Result<temporal_rs::PlainDate, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal() {
            Some(js_runtime::object::TemporalValue::PlainDate(date)) => Some(date.clone()),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainDate method called on incompatible receiver",
            ))
        })
}

pub fn temporal_plain_date_object(
    interp: &Interpreter,
    date: temporal_rs::PlainDate,
) -> Result<Value, InterpError> {
    let prototype = interp
        .temporal_plain_date_prototype()
        .ok_or_else(|| InterpError::Internal("Temporal.PlainDate prototype is missing".into()))?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainDate";
        data.proto = Some(prototype);
        data.set_temporal(Some(js_runtime::object::TemporalValue::PlainDate(date)));
    }
    Ok(Value::object(object))
}

pub fn temporal_plain_month_day_value(this: &Value) -> Result<temporal_rs::PlainMonthDay, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal() {
            Some(js_runtime::object::TemporalValue::PlainMonthDay(month_day)) => {
                Some(month_day.clone())
            }
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainMonthDay method called on incompatible receiver",
            ))
        })
}

pub fn temporal_plain_month_day_object(
    interp: &Interpreter,
    month_day: temporal_rs::PlainMonthDay,
) -> Result<Value, InterpError> {
    let prototype = interp.temporal_plain_month_day_prototype().ok_or_else(|| {
        InterpError::Internal("Temporal.PlainMonthDay prototype is missing".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainMonthDay";
        data.proto = Some(prototype);
        data.set_temporal(Some(js_runtime::object::TemporalValue::PlainMonthDay(month_day)));
    }
    Ok(Value::object(object))
}

pub fn temporal_plain_year_month_value(
    this: &Value,
) -> Result<temporal_rs::PlainYearMonth, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal() {
            Some(js_runtime::object::TemporalValue::PlainYearMonth(year_month)) => {
                Some(year_month.clone())
            }
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainYearMonth method called on incompatible receiver",
            ))
        })
}

pub fn temporal_plain_year_month_object(
    interp: &Interpreter,
    year_month: temporal_rs::PlainYearMonth,
) -> Result<Value, InterpError> {
    let prototype = interp
        .temporal_plain_year_month_prototype()
        .ok_or_else(|| {
            InterpError::Internal("Temporal.PlainYearMonth prototype is missing".into())
        })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainYearMonth";
        data.proto = Some(prototype);
        data.set_temporal(Some(js_runtime::object::TemporalValue::PlainYearMonth(
            year_month,
        )));
    }
    Ok(Value::object(object))
}

pub fn temporal_plain_year_month_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let year_month = temporal_plain_year_month_value(this)?;
    Ok(match native {
        TEMPORAL_PLAIN_YEAR_MONTH_YEAR => Value::integer(year_month.year()),
        TEMPORAL_PLAIN_YEAR_MONTH_MONTH => Value::integer(i32::from(year_month.month())),
        TEMPORAL_PLAIN_YEAR_MONTH_MONTH_CODE => Value::string(year_month.month_code().as_str()),
        TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_MONTH => {
            Value::integer(i32::from(year_month.days_in_month()))
        }
        TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_YEAR => {
            Value::integer(i32::from(year_month.days_in_year()))
        }
        TEMPORAL_PLAIN_YEAR_MONTH_MONTHS_IN_YEAR => {
            Value::integer(i32::from(year_month.months_in_year()))
        }
        TEMPORAL_PLAIN_YEAR_MONTH_IN_LEAP_YEAR => Value::boolean(year_month.in_leap_year()),
        TEMPORAL_PLAIN_YEAR_MONTH_CALENDAR_ID => Value::string(year_month.calendar_id()),
        TEMPORAL_PLAIN_YEAR_MONTH_ERA => year_month
            .era()
            .map_or_else(Value::undefined, |value| Value::string(value.to_string())),
        TEMPORAL_PLAIN_YEAR_MONTH_ERA_YEAR => year_month
            .era_year()
            .map_or_else(Value::undefined, Value::integer),
        _ => unreachable!("unknown Temporal.PlainYearMonth getter"),
    })
}

pub fn temporal_plain_date_time_value(this: &Value) -> Result<temporal_rs::PlainDateTime, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal() {
            Some(js_runtime::object::TemporalValue::PlainDateTime(date_time)) => {
                Some(date_time.clone())
            }
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainDateTime method called on incompatible receiver",
            ))
        })
}

pub fn temporal_plain_date_time_object(
    interp: &Interpreter,
    date_time: temporal_rs::PlainDateTime,
) -> Result<Value, InterpError> {
    let prototype = interp.temporal_plain_date_time_prototype().ok_or_else(|| {
        InterpError::Internal("Temporal.PlainDateTime prototype is missing".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainDateTime";
        data.proto = Some(prototype);
        data.set_temporal(Some(js_runtime::object::TemporalValue::PlainDateTime(date_time)));
    }
    Ok(Value::object(object))
}

pub fn temporal_plain_time_value(this: &Value) -> Result<temporal_rs::PlainTime, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal() {
            Some(js_runtime::object::TemporalValue::PlainTime(time)) => Some(*time),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainTime method called on incompatible receiver",
            ))
        })
}

pub fn temporal_plain_time_object(
    interp: &Interpreter,
    time: temporal_rs::PlainTime,
) -> Result<Value, InterpError> {
    let prototype = interp
        .temporal_plain_time_prototype()
        .ok_or_else(|| InterpError::Internal("Temporal.PlainTime prototype is missing".into()))?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainTime";
        data.proto = Some(prototype);
        data.set_temporal(Some(js_runtime::object::TemporalValue::PlainTime(time)));
    }
    Ok(Value::object(object))
}

pub fn temporal_instant_value(this: &Value) -> Result<temporal_rs::Instant, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal() {
            Some(js_runtime::object::TemporalValue::Instant(instant)) => Some(*instant),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.Instant method called on incompatible receiver",
            ))
        })
}

pub fn to_temporal_instant(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::Instant, InterpError> {
    if let Ok(instant) = temporal_instant_value(&value) {
        return Ok(instant);
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        // ToTemporalInstant step 1.b fast path: a ZonedDateTime has an
        // [[InitializedTemporalZonedDateTime]] internal slot, so read its
        // [[Nanoseconds]] directly rather than coercing through a string.
        return Ok(zoned.to_instant());
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let ValueData::String(source) = primitive.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Instant input must be a string or Instant",
        )));
    };
    temporal_rs::Instant::from_utf8(source.as_bytes())
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

/// ToIntegerWithTruncation ( argument ): ToNumber then truncate toward zero.
/// A **NaN** result throws a RangeError (this is the Temporal spec resolution
/// — `undefined` and non-numeric strings coerce to NaN and are rejected, while
/// `null`/booleans/`"1.5"` yield 0/1/1 and pass). The generic
/// `to_integer_or_infinity` maps NaN to 0, which is wrong for Temporal ctors.
pub fn to_integer_with_truncation(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    if number.is_nan() {
        return Err(InterpError::Throw(range_error_value(
            "Temporal fields must be finite integers",
        )));
    }
    Ok(number.trunc())
}

pub fn temporal_instant_object(
    interp: &Interpreter,
    instant: temporal_rs::Instant,
) -> Result<Value, InterpError> {
    let prototype = interp
        .temporal_instant_prototype()
        .ok_or_else(|| InterpError::Internal("Temporal.Instant prototype is missing".into()))?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.Instant";
        data.proto = Some(prototype);
        data.set_temporal(Some(js_runtime::object::TemporalValue::Instant(instant)));
    }
    Ok(Value::object(object))
}

pub fn temporal_instant_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let instant = temporal_instant_value(this)?;
    Ok(match native {
        TEMPORAL_INSTANT_EPOCH_MILLISECONDS => {
            let milliseconds = instant.epoch_milliseconds();
            i32::try_from(milliseconds)
                .map(Value::integer)
                .unwrap_or_else(|_| Value::number(milliseconds as f64))
        }
        TEMPORAL_INSTANT_EPOCH_NANOSECONDS => {
            Value::bigint(js_runtime::value::JsBigInt(instant.as_i128().to_string()))
        }
        _ => unreachable!("unknown Temporal.Instant getter"),
    })
}

pub fn temporal_integer_field(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    name: &str,
) -> Result<Option<i32>, InterpError> {
    let value = interp.get_property_value(module, object, &Value::string(name), object)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let integer = to_integer_or_infinity(interp, module, value)?;
    if !integer.is_finite() || integer < i32::MIN as f64 || integer > i32::MAX as f64 {
        return Err(InterpError::Throw(range_error_value(
            "Temporal.PlainDate field is outside the supported range",
        )));
    }
    Ok(Some(integer as i32))
}

pub fn temporal_overflow_option(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: Value,
) -> Result<temporal_rs::options::Overflow, InterpError> {
    if options.is_undefined() {
        return Ok(temporal_rs::options::Overflow::Constrain);
    }
    if !options.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal options must be an object",
        )));
    }
    let value =
        interp.get_property_value(module, &options, &Value::string("overflow"), &options)?;
    if value.is_undefined() {
        return Ok(temporal_rs::options::Overflow::Constrain);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let value = crate::interp::to_string_of_primitive(&primitive)?;
    value.parse().map_err(|_| {
        InterpError::Throw(range_error_value(
            "Temporal overflow must be either 'constrain' or 'reject'",
        ))
    })
}

pub fn temporal_display_calendar_option(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::options::DisplayCalendar, InterpError> {
    let options = temporal_options_object(value, "toString")?;
    temporal_option_string(interp, module, &options, "calendarName")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
        .map(|value| value.unwrap_or_default())
}

pub fn temporal_calendar_slot_or_iso(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<temporal_rs::Calendar, InterpError> {
    let calendar = interp.get_property_value(module, value, &Value::string("calendar"), value)?;
    if calendar.is_undefined() {
        Ok(temporal_rs::Calendar::ISO)
    } else {
        to_temporal_calendar_identifier(interp, module, calendar)
    }
}

pub fn temporal_month_code_field(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
) -> Result<Option<temporal_rs::MonthCode>, InterpError> {
    let value = interp.get_property_value(module, object, &Value::string("monthCode"), object)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let ValueData::String(string) = primitive.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal monthCode must be a string",
        )));
    };
    string
        .parse::<temporal_rs::MonthCode>()
        .map(Some)
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn temporal_positive_u8_field(value: Option<i32>, name: &str) -> Result<Option<u8>, InterpError> {
    value
        .map(|value| {
            u8::try_from(value)
                .ok()
                .filter(|value| *value != 0)
                .ok_or_else(|| {
                    InterpError::Throw(range_error_value(&format!(
                        "Temporal {name} field is outside the supported range"
                    )))
                })
        })
        .transpose()
}

/// RegulateISODate month: clamp to 1..=12 for "constrain", reject out of range
/// for "reject". Zero/negative are invalid under either policy.
pub fn temporal_month_field(
    value: Option<i32>,
    overflow: temporal_rs::options::Overflow,
) -> Result<Option<u8>, InterpError> {
    value
        .map(|value| {
            if value <= 0 {
                return Err(InterpError::Throw(range_error_value(
                    "Temporal month field is outside the supported range",
                )));
            }
            match overflow {
                temporal_rs::options::Overflow::Constrain => Ok(value.min(12) as u8),
                temporal_rs::options::Overflow::Reject if value > 12 => {
                    Err(InterpError::Throw(range_error_value(
                        "Temporal month field is outside the supported range",
                    )))
                }
                temporal_rs::options::Overflow::Reject => Ok(value as u8),
            }
        })
        .transpose()
}

/// RegulateISODate day: clamp to 1..=31 for "constrain", reject out of range
/// for "reject". Zero/negative are invalid under either policy.
pub fn temporal_day_field(
    value: Option<i32>,
    overflow: temporal_rs::options::Overflow,
) -> Result<Option<u8>, InterpError> {
    value
        .map(|value| {
            if value <= 0 {
                return Err(InterpError::Throw(range_error_value(
                    "Temporal day field is outside the supported range",
                )));
            }
            match overflow {
                temporal_rs::options::Overflow::Constrain => Ok(value.min(31) as u8),
                temporal_rs::options::Overflow::Reject if value > 31 => {
                    Err(InterpError::Throw(range_error_value(
                        "Temporal day field is outside the supported range",
                    )))
                }
                temporal_rs::options::Overflow::Reject => Ok(value as u8),
            }
        })
        .transpose()
}

pub fn to_temporal_plain_month_day(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainMonthDay, InterpError> {
    if let Ok(month_day) = temporal_plain_month_day_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(month_day);
    }
    if let ValueData::String(source) = value.data() {
        let result = temporal_rs::PlainMonthDay::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        temporal_overflow_option(interp, module, options)?;
        return Ok(result);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainMonthDay input must be a string or object",
        )));
    }
    let calendar = temporal_calendar_slot_or_iso(interp, module, &value)?;
    let day_raw = temporal_integer_field(interp, module, &value, "day")?;
    let month_raw = temporal_integer_field(interp, module, &value, "month")?;
    let month_code = temporal_month_code_field(interp, module, &value)?;
    let year = temporal_integer_field(interp, module, &value, "year")?;
    let overflow = temporal_overflow_option(interp, module, options)?;
    // CalendarResolveFields validates field presence BEFORE ranges: a missing
    // required field is a TypeError even when an out-of-range value is present.
    if day_raw.is_none() || (month_raw.is_none() && month_code.is_none()) {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainMonthDay property bag is missing a required field",
        )));
    }
    let day = temporal_day_field(day_raw, overflow)?;
    let month = temporal_month_field(month_raw, overflow)?;
    let partial = temporal_rs::partial::PartialDate::new()
        .with_calendar(calendar)
        .with_year(year)
        .with_month(month)
        .with_month_code(month_code)
        .with_day(day);
    temporal_rs::PlainMonthDay::from_partial(partial, Some(overflow))
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn to_temporal_plain_year_month(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainYearMonth, InterpError> {
    if let Ok(year_month) = temporal_plain_year_month_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(year_month);
    }
    if let ValueData::String(source) = value.data() {
        let result = temporal_rs::PlainYearMonth::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        temporal_overflow_option(interp, module, options)?;
        return Ok(result);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainYearMonth input must be a string or object",
        )));
    }
    let calendar = temporal_calendar_slot_or_iso(interp, module, &value)?;
    let month_raw = temporal_integer_field(interp, module, &value, "month")?;
    let month_code = temporal_month_code_field(interp, module, &value)?;
    let year = temporal_integer_field(interp, module, &value, "year")?;
    let overflow = temporal_overflow_option(interp, module, options)?;
    let month = temporal_month_field(month_raw, overflow)?;
    if year.is_none() || (month.is_none() && month_code.is_none()) {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainYearMonth property bag is missing a required field",
        )));
    }
    let partial = temporal_rs::partial::PartialYearMonth {
        calendar_fields: temporal_rs::fields::YearMonthCalendarFields::new()
            .with_optional_year(year)
            .with_optional_month(month)
            .with_optional_month_code(month_code),
        calendar,
    };
    temporal_rs::PlainYearMonth::from_partial(partial, Some(overflow))
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn to_temporal_plain_date(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainDate, InterpError> {
    if let Ok(date) = temporal_plain_date_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(date);
    }
    if let Ok(date_time) = temporal_plain_date_time_value(&value) {
        // ToTemporalDate step 2.b fast path: a PlainDateTime has an
        // [[InitializedTemporalDateTime]] internal slot, so read it directly
        // rather than triggering any getters on the object.
        temporal_overflow_option(interp, module, options)?;
        return Ok(date_time.to_plain_date());
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(zoned.to_plain_date());
    }
    if value.is_object() {
        let calendar = temporal_calendar_slot_or_iso(interp, module, &value)?;
        let day = temporal_integer_field(interp, module, &value, "day")?;
        let month = temporal_integer_field(interp, module, &value, "month")?;
        let month_code_value =
            interp.get_property_value(module, &value, &Value::string("monthCode"), &value)?;
        let month_code = if month_code_value.is_undefined() {
            None
        } else {
            let primitive = interp.to_primitive(
                module,
                month_code_value,
                crate::interp::ToPrimitiveHint::String,
            )?;
            match primitive.data() {
                ValueData::String(value) => {
                    let value = value.to_string();
                    // Parse the grammar now, before later fields are coerced.
                    // Calendar-specific suitability is checked by
                    // `from_partial` after all required fields are present.
                    value
                        .parse::<temporal_rs::MonthCode>()
                        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                    Some(value)
                }
                _ => {
                    return Err(InterpError::Throw(type_error_value(
                        "Temporal monthCode must be a string",
                    )))
                }
            }
        };
        let year = temporal_integer_field(interp, module, &value, "year")?;
        let overflow = temporal_overflow_option(interp, module, options)?;

        if year.is_none() || (month.is_none() && month_code.is_none()) || day.is_none() {
            return Err(InterpError::Throw(type_error_value(
                "Temporal.PlainDate property bag is missing a required field",
            )));
        }
        let month_code = month_code
            .map(|value| value.parse::<temporal_rs::MonthCode>())
            .transpose()
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        // RegulateISODate: month/day are clamped for "constrain", rejected for
        // "reject". Zero/negative are invalid under either policy. Month is
        // clamped to 12 and day to 31 here only to fit the u8 `PartialDate`
        // slots; temporal_rs then applies the real constrain (days-in-month)
        // for in-range values.
        let regulate_month = |value: i32| -> Result<u8, InterpError> {
            if value <= 0 {
                return Err(InterpError::Throw(range_error_value(
                    "Temporal.PlainDate field is outside the supported range",
                )));
            }
            match overflow {
                temporal_rs::options::Overflow::Constrain => Ok(value.min(12) as u8),
                temporal_rs::options::Overflow::Reject if value > 12 => {
                    Err(InterpError::Throw(range_error_value(
                        "Temporal.PlainDate field is outside the supported range",
                    )))
                }
                temporal_rs::options::Overflow::Reject => Ok(value as u8),
            }
        };
        let month_u8 = month.map(regulate_month).transpose()?;
        let regulate_day = |value: i32| -> Result<u8, InterpError> {
            if value <= 0 {
                return Err(InterpError::Throw(range_error_value(
                    "Temporal.PlainDate field is outside the supported range",
                )));
            }
            match overflow {
                temporal_rs::options::Overflow::Constrain => Ok(value.min(31) as u8),
                temporal_rs::options::Overflow::Reject if value > 31 => {
                    Err(InterpError::Throw(range_error_value(
                        "Temporal.PlainDate field is outside the supported range",
                    )))
                }
                temporal_rs::options::Overflow::Reject => Ok(value as u8),
            }
        };
        let partial = temporal_rs::partial::PartialDate::new()
            .with_calendar(calendar)
            .with_year(year)
            .with_month(month_u8)
            .with_month_code(month_code)
            .with_day(day.map(regulate_day).transpose()?);
        return temporal_rs::PlainDate::from_partial(partial, Some(overflow))
            .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    let ValueData::String(source) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainDate input must be a string or object",
        )));
    };
    let date = temporal_rs::PlainDate::from_utf8(source.as_bytes())
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    temporal_overflow_option(interp, module, options)?;
    Ok(date)
}

pub fn temporal_plain_date_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let date = temporal_plain_date_value(this)?;
    Ok(match native {
        TEMPORAL_PLAIN_DATE_YEAR => Value::integer(date.year()),
        TEMPORAL_PLAIN_DATE_MONTH => Value::integer(i32::from(date.month())),
        TEMPORAL_PLAIN_DATE_MONTH_CODE => Value::string(date.month_code().as_str()),
        TEMPORAL_PLAIN_DATE_DAY => Value::integer(i32::from(date.day())),
        TEMPORAL_PLAIN_DATE_DAY_OF_WEEK => Value::integer(i32::from(date.day_of_week())),
        TEMPORAL_PLAIN_DATE_DAY_OF_YEAR => Value::integer(i32::from(date.day_of_year())),
        TEMPORAL_PLAIN_DATE_WEEK_OF_YEAR => date
            .week_of_year()
            .map_or_else(Value::undefined, |value| Value::integer(i32::from(value))),
        TEMPORAL_PLAIN_DATE_YEAR_OF_WEEK => date
            .year_of_week()
            .map_or_else(Value::undefined, Value::integer),
        TEMPORAL_PLAIN_DATE_DAYS_IN_WEEK => Value::integer(i32::from(date.days_in_week())),
        TEMPORAL_PLAIN_DATE_DAYS_IN_MONTH => Value::integer(i32::from(date.days_in_month())),
        TEMPORAL_PLAIN_DATE_DAYS_IN_YEAR => Value::integer(i32::from(date.days_in_year())),
        TEMPORAL_PLAIN_DATE_MONTHS_IN_YEAR => Value::integer(i32::from(date.months_in_year())),
        TEMPORAL_PLAIN_DATE_IN_LEAP_YEAR => Value::boolean(date.in_leap_year()),
        TEMPORAL_PLAIN_DATE_CALENDAR_ID => Value::string(date.calendar().identifier()),
        TEMPORAL_PLAIN_DATE_ERA => date
            .era()
            .map_or_else(Value::undefined, |value| Value::string(value.to_string())),
        TEMPORAL_PLAIN_DATE_ERA_YEAR => date
            .era_year()
            .map_or_else(Value::undefined, Value::integer),
        _ => unreachable!("unknown Temporal.PlainDate getter"),
    })
}

pub fn temporal_duration_value(this: &Value) -> Result<temporal_rs::Duration, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal() {
            Some(js_runtime::object::TemporalValue::Duration(duration)) => Some(*duration),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.Duration method called on incompatible receiver",
            ))
        })
}

pub fn temporal_duration_object(
    interp: &Interpreter,
    duration: temporal_rs::Duration,
) -> Result<Value, InterpError> {
    // Temporal.Duration slots contain ECMAScript Numbers. `temporal_rs`
    // stores integral components exactly, so canonicalize each component
    // through binary64 at the JS boundary. This ensures getters, formatting,
    // and later arithmetic all observe the same precision loss.
    let number_integer = |value: i128| (value as f64) as i128;
    let duration = temporal_rs::Duration::new(
        number_integer(i128::from(duration.years())) as i64,
        number_integer(i128::from(duration.months())) as i64,
        number_integer(i128::from(duration.weeks())) as i64,
        number_integer(i128::from(duration.days())) as i64,
        number_integer(i128::from(duration.hours())) as i64,
        number_integer(i128::from(duration.minutes())) as i64,
        number_integer(i128::from(duration.seconds())) as i64,
        number_integer(i128::from(duration.milliseconds())) as i64,
        number_integer(duration.microseconds()),
        number_integer(duration.nanoseconds()),
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    let prototype = interp
        .temporal_duration_prototype()
        .ok_or_else(|| InterpError::Internal("Temporal.Duration prototype is missing".into()))?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.Duration";
        data.proto = Some(prototype);
        data.set_temporal(Some(js_runtime::object::TemporalValue::Duration(duration)));
    }
    Ok(Value::object(object))
}

pub fn temporal_duration_integer(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<i128, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => f64::from(*value),
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > i128::MAX as f64 {
        return Err(InterpError::Throw(range_error_value(
            "Temporal.Duration fields must be finite integral Numbers",
        )));
    }
    Ok(number as i128)
}

pub fn to_temporal_duration(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::Duration, InterpError> {
    if let Ok(duration) = temporal_duration_value(&value) {
        return Ok(duration);
    }
    if let ValueData::String(source) = value.data() {
        return temporal_rs::Duration::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration input must be a string or object",
        )));
    }
    let fields = to_partial_temporal_duration(interp, module, &value)?;
    temporal_rs::Duration::from_partial_duration(fields)
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn to_partial_temporal_duration(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<temporal_rs::partial::PartialDuration, InterpError> {
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration fields must be an object",
        )));
    }
    let mut fields = temporal_rs::partial::PartialDuration::empty();
    for name in [
        "days",
        "hours",
        "microseconds",
        "milliseconds",
        "minutes",
        "months",
        "nanoseconds",
        "seconds",
        "weeks",
        "years",
    ] {
        let field = interp.get_property_value(module, value, &Value::string(name), value)?;
        if field.is_undefined() {
            continue;
        }
        let field = temporal_duration_integer(interp, module, field)?;
        let as_i64 = || {
            i64::try_from(field).map_err(|_| {
                InterpError::Throw(range_error_value(
                    "Temporal.Duration field is outside the supported range",
                ))
            })
        };
        match name {
            "days" => fields.days = Some(as_i64()?),
            "hours" => fields.hours = Some(as_i64()?),
            "microseconds" => fields.microseconds = Some(field),
            "milliseconds" => fields.milliseconds = Some(as_i64()?),
            "minutes" => fields.minutes = Some(as_i64()?),
            "months" => fields.months = Some(as_i64()?),
            "nanoseconds" => fields.nanoseconds = Some(field),
            "seconds" => fields.seconds = Some(as_i64()?),
            "weeks" => fields.weeks = Some(as_i64()?),
            "years" => fields.years = Some(as_i64()?),
            _ => unreachable!(),
        }
    }
    if fields.is_empty() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration property bag must contain a duration field",
        )));
    }
    Ok(fields)
}

pub fn temporal_duration_relative_to(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: Value,
) -> Result<Option<temporal_rs::options::RelativeTo>, InterpError> {
    if options.is_undefined() {
        return Ok(None);
    }
    if !options.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration compare options must be an object",
        )));
    }
    let value =
        interp.get_property_value(module, &options, &Value::string("relativeTo"), &options)?;
    if value.is_undefined() {
        return Ok(None);
    }
    if let Ok(date) = temporal_plain_date_value(&value) {
        return Ok(Some(date.into()));
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        return Ok(Some(zoned.into()));
    }
    if let ValueData::String(source) = value.data() {
        let relative = temporal_rs::options::RelativeTo::try_from_str_with_provider(
            source.as_str(),
            &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return Ok(Some(relative));
    }
    if value.is_object() {
        return temporal_duration_relative_to_property_bag(interp, module, &value).map(Some);
    }
    Err(InterpError::Throw(type_error_value(
        "Temporal relativeTo must be a date-like object or string",
    )))
}

pub fn temporal_duration_relative_to_property_bag(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<temporal_rs::options::RelativeTo, InterpError> {
    let calendar_value =
        interp.get_property_value(module, value, &Value::string("calendar"), value)?;
    let calendar = temporal_calendar_slot_aware(interp, module, &calendar_value)?;
    let day = temporal_small_integer_field::<u8>(interp, module, value, "day")?;
    let hour = temporal_small_integer_field::<u8>(interp, module, value, "hour")?;
    let microsecond = temporal_small_integer_field::<u16>(interp, module, value, "microsecond")?;
    let millisecond = temporal_small_integer_field::<u16>(interp, module, value, "millisecond")?;
    let minute = temporal_small_integer_field::<u8>(interp, module, value, "minute")?;
    let month = temporal_small_integer_field::<u8>(interp, module, value, "month")?;
    let month_code_value =
        interp.get_property_value(module, value, &Value::string("monthCode"), value)?;
    let month_code = if month_code_value.is_undefined() {
        None
    } else {
        let string = temporal_string_field(interp, module, month_code_value, "monthCode")?;
        Some(
            string
                .parse::<temporal_rs::MonthCode>()
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let nanosecond = temporal_small_integer_field::<u16>(interp, module, value, "nanosecond")?;
    let offset_value = interp.get_property_value(module, value, &Value::string("offset"), value)?;
    let offset = if offset_value.is_undefined() {
        None
    } else {
        let string = temporal_string_field(interp, module, offset_value, "offset")?;
        Some(
            temporal_rs::UtcOffset::from_utf8(string.as_bytes())
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let second = temporal_small_integer_field::<u8>(interp, module, value, "second")?;
    let time_zone_value =
        interp.get_property_value(module, value, &Value::string("timeZone"), value)?;
    let year = temporal_integer_field(interp, module, value, "year")?;

    let fields = temporal_rs::fields::CalendarFields::new()
        .with_optional_year(year)
        .with_optional_month(month)
        .with_optional_month_code(month_code)
        .with_optional_day(day);
    if time_zone_value.is_undefined() {
        let partial = temporal_rs::partial::PartialDate {
            calendar_fields: fields,
            calendar,
        };
        let date = temporal_rs::PlainDate::from_partial(
            partial,
            Some(temporal_rs::options::Overflow::Constrain),
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return Ok(date.into());
    }

    let time_zone = temporal_time_zone_from_value(&time_zone_value)?;
    let time = temporal_rs::partial::PartialTime::new()
        .with_hour(hour)
        .with_minute(minute)
        .with_second(second)
        .with_millisecond(millisecond)
        .with_microsecond(microsecond)
        .with_nanosecond(nanosecond);
    let mut partial = temporal_rs::partial::PartialZonedDateTime::new();
    partial.calendar = calendar;
    partial = partial
        .with_calendar_fields(fields)
        .with_time(time)
        .with_timezone(Some(time_zone));
    if let Some(offset) = offset {
        partial = partial.with_offset(offset);
    }
    let zoned = temporal_rs::ZonedDateTime::from_partial_with_provider(
        partial,
        Some(temporal_rs::options::Overflow::Constrain),
        Some(temporal_rs::options::Disambiguation::Compatible),
        Some(temporal_rs::options::OffsetDisambiguation::Reject),
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    Ok(zoned.into())
}

pub fn temporal_duration_relative_to_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Option<temporal_rs::options::RelativeTo>, InterpError> {
    if value.is_undefined() {
        return Ok(None);
    }
    let options = js_runtime::object::ObjectData::new_handle();
    options
        .borrow_mut()
        .insert_string_property("relativeTo".into(), PropertyDescriptor::data(value));
    temporal_duration_relative_to(interp, module, Value::object(options))
}

pub fn temporal_duration_round_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<
    (
        temporal_rs::options::RoundingOptions,
        Option<temporal_rs::options::RelativeTo>,
    ),
    InterpError,
> {
    if value.is_undefined() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration.prototype.round requires an argument",
        )));
    }
    if let ValueData::String(unit) = value.data() {
        let mut options = temporal_rs::options::RoundingOptions::default();
        options.smallest_unit =
            Some(unit.parse().map_err(|_| {
                InterpError::Throw(range_error_value("invalid Temporal smallestUnit"))
            })?);
        return Ok((options, None));
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration round options must be a string or object",
        )));
    }

    let largest_unit = temporal_option_string(interp, module, &value, "largestUnit")?
        .map(|unit| unit.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal largestUnit")))?;
    let relative_to_value =
        interp.get_property_value(module, &value, &Value::string("relativeTo"), &value)?;
    let relative_to = temporal_duration_relative_to_value(interp, module, relative_to_value)?;

    let increment_value =
        interp.get_property_value(module, &value, &Value::string("roundingIncrement"), &value)?;
    let increment = if increment_value.is_undefined() {
        None
    } else {
        let primitive = interp.to_primitive(
            module,
            increment_value,
            crate::interp::ToPrimitiveHint::Number,
        )?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => f64::from(*value),
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        Some(
            temporal_rs::options::RoundingIncrement::try_from(number)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let rounding_mode = temporal_option_string(interp, module, &value, "roundingMode")?
        .map(|mode| mode.parse())
        .transpose()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    let smallest_unit = temporal_option_string(interp, module, &value, "smallestUnit")?
        .map(|unit| unit.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal smallestUnit")))?;

    let mut options = temporal_rs::options::RoundingOptions::default();
    options.largest_unit = largest_unit;
    options.smallest_unit = smallest_unit;
    options.rounding_mode = rounding_mode;
    options.increment = increment;
    Ok((options, relative_to))
}

pub fn temporal_duration_total_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<
    (
        temporal_rs::options::Unit,
        Option<temporal_rs::options::RelativeTo>,
    ),
    InterpError,
> {
    if let ValueData::String(unit) = value.data() {
        let unit = unit
            .parse()
            .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal unit")))?;
        return Ok((unit, None));
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration total options must be a string or object",
        )));
    }
    let relative_to_value =
        interp.get_property_value(module, &value, &Value::string("relativeTo"), &value)?;
    let relative_to = temporal_duration_relative_to_value(interp, module, relative_to_value)?;
    let unit = temporal_option_string(interp, module, &value, "unit")?
        .ok_or_else(|| InterpError::Throw(range_error_value("Temporal total unit is required")))?
        .parse()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal unit")))?;
    Ok((unit, relative_to))
}

pub fn temporal_integer_value(value: i128) -> Value {
    i32::try_from(value)
        .map(Value::integer)
        .unwrap_or_else(|_| Value::number(value as f64))
}

pub fn temporal_duration_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let duration = temporal_duration_value(this)?;
    Ok(match native {
        TEMPORAL_DURATION_YEARS => temporal_integer_value(i128::from(duration.years())),
        TEMPORAL_DURATION_MONTHS => temporal_integer_value(i128::from(duration.months())),
        TEMPORAL_DURATION_WEEKS => temporal_integer_value(i128::from(duration.weeks())),
        TEMPORAL_DURATION_DAYS => temporal_integer_value(i128::from(duration.days())),
        TEMPORAL_DURATION_HOURS => temporal_integer_value(i128::from(duration.hours())),
        TEMPORAL_DURATION_MINUTES => temporal_integer_value(i128::from(duration.minutes())),
        TEMPORAL_DURATION_SECONDS => temporal_integer_value(i128::from(duration.seconds())),
        TEMPORAL_DURATION_MILLISECONDS => {
            temporal_integer_value(i128::from(duration.milliseconds()))
        }
        TEMPORAL_DURATION_MICROSECONDS => temporal_integer_value(duration.microseconds()),
        TEMPORAL_DURATION_NANOSECONDS => temporal_integer_value(duration.nanoseconds()),
        TEMPORAL_DURATION_SIGN => Value::integer(match duration.sign() {
            temporal_rs::Sign::Negative => -1,
            temporal_rs::Sign::Zero => 0,
            temporal_rs::Sign::Positive => 1,
        }),
        TEMPORAL_DURATION_BLANK => Value::boolean(duration.is_zero()),
        _ => unreachable!("unknown Temporal.Duration getter"),
    })
}

pub fn temporal_zoned_date_time_value(this: &Value) -> Result<temporal_rs::ZonedDateTime, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal() {
            Some(js_runtime::object::TemporalValue::ZonedDateTime(zoned)) => Some(zoned.clone()),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.ZonedDateTime method called on incompatible receiver",
            ))
        })
}

pub fn temporal_zoned_date_time_object(
    interp: &Interpreter,
    zoned: temporal_rs::ZonedDateTime,
) -> Result<Value, InterpError> {
    let prototype = interp.temporal_zoned_date_time_prototype().ok_or_else(|| {
        InterpError::Internal("Temporal.ZonedDateTime prototype is missing".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.ZonedDateTime";
        data.proto = Some(prototype);
        data.set_temporal(Some(js_runtime::object::TemporalValue::ZonedDateTime(zoned)));
    }
    Ok(Value::object(object))
}

pub fn temporal_to_bigint_i128(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<i128, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let bigint = match primitive.data() {
        ValueData::BigInt(value) => js_runtime::value::bigint_ref(value).clone(),
        ValueData::Boolean(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
        ValueData::String(value) => {
            js_runtime::value::JsBigInt::parse(value.as_str()).ok_or_else(|| {
                InterpError::Throw(error_ctor(
                    &Value::undefined(),
                    &[Value::string("invalid BigInt string")],
                    "SyntaxError",
                ))
            })?
        }
        _ => {
            return Err(InterpError::Throw(type_error_value(
                "Temporal epochNanoseconds must be convertible to BigInt",
            )))
        }
    };
    bigint.0.parse::<i128>().map_err(|_| {
        InterpError::Throw(range_error_value(
            "Temporal epochNanoseconds is outside the supported range",
        ))
    })
}

pub fn temporal_time_zone_from_value(value: &Value) -> Result<temporal_rs::TimeZone, InterpError> {
    if let Ok(zoned) = temporal_zoned_date_time_value(value) {
        return Ok(*zoned.time_zone());
    }
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal timeZone must be a string",
        )));
    };
    temporal_rs::TimeZone::try_from_str_with_provider(
        identifier,
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn temporal_time_zone_identifier_from_value(
    value: &Value,
) -> Result<temporal_rs::TimeZone, InterpError> {
    if let Ok(zoned) = temporal_zoned_date_time_value(value) {
        return Ok(*zoned.time_zone());
    }
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal timeZone must be a string",
        )));
    };
    temporal_rs::TimeZone::try_from_identifier_str_with_provider(
        identifier,
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn temporal_now_instant() -> Result<temporal_rs::Instant, InterpError> {
    let nanoseconds = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => {
            i128::from(duration.as_secs()) * 1_000_000_000 + i128::from(duration.subsec_nanos())
        }
        Err(error) => {
            let duration = error.duration();
            -(i128::from(duration.as_secs()) * 1_000_000_000 + i128::from(duration.subsec_nanos()))
        }
    };
    temporal_rs::Instant::try_new(nanoseconds)
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn temporal_now_time_zone(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::TimeZone, InterpError> {
    if value.is_undefined() {
        return temporal_rs::TimeZone::try_from_identifier_str_with_provider(
            "UTC",
            &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    to_temporal_time_zone_identifier(interp, module, value)
}

pub fn to_temporal_time_zone_identifier(
    _interp: &mut Interpreter,
    _module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::TimeZone, InterpError> {
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        return Ok(*zoned.time_zone());
    }
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal timeZone must be a string",
        )));
    };
    temporal_rs::TimeZone::try_from_str_with_provider(
        identifier,
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn to_temporal_calendar_identifier(
    _interp: &mut Interpreter,
    _module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::Calendar, InterpError> {
    if let Ok(date) = temporal_plain_date_value(&value) {
        return Ok(date.calendar().clone());
    }
    if let Ok(month_day) = temporal_plain_month_day_value(&value) {
        return Ok(month_day.calendar().clone());
    }
    if let Ok(year_month) = temporal_plain_year_month_value(&value) {
        return Ok(year_month.calendar().clone());
    }
    if let Ok(date_time) = temporal_plain_date_time_value(&value) {
        return Ok(date_time.calendar().clone());
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        return Ok(zoned.calendar().clone());
    }
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal calendar must be a string",
        )));
    };
    identifier
        .parse::<temporal_rs::Calendar>()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn temporal_calendar_from_value(
    value: Option<&Value>,
) -> Result<temporal_rs::Calendar, InterpError> {
    let Some(value) = value.filter(|value| !value.is_undefined()) else {
        return Ok(temporal_rs::Calendar::ISO);
    };
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal calendar must be a string",
        )));
    };
    identifier
        .parse::<temporal_rs::Calendar>()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

/// GetTemporalCalendarWithISODefault + ToTemporalCalendar: a calendar-like
/// that is a Temporal object with a [[Calendar]] internal slot yields that
/// slot's calendar directly (no getter / no string coercion); anything else
/// must be a calendar-identifier string.
pub fn temporal_calendar_slot_aware(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    calendar_value: &Value,
) -> Result<temporal_rs::Calendar, InterpError> {
    if calendar_value.is_undefined() {
        return Ok(temporal_rs::Calendar::ISO);
    }
    to_temporal_calendar_identifier(interp, module, calendar_value.clone())
}

pub fn temporal_calendar_identifier_from_value(
    value: Option<&Value>,
) -> Result<temporal_rs::Calendar, InterpError> {
    let Some(value) = value.filter(|value| !value.is_undefined()) else {
        return Ok(temporal_rs::Calendar::ISO);
    };
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal calendar must be a string",
        )));
    };
    temporal_rs::Calendar::try_from_utf8(identifier.as_bytes())
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn to_temporal_zoned_date_time(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::ZonedDateTime, InterpError> {
    to_temporal_zoned_date_time_with_options(interp, module, value, Value::undefined())
}

pub fn temporal_string_option<T: std::str::FromStr>(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: &Value,
    name: &str,
    default: T,
) -> Result<T, InterpError> {
    let value = interp.get_property_value(module, options, &Value::string(name), options)?;
    if value.is_undefined() {
        return Ok(default);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let string = crate::interp::to_string_of_primitive(&primitive)?;
    string.parse().map_err(|_| {
        InterpError::Throw(range_error_value(&format!(
            "invalid Temporal {name} option"
        )))
    })
}

pub fn temporal_option_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: &Value,
    name: &str,
) -> Result<Option<String>, InterpError> {
    let value = interp.get_property_value(module, options, &Value::string(name), options)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    Ok(Some(crate::interp::to_string_of_primitive(&primitive)?))
}

pub fn temporal_options_object(value: Value, operation: &str) -> Result<Value, InterpError> {
    if value.is_undefined() {
        return Ok(Value::object(js_runtime::object::ObjectData::new_handle()));
    }
    if value.is_object() {
        return Ok(value);
    }
    Err(InterpError::Throw(type_error_value(&format!(
        "Temporal {operation} options must be an object"
    ))))
}

pub fn temporal_fractional_second_digits(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: &Value,
) -> Result<temporal_rs::parsers::Precision, InterpError> {
    let value = interp.get_property_value(
        module,
        options,
        &Value::string("fractionalSecondDigits"),
        options,
    )?;
    if value.is_undefined() {
        return Ok(temporal_rs::parsers::Precision::Auto);
    }
    let primitive = match value.data() {
        ValueData::Integer(_) | ValueData::Number(_) => value,
        _ => interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?,
    };
    match primitive.data() {
        ValueData::Integer(value) if (0..=9).contains(value) => {
            Ok(temporal_rs::parsers::Precision::Digit(*value as u8))
        }
        ValueData::Number(value) if value.is_finite() && (0.0..10.0).contains(&value.floor()) => {
            Ok(temporal_rs::parsers::Precision::Digit(value.floor() as u8))
        }
        ValueData::String(value) if value.as_str() == "auto" => {
            Ok(temporal_rs::parsers::Precision::Auto)
        }
        ValueData::Symbol(_) => Err(InterpError::Throw(type_error_value(
            "fractionalSecondDigits cannot be a Symbol",
        ))),
        _ => Err(InterpError::Throw(range_error_value(
            "fractionalSecondDigits must be 'auto' or an integer from 0 through 9",
        ))),
    }
}

pub fn temporal_to_string_rounding_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: &Value,
) -> Result<temporal_rs::options::ToStringRoundingOptions, InterpError> {
    let precision = temporal_fractional_second_digits(interp, module, options)?;
    let rounding_mode = temporal_option_string(interp, module, options, "roundingMode")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    let smallest_unit = temporal_option_string(interp, module, options, "smallestUnit")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal smallestUnit")))?;
    Ok(temporal_rs::options::ToStringRoundingOptions {
        precision,
        smallest_unit,
        rounding_mode,
    })
}

pub fn temporal_rounding_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::options::RoundingOptions, InterpError> {
    let mut options = temporal_rs::options::RoundingOptions::default();
    if let ValueData::String(unit) = value.data() {
        options.smallest_unit =
            Some(unit.parse().map_err(|_| {
                InterpError::Throw(range_error_value("invalid Temporal smallestUnit"))
            })?);
        return Ok(options);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal round options must be a string or object",
        )));
    }

    let increment_value =
        interp.get_property_value(module, &value, &Value::string("roundingIncrement"), &value)?;
    if !increment_value.is_undefined() {
        let primitive = interp.to_primitive(
            module,
            increment_value,
            crate::interp::ToPrimitiveHint::Number,
        )?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => f64::from(*value),
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        options.increment = Some(
            temporal_rs::options::RoundingIncrement::try_from(number)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        );
    }
    if let Some(mode) = temporal_option_string(interp, module, &value, "roundingMode")? {
        options.rounding_mode = Some(
            mode.parse()
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        );
    }
    if let Some(unit) = temporal_option_string(interp, module, &value, "smallestUnit")? {
        options.smallest_unit =
            Some(unit.parse().map_err(|_| {
                InterpError::Throw(range_error_value("invalid Temporal smallestUnit"))
            })?);
    }
    Ok(options)
}

pub fn temporal_difference_settings(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::options::DifferenceSettings, InterpError> {
    let options = temporal_options_object(value, "difference")?;
    let largest_unit = temporal_option_string(interp, module, &options, "largestUnit")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal largestUnit")))?;

    let increment_value = interp.get_property_value(
        module,
        &options,
        &Value::string("roundingIncrement"),
        &options,
    )?;
    let increment = if increment_value.is_undefined() {
        None
    } else {
        let primitive = interp.to_primitive(
            module,
            increment_value,
            crate::interp::ToPrimitiveHint::Number,
        )?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => f64::from(*value),
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        Some(
            temporal_rs::options::RoundingIncrement::try_from(number)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };

    let rounding_mode = temporal_option_string(interp, module, &options, "roundingMode")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    let smallest_unit = temporal_option_string(interp, module, &options, "smallestUnit")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal smallestUnit")))?;

    let mut settings = temporal_rs::options::DifferenceSettings::default();
    settings.largest_unit = largest_unit;
    settings.smallest_unit = smallest_unit;
    settings.rounding_mode = rounding_mode;
    settings.increment = increment;
    Ok(settings)
}

pub fn temporal_zoned_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: Value,
) -> Result<
    (
        temporal_rs::options::Disambiguation,
        temporal_rs::options::OffsetDisambiguation,
        temporal_rs::options::Overflow,
    ),
    InterpError,
> {
    if !options.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal options must be an object",
        )));
    }
    let disambiguation = temporal_string_option(
        interp,
        module,
        &options,
        "disambiguation",
        temporal_rs::options::Disambiguation::Compatible,
    )?;
    let offset = temporal_string_option(
        interp,
        module,
        &options,
        "offset",
        temporal_rs::options::OffsetDisambiguation::Reject,
    )?;
    let overflow = temporal_string_option(
        interp,
        module,
        &options,
        "overflow",
        temporal_rs::options::Overflow::Constrain,
    )?;
    Ok((disambiguation, offset, overflow))
}

pub fn temporal_small_integer_field<T>(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    name: &str,
) -> Result<Option<T>, InterpError>
where
    T: TryFrom<i32>,
{
    temporal_integer_field(interp, module, object, name)?
        .map(|value| {
            T::try_from(value).map_err(|_| {
                InterpError::Throw(range_error_value(&format!(
                    "Temporal {name} field is outside the supported range"
                )))
            })
        })
        .transpose()
}

pub fn temporal_reject_calendar_or_time_zone(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    fields: &Value,
) -> Result<(), InterpError> {
    if !fields.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal fields must be an object",
        )));
    }
    if crate::interp::obj_as_object(fields).is_some_and(|object| object.borrow().temporal().is_some())
    {
        return Err(InterpError::Throw(type_error_value(
            "Temporal fields must be a partial property bag",
        )));
    }
    let calendar = interp.get_property_value(module, fields, &Value::string("calendar"), fields)?;
    let time_zone =
        interp.get_property_value(module, fields, &Value::string("timeZone"), fields)?;
    if !calendar.is_undefined() || !time_zone.is_undefined() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal fields must not contain calendar or timeZone",
        )));
    }
    Ok(())
}

pub fn temporal_partial_time_fields(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    fields: &Value,
) -> Result<temporal_rs::partial::PartialTime, InterpError> {
    Ok(temporal_rs::partial::PartialTime::new()
        .with_hour(temporal_small_integer_field::<u8>(
            interp, module, fields, "hour",
        )?)
        .with_microsecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            fields,
            "microsecond",
        )?)
        .with_millisecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            fields,
            "millisecond",
        )?)
        .with_minute(temporal_small_integer_field::<u8>(
            interp, module, fields, "minute",
        )?)
        .with_nanosecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            fields,
            "nanosecond",
        )?)
        .with_second(temporal_small_integer_field::<u8>(
            interp, module, fields, "second",
        )?))
}

pub fn temporal_string_field(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    name: &str,
) -> Result<String, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let ValueData::String(value) = primitive.data() else {
        return Err(InterpError::Throw(type_error_value(&format!(
            "Temporal {name} field must be a string"
        ))));
    };
    Ok(value.to_string())
}

pub fn to_temporal_plain_date_time(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainDateTime, InterpError> {
    if let Ok(date_time) = temporal_plain_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(date_time);
    }
    if let Ok(date) = temporal_plain_date_value(&value) {
        // ToTemporalDateTime step 2.b fast path: a PlainDate has an
        // [[InitializedTemporalDate]] internal slot, so read it directly
        // rather than triggering any getters on the object.
        temporal_overflow_option(interp, module, options)?;
        return date
            .to_plain_date_time(None)
            .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(zoned.to_plain_date_time());
    }
    if let ValueData::String(source) = value.data() {
        let date_time = temporal_rs::PlainDateTime::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        temporal_overflow_option(interp, module, options)?;
        return Ok(date_time);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainDateTime input must be a string or object",
        )));
    }

    let calendar_value =
        interp.get_property_value(module, &value, &Value::string("calendar"), &value)?;
    let calendar = temporal_calendar_slot_aware(interp, module, &calendar_value)?;
    let day = temporal_small_integer_field::<u8>(interp, module, &value, "day")?;
    let hour = temporal_small_integer_field::<u8>(interp, module, &value, "hour")?;
    let microsecond = temporal_small_integer_field::<u16>(interp, module, &value, "microsecond")?;
    let millisecond = temporal_small_integer_field::<u16>(interp, module, &value, "millisecond")?;
    let minute = temporal_small_integer_field::<u8>(interp, module, &value, "minute")?;
    let month = temporal_small_integer_field::<u8>(interp, module, &value, "month")?;
    let month_code_value =
        interp.get_property_value(module, &value, &Value::string("monthCode"), &value)?;
    let month_code = if month_code_value.is_undefined() {
        None
    } else {
        Some(
            temporal_string_field(interp, module, month_code_value, "monthCode")?
                .parse::<temporal_rs::MonthCode>()
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let nanosecond = temporal_small_integer_field::<u16>(interp, module, &value, "nanosecond")?;
    let second = temporal_small_integer_field::<u8>(interp, module, &value, "second")?;
    let year = temporal_integer_field(interp, module, &value, "year")?;
    let overflow = temporal_overflow_option(interp, module, options)?;

    if year.is_none() || (month.is_none() && month_code.is_none()) || day.is_none() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainDateTime property bag is missing a required field",
        )));
    }
    let fields = temporal_rs::fields::DateTimeFields::new()
        .with_partial_date(
            temporal_rs::fields::CalendarFields::new()
                .with_optional_year(year)
                .with_optional_month(month)
                .with_optional_month_code(month_code)
                .with_optional_day(day),
        )
        .with_partial_time(
            temporal_rs::partial::PartialTime::new()
                .with_hour(hour)
                .with_minute(minute)
                .with_second(second)
                .with_millisecond(millisecond)
                .with_microsecond(microsecond)
                .with_nanosecond(nanosecond),
        );
    temporal_rs::PlainDateTime::from_partial(
        temporal_rs::partial::PartialDateTime { fields, calendar },
        Some(overflow),
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn temporal_plain_date_time_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let date_time = temporal_plain_date_time_value(this)?;
    Ok(match native {
        TEMPORAL_PLAIN_DATE_TIME_YEAR => Value::integer(date_time.year()),
        TEMPORAL_PLAIN_DATE_TIME_MONTH => Value::integer(i32::from(date_time.month())),
        TEMPORAL_PLAIN_DATE_TIME_MONTH_CODE => Value::string(date_time.month_code().as_str()),
        TEMPORAL_PLAIN_DATE_TIME_DAY => Value::integer(i32::from(date_time.day())),
        TEMPORAL_PLAIN_DATE_TIME_HOUR => Value::integer(i32::from(date_time.hour())),
        TEMPORAL_PLAIN_DATE_TIME_MINUTE => Value::integer(i32::from(date_time.minute())),
        TEMPORAL_PLAIN_DATE_TIME_SECOND => Value::integer(i32::from(date_time.second())),
        TEMPORAL_PLAIN_DATE_TIME_MILLISECOND => Value::integer(i32::from(date_time.millisecond())),
        TEMPORAL_PLAIN_DATE_TIME_MICROSECOND => Value::integer(i32::from(date_time.microsecond())),
        TEMPORAL_PLAIN_DATE_TIME_NANOSECOND => Value::integer(i32::from(date_time.nanosecond())),
        TEMPORAL_PLAIN_DATE_TIME_CALENDAR_ID => Value::string(date_time.calendar().identifier()),
        TEMPORAL_PLAIN_DATE_TIME_DAY_OF_WEEK => Value::integer(i32::from(date_time.day_of_week())),
        TEMPORAL_PLAIN_DATE_TIME_DAY_OF_YEAR => Value::integer(i32::from(date_time.day_of_year())),
        TEMPORAL_PLAIN_DATE_TIME_WEEK_OF_YEAR => date_time
            .week_of_year()
            .map_or_else(Value::undefined, |value| Value::integer(i32::from(value))),
        TEMPORAL_PLAIN_DATE_TIME_YEAR_OF_WEEK => date_time
            .year_of_week()
            .map_or_else(Value::undefined, Value::integer),
        TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_WEEK => {
            Value::integer(i32::from(date_time.days_in_week()))
        }
        TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_MONTH => {
            Value::integer(i32::from(date_time.days_in_month()))
        }
        TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_YEAR => {
            Value::integer(i32::from(date_time.days_in_year()))
        }
        TEMPORAL_PLAIN_DATE_TIME_MONTHS_IN_YEAR => {
            Value::integer(i32::from(date_time.months_in_year()))
        }
        TEMPORAL_PLAIN_DATE_TIME_IN_LEAP_YEAR => Value::boolean(date_time.in_leap_year()),
        TEMPORAL_PLAIN_DATE_TIME_ERA => date_time
            .era()
            .map_or_else(Value::undefined, |value| Value::string(value.to_string())),
        TEMPORAL_PLAIN_DATE_TIME_ERA_YEAR => date_time
            .era_year()
            .map_or_else(Value::undefined, Value::integer),
        _ => unreachable!("unknown Temporal.PlainDateTime getter"),
    })
}

pub fn to_temporal_plain_time(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainTime, InterpError> {
    if let Ok(time) = temporal_plain_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(time);
    }
    if let Ok(date_time) = temporal_plain_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(date_time.to_plain_time());
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(zoned.to_plain_time());
    }
    if let ValueData::String(source) = value.data() {
        let time = temporal_rs::PlainTime::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        temporal_overflow_option(interp, module, options)?;
        return Ok(time);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainTime input must be a string or object",
        )));
    }
    let partial = temporal_rs::partial::PartialTime::new()
        .with_hour(temporal_small_integer_field::<u8>(
            interp, module, &value, "hour",
        )?)
        .with_microsecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            &value,
            "microsecond",
        )?)
        .with_millisecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            &value,
            "millisecond",
        )?)
        .with_minute(temporal_small_integer_field::<u8>(
            interp, module, &value, "minute",
        )?)
        .with_nanosecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            &value,
            "nanosecond",
        )?)
        .with_second(temporal_small_integer_field::<u8>(
            interp, module, &value, "second",
        )?);
    let overflow = temporal_overflow_option(interp, module, options)?;
    temporal_rs::PlainTime::from_partial(partial, Some(overflow))
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn temporal_plain_time_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let time = temporal_plain_time_value(this)?;
    Ok(match native {
        TEMPORAL_PLAIN_TIME_HOUR => Value::integer(i32::from(time.hour())),
        TEMPORAL_PLAIN_TIME_MINUTE => Value::integer(i32::from(time.minute())),
        TEMPORAL_PLAIN_TIME_SECOND => Value::integer(i32::from(time.second())),
        TEMPORAL_PLAIN_TIME_MILLISECOND => Value::integer(i32::from(time.millisecond())),
        TEMPORAL_PLAIN_TIME_MICROSECOND => Value::integer(i32::from(time.microsecond())),
        TEMPORAL_PLAIN_TIME_NANOSECOND => Value::integer(i32::from(time.nanosecond())),
        _ => unreachable!("unknown Temporal.PlainTime getter"),
    })
}

pub fn to_temporal_zoned_date_time_with_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::ZonedDateTime, InterpError> {
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        let options = if options.is_undefined() {
            js_runtime::object::ObjectData::new_handle()
        } else {
            crate::interp::obj_as_object(&options)
                .cloned()
                .ok_or_else(|| {
                    InterpError::Throw(type_error_value("Temporal options must be an object"))
                })?
        };
        temporal_zoned_options(interp, module, Value::object(options))?;
        return Ok(zoned);
    }
    if let ValueData::String(source) = value.data() {
        // Parse before GetOptionsObject, but defer exact-time interpretation until
        // after the options are known. In particular, offset="use" and "ignore"
        // accept strings that the default "reject" interpretation does not.
        temporal_rs::parsed_intermediates::ParsedZonedDateTime::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        let options = if options.is_undefined() {
            js_runtime::object::ObjectData::new_handle()
        } else {
            crate::interp::obj_as_object(&options)
                .cloned()
                .ok_or_else(|| {
                    InterpError::Throw(type_error_value("Temporal options must be an object"))
                })?
        };
        let (disambiguation, offset, _) =
            temporal_zoned_options(interp, module, Value::object(options))?;
        return temporal_rs::ZonedDateTime::from_utf8(source.as_bytes(), disambiguation, offset)
            .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.ZonedDateTime input must be a string or object",
        )));
    }

    let calendar_value =
        interp.get_property_value(module, &value, &Value::string("calendar"), &value)?;
    let calendar = temporal_calendar_slot_aware(interp, module, &calendar_value)?;
    let day = temporal_small_integer_field::<u8>(interp, module, &value, "day")?;
    let hour = temporal_small_integer_field::<u8>(interp, module, &value, "hour")?;
    let microsecond = temporal_small_integer_field::<u16>(interp, module, &value, "microsecond")?;
    let millisecond = temporal_small_integer_field::<u16>(interp, module, &value, "millisecond")?;
    let minute = temporal_small_integer_field::<u8>(interp, module, &value, "minute")?;
    let month = temporal_small_integer_field::<u8>(interp, module, &value, "month")?;
    let month_code_value =
        interp.get_property_value(module, &value, &Value::string("monthCode"), &value)?;
    let month_code = if month_code_value.is_undefined() {
        None
    } else {
        let string = temporal_string_field(interp, module, month_code_value, "monthCode")?;
        Some(
            string
                .parse::<temporal_rs::MonthCode>()
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let nanosecond = temporal_small_integer_field::<u16>(interp, module, &value, "nanosecond")?;
    let offset_value =
        interp.get_property_value(module, &value, &Value::string("offset"), &value)?;
    let offset = if offset_value.is_undefined() {
        None
    } else {
        let string = temporal_string_field(interp, module, offset_value, "offset")?;
        Some(
            temporal_rs::UtcOffset::from_utf8(string.as_bytes())
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let second = temporal_small_integer_field::<u8>(interp, module, &value, "second")?;
    let time_zone_value =
        interp.get_property_value(module, &value, &Value::string("timeZone"), &value)?;
    let time_zone = temporal_time_zone_from_value(&time_zone_value)?;
    let year = temporal_integer_field(interp, module, &value, "year")?;

    let options = if options.is_undefined() {
        Value::object(js_runtime::object::ObjectData::new_handle())
    } else {
        options
    };
    let (disambiguation, offset_option, overflow) =
        temporal_zoned_options(interp, module, options)?;
    let calendar_fields = temporal_rs::fields::CalendarFields::new()
        .with_optional_year(year)
        .with_optional_month(month)
        .with_optional_month_code(month_code)
        .with_optional_day(day);
    let time = temporal_rs::partial::PartialTime::new()
        .with_hour(hour)
        .with_minute(minute)
        .with_second(second)
        .with_millisecond(millisecond)
        .with_microsecond(microsecond)
        .with_nanosecond(nanosecond);
    let mut partial = temporal_rs::partial::PartialZonedDateTime::new();
    partial.calendar = calendar;
    partial = partial
        .with_calendar_fields(calendar_fields)
        .with_time(time)
        .with_timezone(Some(time_zone));
    if let Some(offset) = offset {
        partial = partial.with_offset(offset);
    }
    temporal_rs::ZonedDateTime::from_partial_with_provider(
        partial,
        Some(overflow),
        Some(disambiguation),
        Some(offset_option),
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

pub fn temporal_zoned_date_time_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let zoned = temporal_zoned_date_time_value(this)?;
    let int = |value: i64| {
        i32::try_from(value)
            .map(Value::integer)
            .unwrap_or_else(|_| Value::number(value as f64))
    };
    Ok(match native {
        TEMPORAL_ZONED_DATE_TIME_EPOCH_MILLISECONDS => int(zoned.epoch_milliseconds()),
        TEMPORAL_ZONED_DATE_TIME_EPOCH_NANOSECONDS => Value::bigint(js_runtime::value::JsBigInt(
            zoned.epoch_nanoseconds().as_i128().to_string(),
        )),
        TEMPORAL_ZONED_DATE_TIME_TIME_ZONE_ID => Value::string(
            zoned
                .time_zone()
                .identifier_with_provider(&*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        ),
        TEMPORAL_ZONED_DATE_TIME_CALENDAR_ID => Value::string(zoned.calendar().identifier()),
        TEMPORAL_ZONED_DATE_TIME_YEAR => Value::integer(zoned.year()),
        TEMPORAL_ZONED_DATE_TIME_MONTH => Value::integer(i32::from(zoned.month())),
        TEMPORAL_ZONED_DATE_TIME_MONTH_CODE => Value::string(zoned.month_code().as_str()),
        TEMPORAL_ZONED_DATE_TIME_DAY => Value::integer(i32::from(zoned.day())),
        TEMPORAL_ZONED_DATE_TIME_HOUR => Value::integer(i32::from(zoned.hour())),
        TEMPORAL_ZONED_DATE_TIME_MINUTE => Value::integer(i32::from(zoned.minute())),
        TEMPORAL_ZONED_DATE_TIME_SECOND => Value::integer(i32::from(zoned.second())),
        TEMPORAL_ZONED_DATE_TIME_MILLISECOND => Value::integer(i32::from(zoned.millisecond())),
        TEMPORAL_ZONED_DATE_TIME_MICROSECOND => Value::integer(i32::from(zoned.microsecond())),
        TEMPORAL_ZONED_DATE_TIME_NANOSECOND => Value::integer(i32::from(zoned.nanosecond())),
        TEMPORAL_ZONED_DATE_TIME_OFFSET => Value::string(zoned.offset()),
        TEMPORAL_ZONED_DATE_TIME_OFFSET_NANOSECONDS => int(zoned.offset_nanoseconds()),
        TEMPORAL_ZONED_DATE_TIME_DAY_OF_WEEK => Value::integer(i32::from(zoned.day_of_week())),
        TEMPORAL_ZONED_DATE_TIME_DAY_OF_YEAR => Value::integer(i32::from(zoned.day_of_year())),
        TEMPORAL_ZONED_DATE_TIME_WEEK_OF_YEAR => zoned
            .week_of_year()
            .map_or_else(Value::undefined, |value| Value::integer(i32::from(value))),
        TEMPORAL_ZONED_DATE_TIME_YEAR_OF_WEEK => zoned
            .year_of_week()
            .map_or_else(Value::undefined, Value::integer),
        TEMPORAL_ZONED_DATE_TIME_DAYS_IN_WEEK => Value::integer(i32::from(zoned.days_in_week())),
        TEMPORAL_ZONED_DATE_TIME_DAYS_IN_MONTH => Value::integer(i32::from(zoned.days_in_month())),
        TEMPORAL_ZONED_DATE_TIME_DAYS_IN_YEAR => Value::integer(i32::from(zoned.days_in_year())),
        TEMPORAL_ZONED_DATE_TIME_MONTHS_IN_YEAR => {
            Value::integer(i32::from(zoned.months_in_year()))
        }
        TEMPORAL_ZONED_DATE_TIME_IN_LEAP_YEAR => Value::boolean(zoned.in_leap_year()),
        TEMPORAL_ZONED_DATE_TIME_HOURS_IN_DAY => Value::number(
            zoned
                .hours_in_day_with_provider(&*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        ),
        TEMPORAL_ZONED_DATE_TIME_ERA => zoned
            .era()
            .map_or_else(Value::undefined, |value| Value::string(value.to_string())),
        TEMPORAL_ZONED_DATE_TIME_ERA_YEAR => zoned
            .era_year()
            .map_or_else(Value::undefined, Value::integer),
        _ => unreachable!("unknown Temporal.ZonedDateTime getter"),
    })
}
