//! Intl.DisplayNames.
use super::*;

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "DisplayNames",
        INTL_DISPLAY_CTOR,
        2,
        &[
            ("resolvedOptions", INTL_DISPLAY_OPTIONS, 0),
            ("of", INTL_DISPLAY_OF, 1),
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
    let style = option(vm, m, &opts, "style", &["long", "short", "narrow"])?
        .unwrap_or_else(|| "long".into());
    let kind = option(
        vm,
        m,
        &opts,
        "type",
        &[
            "language",
            "region",
            "script",
            "currency",
            "calendar",
            "dateTimeField",
        ],
    )?
    .ok_or_else(|| type_error("A type is required for Intl.DisplayNames"))?;
    let fallback =
        option(vm, m, &opts, "fallback", &["code", "none"])?.unwrap_or_else(|| "code".into());
    let language = option(vm, m, &opts, "languageDisplay", &["dialect", "standard"])?
        .unwrap_or_else(|| "dialect".into());
    let mut d = IntlData::new("DisplayNames", base);
    if kind == "language" {
        d.options.push(("languageDisplay", language));
    }
    d.options
        .extend([("style", style), ("type", kind), ("fallback", fallback)]);
    Ok(instance(vm, d))
}

fn canonical(kind: &str, s: &str) -> Result<String> {
    let invalid = || range_error("Invalid code for Intl.DisplayNames");
    Ok(match kind {
        "language" => {
            let tag = locale::parse(s)?;
            if !tag.locale.extensions.is_empty() {
                return Err(invalid());
            }
            tag.render(true)
        }
        "region" => s
            .parse::<icu_locale::subtags::Region>()
            .map_err(|_| invalid())?
            .to_string(),
        "script" => s
            .parse::<icu_locale::subtags::Script>()
            .map_err(|_| invalid())?
            .to_string(),
        "currency" if number::valid_currency(s) => s.to_ascii_uppercase(),
        "calendar" if locale::valid_type(s) => {
            let code = s.to_ascii_lowercase();
            data::lookup(&format!("ca/{code}"))
                .unwrap_or(&code)
                .to_owned()
        }
        "dateTimeField"
            if matches!(
                s,
                "era"
                    | "year"
                    | "quarter"
                    | "month"
                    | "weekOfYear"
                    | "weekday"
                    | "day"
                    | "dayPeriod"
                    | "hour"
                    | "minute"
                    | "second"
                    | "timeZoneName"
            ) =>
        {
            s.into()
        }
        _ => return Err(invalid()),
    })
}

fn display(d: &IntlData, code: &str) -> Option<String> {
    let kind = d.get("type");
    if kind == "currency" {
        return data::numbers(&d.locale)
            .find(&format!("c/{code}/displayName"))
            .map(str::to_owned);
    }
    let table = data::names(&d.locale);
    let style = d.get("style");
    let name = |kind: &str, s: &str| {
        let key = format!("{kind}/{s}");
        if style != "long" {
            if let Some(v) = table.find(&format!("{key}-alt-short")) {
                return Some(v);
            }
        }
        table.find(&key)
    };
    if kind == "dateTimeField" {
        let field = match code {
            "weekOfYear" => "week",
            "timeZoneName" => "zone",
            "dayPeriod" => "dayperiod",
            other => other,
        };
        return table
            .find(&format!("dateTimeField/{field}-{style}"))
            .or_else(|| name(kind, field))
            .map(str::to_owned);
    }
    if kind != "language" || d.get("languageDisplay") == "dialect" {
        if let Some(text) = name(kind, code) {
            return Some(text.to_owned());
        }
    }
    if kind != "language" {
        return None;
    }
    let tag = locale::parse(code).ok()?;
    let base = name("language", tag.language())?;
    let mut fields = Vec::new();
    let id = &tag.locale.id;
    if let Some(script) = id.script {
        fields.push(
            name("script", script.as_str())
                .unwrap_or(script.as_str())
                .to_owned(),
        );
    }
    if let Some(region) = id.region {
        fields.push(
            name("region", region.as_str())
                .unwrap_or(region.as_str())
                .to_owned(),
        );
    }
    for variant in id.variants.iter() {
        let key = variant.as_str().to_ascii_uppercase();
        fields.push(name("variant", &key).unwrap_or(&key).to_owned());
    }
    let combine = |pattern: &str, a: &str, b: &str| pattern.replace("{0}", a).replace("{1}", b);
    let separator = table.find("localeSeparator").unwrap_or("{0}, {1}");
    let extra = fields.into_iter().reduce(|a, b| combine(separator, &a, &b));
    Some(match extra {
        Some(info) => combine(
            table.find("localePattern").unwrap_or("{0} ({1})"),
            base,
            &info,
        ),
        None => base.to_owned(),
    })
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    let d = brand(this, "DisplayNames")?;
    if id == INTL_DISPLAY_OPTIONS {
        return Ok(resolved(
            vm,
            &d,
            &["style", "type", "fallback", "languageDisplay"],
            None,
        ));
    }
    let code = canonical(d.get("type"), &string(vm, m, arg(args, 0))?)?;
    Ok(match display(&d, &code) {
        Some(label) => Value::string(label),
        None if d.get("fallback") == "none" => Value::undefined(),
        None => Value::string(code),
    })
}
