//! Date 构造器/解析/格式化/存取器（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// Turn the Date constructor's placeholder prototype into the realm's
/// `%DatePrototype%`. Date instances and subclasses share this object through
/// ordinary `GetPrototypeFromConstructor`; the time value itself remains in
/// the non-reflectable `ObjectData::date_value` internal slot.
pub fn wire_date_constructor(realm: &mut js_runtime::Realm) {
    let Some(constructor) = realm.globals.get("Date").cloned() else {
        return;
    };
    let prototype = crate::interp::get_property(&constructor, &Value::string("prototype"));
    let Some(prototype) = obj_as_object(&prototype).cloned() else {
        return;
    };
    let attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    {
        let mut data = prototype.borrow_mut();
        data.class = "Date";
        data.proto = realm.object_proto.clone().map(Value::object);
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor,
                attr,
            },
        );
        for (name, length) in [
            ("toString", 0),
            ("toDateString", 0),
            ("toTimeString", 0),
            ("toLocaleString", 0),
            ("toLocaleDateString", 0),
            ("toLocaleTimeString", 0),
            ("valueOf", 0),
            ("getTime", 0),
            ("getFullYear", 0),
            ("getUTCFullYear", 0),
            ("getMonth", 0),
            ("getUTCMonth", 0),
            ("getDate", 0),
            ("getUTCDate", 0),
            ("getDay", 0),
            ("getUTCDay", 0),
            ("getHours", 0),
            ("getUTCHours", 0),
            ("getMinutes", 0),
            ("getUTCMinutes", 0),
            ("getSeconds", 0),
            ("getUTCSeconds", 0),
            ("getMilliseconds", 0),
            ("getUTCMilliseconds", 0),
            ("getTimezoneOffset", 0),
            ("setTime", 1),
            ("setMilliseconds", 1),
            ("setUTCMilliseconds", 1),
            ("setSeconds", 2),
            ("setUTCSeconds", 2),
            ("setMinutes", 3),
            ("setUTCMinutes", 3),
            ("setHours", 4),
            ("setUTCHours", 4),
            ("setDate", 1),
            ("setUTCDate", 1),
            ("setMonth", 2),
            ("setUTCMonth", 2),
            ("setFullYear", 3),
            ("setUTCFullYear", 3),
            ("toUTCString", 0),
            ("toISOString", 0),
            ("toJSON", 1),
            ("toTemporalInstant", 0),
            ("getYear", 0),
            ("setYear", 1),
        ] {
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: native_fn_with_length(name, id::DATE_PROTO_METHOD, length),
                    attr,
                },
            );
        }
        // Annex B requires both properties to reference the same function.
        let utc = data.properties.get("toUTCString").unwrap().clone();
        data.insert_string_property("toGMTString".into(), utc);
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_primitive().id,
            PropertyDescriptor::Data {
                value: native_fn_with_length("[Symbol.toPrimitive]", id::DATE_PROTO_METHOD, 1),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.date_proto = Some(prototype);
}

pub const MS_PER_SECOND: i64 = 1_000;

pub const MS_PER_MINUTE: i64 = 60 * MS_PER_SECOND;

pub const MS_PER_HOUR: i64 = 60 * MS_PER_MINUTE;

pub const MS_PER_DAY: i64 = 24 * MS_PER_HOUR;

pub const MAX_DATE_MILLIS: f64 = 8.64e15;

#[derive(Clone, Copy)]
pub struct DateParts {
    year: i64,
    month: i64,
    date: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millisecond: i64,
}

pub fn current_time_millis() -> f64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64() * 1_000.0,
        Err(error) => -(error.duration().as_secs_f64() * 1_000.0),
    }
}

pub fn time_clip(value: f64) -> f64 {
    if value.is_finite() && value.abs() <= MAX_DATE_MILLIS {
        let integer = value.trunc();
        if integer == 0.0 {
            0.0
        } else {
            integer
        }
    } else {
        f64::NAN
    }
}

/// Days since 1970-01-01 for a proleptic-Gregorian civil date. `date` may be
/// outside the month's ordinary range, which is required for Date component
/// overflow normalization.
pub fn days_from_civil(mut year: i64, month: i64, date: i64) -> i64 {
    year -= i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + date - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let date = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, date)
}

pub fn make_date_value(
    year: f64,
    month: f64,
    date: f64,
    hour: f64,
    minute: f64,
    second: f64,
    millisecond: f64,
) -> f64 {
    if [year, month, date, hour, minute, second, millisecond]
        .iter()
        .any(|value| !value.is_finite())
    {
        return f64::NAN;
    }
    // Normalize before conversion. A saturating float-to-i64 cast followed
    // by integer addition can overflow on finite inputs such as MAX_VALUE.
    let month = month.trunc();
    let normalized_year = year.trunc() + (month / 12.0).floor();
    if normalized_year.abs() > 9_007_199_254_740_991.0 {
        return f64::NAN;
    }
    let normalized_month = month.rem_euclid(12.0) as i64 + 1;
    let first = days_from_civil(normalized_year as i64, normalized_month, 1);
    let days = first as f64 + date.trunc() - 1.0;
    time_clip(
        days * MS_PER_DAY as f64
            + hour.trunc() * MS_PER_HOUR as f64
            + minute.trunc() * MS_PER_MINUTE as f64
            + second.trunc() * MS_PER_SECOND as f64
            + millisecond.trunc(),
    )
}

pub fn date_parts(value: f64) -> Option<DateParts> {
    if !value.is_finite() {
        return None;
    }
    let millis = value.trunc() as i64;
    let days = millis.div_euclid(MS_PER_DAY);
    let within_day = millis.rem_euclid(MS_PER_DAY);
    let (year, month, date) = civil_from_days(days);
    Some(DateParts {
        year,
        month: month - 1,
        date,
        day: (days + 4).rem_euclid(7),
        hour: within_day / MS_PER_HOUR,
        minute: (within_day % MS_PER_HOUR) / MS_PER_MINUTE,
        second: (within_day % MS_PER_MINUTE) / MS_PER_SECOND,
        millisecond: within_day % MS_PER_SECOND,
    })
}

pub fn date_to_number(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    Ok(match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    })
}

pub fn date_argument_numbers(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Vec<f64>, InterpError> {
    args.iter()
        .cloned()
        .map(|value| date_to_number(interp, module, value))
        .collect()
}

pub fn date_value_from_args(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<f64, InterpError> {
    if args.is_empty() {
        return Ok(time_clip(current_time_millis()));
    }
    if args.len() == 1 {
        if let Some(value) = obj_as_object(&args[0]).and_then(|object| object.borrow().date_value().copied()) {
            return Ok(value);
        }
        let primitive = interp.to_primitive(
            module,
            args[0].clone(),
            crate::interp::ToPrimitiveHint::Default,
        )?;
        return match primitive.data() {
            ValueData::String(source) => Ok(time_clip(
                parse_date_string(source.as_str()).unwrap_or(f64::NAN),
            )),
            _ => {
                let number = crate::interp::to_number_of_primitive(&primitive)?;
                Ok(time_clip(match number.data() {
                    ValueData::Integer(value) => *value as f64,
                    ValueData::Number(value) => *value,
                    _ => unreachable!("ToNumber returned a non-number"),
                }))
            }
        };
    }
    let values = date_argument_numbers(interp, module, args)?;
    let mut year = values[0].trunc();
    if (0.0..=99.0).contains(&year) {
        year += 1900.0;
    }
    Ok(make_date_value(
        year,
        values[1],
        values.get(2).copied().unwrap_or(1.0),
        values.get(3).copied().unwrap_or(0.0),
        values.get(4).copied().unwrap_or(0.0),
        values.get(5).copied().unwrap_or(0.0),
        values.get(6).copied().unwrap_or(0.0),
    ))
}

pub fn date_utc(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<f64, InterpError> {
    if args.is_empty() {
        return Ok(f64::NAN);
    }
    let values = date_argument_numbers(interp, module, args)?;
    let mut year = values[0].trunc();
    if (0.0..=99.0).contains(&year) {
        year += 1900.0;
    }
    Ok(make_date_value(
        year,
        values.get(1).copied().unwrap_or(0.0),
        values.get(2).copied().unwrap_or(1.0),
        values.get(3).copied().unwrap_or(0.0),
        values.get(4).copied().unwrap_or(0.0),
        values.get(5).copied().unwrap_or(0.0),
        values.get(6).copied().unwrap_or(0.0),
    ))
}

pub fn date_this_value(this: &Value) -> Result<(JsObject, f64), InterpError> {
    let object = obj_as_object(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value("Date method receiver is not a Date"))
    })?;
    let value = object.borrow().date_value().copied().ok_or_else(|| {
        InterpError::Throw(type_error_value("Date method receiver is not a Date"))
    })?;
    Ok((object, value))
}

pub fn format_year(year: i64) -> String {
    if (0..=9_999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{year_abs:06}", year_abs = year.unsigned_abs())
    } else {
        format!("+{year:06}")
    }
}

pub fn format_display_year(year: i64) -> String {
    if year < 0 {
        format!("-{year_abs:04}", year_abs = year.unsigned_abs())
    } else {
        format!("{year:04}")
    }
}

pub fn format_iso_date(value: f64) -> Option<String> {
    let parts = date_parts(value)?;
    Some(format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        format_year(parts.year),
        parts.month + 1,
        parts.date,
        parts.hour,
        parts.minute,
        parts.second,
        parts.millisecond
    ))
}

pub fn format_date_string(value: f64) -> String {
    let Some(parts) = date_parts(value) else {
        return "Invalid Date".to_string();
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000 (UTC)",
        DAYS[parts.day as usize],
        MONTHS[parts.month as usize],
        parts.date,
        format_display_year(parts.year),
        parts.hour,
        parts.minute,
        parts.second
    )
}

pub fn format_utc_string(value: f64) -> String {
    let Some(parts) = date_parts(value) else {
        return "Invalid Date".to_string();
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS[parts.day as usize],
        parts.date,
        MONTHS[parts.month as usize],
        format_display_year(parts.year),
        parts.hour,
        parts.minute,
        parts.second
    )
}

pub fn parse_date_string(source: &str) -> Option<f64> {
    let source = source.trim();
    if source.starts_with("-000000-") {
        return None;
    }
    if let Some(value) = parse_implementation_date_string(source) {
        return Some(value);
    }
    let source = source.strip_suffix('Z').unwrap_or(source);
    let (date, time) = source
        .split_once('T')
        .map_or((source, None), |(date, time)| (date, Some(time)));
    let (year, rest) = if date.starts_with(['+', '-']) {
        if date.len() < 7 {
            return None;
        }
        (date[..7].parse::<f64>().ok()?, date.get(7..).unwrap_or(""))
    } else {
        let split = date.find('-').unwrap_or(date.len());
        (date[..split].parse::<f64>().ok()?, &date[split..])
    };
    let rest = rest.strip_prefix('-').unwrap_or(rest);
    let mut date_fields = rest.split('-').filter(|field| !field.is_empty());
    let month = date_fields.next().unwrap_or("1").parse::<f64>().ok()? - 1.0;
    let day = date_fields.next().unwrap_or("1").parse::<f64>().ok()?;
    if date_fields.next().is_some() {
        return None;
    }
    let (hour, minute, second, millisecond) = if let Some(time) = time {
        let mut fields = time.split(':');
        let hour = fields.next()?.parse::<f64>().ok()?;
        let minute = fields.next().unwrap_or("0").parse::<f64>().ok()?;
        let seconds = fields.next().unwrap_or("0");
        if fields.next().is_some() {
            return None;
        }
        let (second, millisecond) = if let Some((second, fraction)) = seconds.split_once('.') {
            let digits = fraction.chars().take(3).collect::<String>();
            (
                second.parse::<f64>().ok()?,
                format!("{digits:0<3}").parse::<f64>().ok()?,
            )
        } else {
            (seconds.parse::<f64>().ok()?, 0.0)
        };
        (hour, minute, second, millisecond)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    Some(make_date_value(
        year,
        month,
        day,
        hour,
        minute,
        second,
        millisecond,
    ))
}

pub fn parse_implementation_date_string(source: &str) -> Option<f64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let fields: Vec<&str> = source.split_whitespace().collect();
    let (date, month, year, time) = if fields.first().is_some_and(|field| field.ends_with(',')) {
        // `toUTCString`: Thu, 01 Jan 1970 00:00:00 GMT
        (
            fields.get(1)?,
            fields.get(2)?,
            fields.get(3)?,
            fields.get(4)?,
        )
    } else if fields.len() >= 5 {
        // `toString`: Thu Jan 01 1970 00:00:00 GMT+0000 (UTC)
        (
            fields.get(2)?,
            fields.get(1)?,
            fields.get(3)?,
            fields.get(4)?,
        )
    } else {
        return None;
    };
    let month = MONTHS.iter().position(|candidate| candidate == month)? as f64;
    let mut time_fields = time.split(':');
    let hour = time_fields.next()?.parse::<f64>().ok()?;
    let minute = time_fields.next()?.parse::<f64>().ok()?;
    let second = time_fields.next()?.parse::<f64>().ok()?;
    Some(make_date_value(
        year.parse::<f64>().ok()?,
        month,
        date.parse::<f64>().ok()?,
        hour,
        minute,
        second,
        0.0,
    ))
}

pub fn format_date_only(value: f64) -> String {
    let Some(parts) = date_parts(value) else {
        return "Invalid Date".to_string();
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {} {:02} {}",
        DAYS[parts.day as usize],
        MONTHS[parts.month as usize],
        parts.date,
        format_display_year(parts.year)
    )
}

pub fn format_time_only(value: f64) -> String {
    let Some(parts) = date_parts(value) else {
        return "Invalid Date".to_string();
    };
    format!(
        "{:02}:{:02}:{:02} GMT+0000 (UTC)",
        parts.hour, parts.minute, parts.second
    )
}

pub fn date_component(value: f64, name: &str) -> Value {
    let Some(parts) = date_parts(value) else {
        return Value::number(f64::NAN);
    };
    let value = match name {
        "getFullYear" | "getUTCFullYear" => parts.year,
        "getMonth" | "getUTCMonth" => parts.month,
        "getDate" | "getUTCDate" => parts.date,
        "getDay" | "getUTCDay" => parts.day,
        "getHours" | "getUTCHours" => parts.hour,
        "getMinutes" | "getUTCMinutes" => parts.minute,
        "getSeconds" | "getUTCSeconds" => parts.second,
        "getMilliseconds" | "getUTCMilliseconds" => parts.millisecond,
        "getYear" => parts.year - 1900,
        "getTimezoneOffset" => 0,
        _ => unreachable!("unknown Date getter"),
    };
    i32::try_from(value)
        .map(Value::integer)
        .unwrap_or_else(|_| Value::number(value as f64))
}

pub fn date_setter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &JsObject,
    current: f64,
    name: &str,
    args: &[Value],
) -> Result<Value, InterpError> {
    let first = date_to_number(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    if name == "setTime" {
        let value = time_clip(first);
        object.borrow_mut().set_date_value(Some(value));
        return Ok(Value::number(value));
    }
    let mut optional = Vec::with_capacity(args.len().saturating_sub(1));
    for value in args.iter().skip(1).cloned() {
        optional.push(date_to_number(interp, module, value)?);
    }
    let full_year_setter = matches!(name, "setFullYear" | "setUTCFullYear" | "setYear");
    let Some(parts) = date_parts(if current.is_finite() {
        current
    } else if full_year_setter {
        0.0
    } else {
        f64::NAN
    }) else {
        // The receiver's time value is captured before argument coercion.
        // Coercion may mutate the same Date (for example valueOf calls
        // setTime); an invalid captured value returns NaN without overwriting
        // that side effect.
        return Ok(Value::number(f64::NAN));
    };
    let optional =
        |index: usize, fallback: i64| optional.get(index).copied().unwrap_or(fallback as f64);
    let (mut year, mut month, mut date) =
        (parts.year as f64, parts.month as f64, parts.date as f64);
    let (mut hour, mut minute, mut second, mut millisecond) = (
        parts.hour as f64,
        parts.minute as f64,
        parts.second as f64,
        parts.millisecond as f64,
    );
    match name {
        "setMilliseconds" | "setUTCMilliseconds" => millisecond = first,
        "setSeconds" | "setUTCSeconds" => {
            second = first;
            millisecond = optional(0, parts.millisecond);
        }
        "setMinutes" | "setUTCMinutes" => {
            minute = first;
            second = optional(0, parts.second);
            millisecond = optional(1, parts.millisecond);
        }
        "setHours" | "setUTCHours" => {
            hour = first;
            minute = optional(0, parts.minute);
            second = optional(1, parts.second);
            millisecond = optional(2, parts.millisecond);
        }
        "setDate" | "setUTCDate" => date = first,
        "setMonth" | "setUTCMonth" => {
            month = first;
            date = optional(0, parts.date);
        }
        "setFullYear" | "setUTCFullYear" => {
            year = first;
            month = optional(0, parts.month);
            date = optional(1, parts.date);
        }
        "setYear" => {
            year = first.trunc();
            if (0.0..=99.0).contains(&year) {
                year += 1900.0;
            }
        }
        _ => unreachable!("unknown Date setter"),
    }
    let value = make_date_value(year, month, date, hour, minute, second, millisecond);
    object.borrow_mut().set_date_value(Some(value));
    Ok(Value::number(value))
}

pub fn date_prototype_method(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    name: &str,
) -> Result<NativeResult, InterpError> {
    if name == "[Symbol.toPrimitive]" {
        if !this.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Date @@toPrimitive receiver is not an object",
            )));
        }
        let hint = args.first().and_then(|value| match value.data() {
            ValueData::String(value) => Some(value.as_str()),
            _ => None,
        });
        let hint = match hint {
            Some("number") => crate::interp::ToPrimitiveHint::Number,
            Some("default" | "string") => crate::interp::ToPrimitiveHint::String,
            _ => {
                return Err(InterpError::Throw(type_error_value(
                    "invalid Date @@toPrimitive hint",
                )))
            }
        };
        return interp
            .ordinary_to_primitive(module, this.clone(), hint)
            .map(NativeResult::Value);
    }
    if name == "toJSON" {
        let object = interp.to_object_value(this)?;
        let primitive = interp.to_primitive(
            module,
            object.clone(),
            crate::interp::ToPrimitiveHint::Number,
        )?;
        if matches!(primitive.data(), ValueData::Number(value) if !value.is_finite()) {
            return Ok(NativeResult::Value(Value::null()));
        }
        let method =
            interp.get_property_value(module, &object, &Value::string("toISOString"), &object)?;
        if !method.is_function() {
            return Err(InterpError::Throw(type_error_value(
                "toISOString is not callable",
            )));
        }
        return interp
            .call_value(module, method, Vec::new(), object)
            .map(NativeResult::Value);
    }
    let (object, value) = date_this_value(this)?;
    let result = match name {
        "valueOf" | "getTime" => Value::number(value),
        "getFullYear" | "getUTCFullYear" | "getMonth" | "getUTCMonth" | "getDate"
        | "getUTCDate" | "getDay" | "getUTCDay" | "getHours" | "getUTCHours" | "getMinutes"
        | "getUTCMinutes" | "getSeconds" | "getUTCSeconds" | "getMilliseconds"
        | "getUTCMilliseconds" | "getTimezoneOffset" | "getYear" => date_component(value, name),
        "toISOString" => Value::string(
            format_iso_date(value)
                .ok_or_else(|| InterpError::Throw(range_error_value("invalid time value")))?,
        ),
        "toUTCString" | "toGMTString" => Value::string(format_utc_string(value)),
        "toLocaleString" | "toLocaleDateString" | "toLocaleTimeString" => {
            intl::date_locale(interp, module, value, args, name)?
        }
        "toString" => Value::string(format_date_string(value)),
        "toDateString" => Value::string(format_date_only(value)),
        "toTimeString" => Value::string(format_time_only(value)),
        "toTemporalInstant" => {
            if !value.is_finite() {
                return Err(InterpError::Throw(range_error_value("invalid time value")));
            }
            let milliseconds = js_runtime::value::JsBigInt::parse(&format!("{value:.0}"))
                .ok_or_else(|| InterpError::Internal("valid Date value was not integral".into()))?;
            let nanoseconds = milliseconds.mul(&js_runtime::value::JsBigInt::from_i64(1_000_000));
            let instant = js_runtime::object::ObjectData::new_handle();
            {
                let mut data = instant.borrow_mut();
                data.class = "Temporal.Instant";
                data.insert_string_property(
                    "epochNanoseconds".into(),
                    PropertyDescriptor::Data {
                        value: Value::bigint(nanoseconds),
                        attr: Attribute::read_only(),
                    },
                );
            }
            Value::object(instant)
        }
        name if name.starts_with("set") => {
            return date_setter(interp, module, &object, value, name, args).map(NativeResult::Value)
        }
        _ => {
            return Err(InterpError::Internal(format!(
                "unknown Date prototype method {name}"
            )))
        }
    };
    Ok(NativeResult::Value(result))
}

pub fn format_simple_value(args: &[Value]) -> Value {
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let formatted = match value.data() {
        ValueData::String(string) => json_quote(string.as_str()),
        ValueData::BigInt(bigint) => format!("{}n", js_runtime::value::bigint_ref(bigint).0),
        ValueData::Number(number) if *number == 0.0 && number.is_sign_negative() => "-0".into(),
        _ => to_string(&value),
    };
    Value::string(formatted)
}

/// Format an array-like as `"[a, b, c]"` (each element via `ToString`) for the
/// mismatch diagnostic — the role `compareArray.format` plays upstream. The
/// bound uses the same `ToNumber(length)` rule as the comparison; only called
/// after a comparison already read the elements without throwing.
pub fn format_array_like(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<String, InterpError> {
    let length = interp.get_property_value(module, value, &Value::string("length"), value)?;
    let bound = length_to_bound(&length);
    let mut parts = Vec::with_capacity(bound);
    for i in 0..bound {
        let v = interp.get_property_value(module, value, &Value::string(i.to_string()), value)?;
        parts.push(to_string(&v));
    }
    Ok(format!("[{}]", parts.join(", ")))
}

/// Format a finite binary64 with the exact rounding required by
/// `Number.prototype.toFixed`. The scaled value is computed as an integer
/// ratio from the IEEE-754 mantissa and exponent; no intermediate `f64`
/// multiplication or host formatter is allowed to round it a second time.
pub fn format_fixed_decimal(number: f64, fraction_digits: usize) -> String {
    debug_assert!(number.is_finite());
    let negative = number.is_sign_negative() && number != 0.0;
    let bits = number.abs().to_bits();
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & 0x000f_ffff_ffff_ffff;
    let (mantissa, exponent) = if exponent_bits == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1_u64 << 52), exponent_bits - 1023 - 52)
    };

    let ten_scale = js_runtime::value::JsBigInt::from_i64(5)
        .pow(&js_runtime::value::JsBigInt::from_i64(
            fraction_digits as i64,
        ))
        .expect("fractionDigits is bounded to 100");
    let mut scaled = js_runtime::value::JsBigInt::from_i64(mantissa as i64).mul(&ten_scale);
    let binary_shift = exponent + fraction_digits as i32;
    if binary_shift >= 0 {
        scaled = scaled
            .shl(&js_runtime::value::JsBigInt::from_i64(binary_shift as i64))
            .expect("binary64 fixed-format shift is bounded");
    } else {
        let divisor = js_runtime::value::JsBigInt::from_i64(2)
            .pow(&js_runtime::value::JsBigInt::from_i64(
                (-binary_shift) as i64,
            ))
            .expect("binary64 denominator exponent is bounded");
        let (quotient, remainder) = scaled
            .div_rem(&divisor)
            .expect("the power-of-two divisor is non-zero");
        scaled = if remainder
            .mul(&js_runtime::value::JsBigInt::from_i64(2))
            .cmp_signed(&divisor)
            != std::cmp::Ordering::Less
        {
            quotient.add(&js_runtime::value::JsBigInt::from_i64(1))
        } else {
            quotient
        };
    }

    let mut digits = scaled.0;
    if fraction_digits > 0 {
        if digits.len() <= fraction_digits {
            digits.insert_str(0, &"0".repeat(fraction_digits + 1 - digits.len()));
        }
        digits.insert(digits.len() - fraction_digits, '.');
    }
    if negative {
        digits.insert(0, '-');
    }
    digits
}

pub fn format_number_simple(n: f64) -> String {
    crate::interp::format_number(n)
}
