//! ECMA-402 ListFormat. ICU chooses punctuation and conjunctions from
//! context. Element text is copied from the original JS strings so even
//! unpaired UTF-16 surrogates are preserved.
use super::*;
use icu_list::{
    options::{ListFormatterOptions, ListLength},
    ListFormatter,
};
use std::fmt;
use writeable::{Part, PartsWrite, Writeable};

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "ListFormat",
        INTL_LIST_CTOR,
        0,
        &[
            ("resolvedOptions", INTL_LIST_OPTIONS, 0),
            ("format", INTL_LIST_FORMAT, 1),
            ("formatToParts", INTL_LIST_PARTS, 1),
        ],
        &[],
    );
}

pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let (base, _, opts) = locale::options(vm, m, args, false)?;
    let kind = option(
        vm,
        m,
        &opts,
        "type",
        &["conjunction", "disjunction", "unit"],
    )?
    .unwrap_or_else(|| "conjunction".into());
    let style = option(vm, m, &opts, "style", &["long", "short", "narrow"])?
        .unwrap_or_else(|| "long".into());
    let mut data = IntlData::new("ListFormat", base);
    data.options.extend([("type", kind), ("style", style)]);
    Ok(instance(vm, data))
}

fn elements(vm: &mut Interpreter, m: &BytecodeGraph<'_>, value: Value) -> Result<Vec<JsString>> {
    let mut values = Vec::new();
    if !value.is_undefined() {
        let mut record = get_sync_iterator(vm, m, value)?;
        while let Some(value) = iterator_record_step_value(vm, m, &mut record)? {
            let ValueData::String(s) = value.data() else {
                close_iterator_preserving_throw(vm, m, record.iterator);
                return Err(type_error(
                    "Intl.ListFormat requires an iterable of strings",
                ));
            };
            values.push(s.clone());
        }
    }
    Ok(values)
}

struct Sink<'a> {
    inputs: std::slice::Iter<'a, JsString>,
    parts: Vec<(&'static str, JsString)>,
}

impl fmt::Write for Sink<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if !s.is_empty() {
            self.parts.push(("literal", s.into()));
        }
        Ok(())
    }
}

impl PartsWrite for Sink<'_> {
    type SubPartsWrite = Self;
    fn with_part(
        &mut self,
        part: Part,
        mut emit: impl FnMut(&mut Self) -> fmt::Result,
    ) -> fmt::Result {
        if part == icu_list::parts::ELEMENT {
            self.parts
                .push(("element", self.inputs.next().ok_or(fmt::Error)?.clone()));
            Ok(())
        } else {
            emit(self)
        }
    }
}

pub(super) fn parts(data: &IntlData, values: &[JsString]) -> Result<Vec<(&'static str, JsString)>> {
    let locale: icu_locale::Locale = data
        .locale
        .parse()
        .map_err(|_| range_error("Invalid locale for ListFormat"))?;
    let opts = ListFormatterOptions::default().with_length(match data.get("style") {
        "narrow" => ListLength::Narrow,
        "short" => ListLength::Short,
        _ => ListLength::Wide,
    });
    let fmt = match data.get("type") {
        "unit" => ListFormatter::try_new_unit(locale.into(), opts),
        "disjunction" => ListFormatter::try_new_or(locale.into(), opts),
        _ => ListFormatter::try_new_and(locale.into(), opts),
    }
    .map_err(|_| range_error("ListFormat locale data unavailable"))?;
    let mut sink = Sink {
        inputs: values.iter(),
        parts: Vec::new(),
    };
    fmt.format(values.iter().map(JsString::as_str))
        .write_to_parts(&mut sink)
        .map_err(|_| range_error("Invalid list pattern"))?;
    Ok(sink.parts)
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    let d = brand(this, "ListFormat")?;
    if id == INTL_LIST_OPTIONS {
        return Ok(object(
            vm,
            &[
                ("locale", Value::string(d.locale.as_str())),
                ("type", Value::string(d.get("type"))),
                ("style", Value::string(d.get("style"))),
            ],
        ));
    }
    let values = elements(vm, m, arg(args, 0))?;
    let entries = parts(&d, &values)?;
    Ok(if id == INTL_LIST_PARTS {
        make_array(
            entries
                .into_iter()
                .map(|(key, v)| {
                    object(
                        vm,
                        &[("type", Value::string(key)), ("value", Value::string(v))],
                    )
                })
                .collect(),
            vm.array_prototype(),
        )
    } else {
        let mut units = Vec::new();
        for (_, s) in entries {
            units.extend_from_slice(s.code_units());
        }
        Value::string(JsString::from_code_units(units))
    })
}
