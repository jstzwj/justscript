use super::*;
use icu_locale::{
    extensions::{transform, unicode},
    Locale, LocaleCanonicalizer, LocaleExpander,
};

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "Locale",
        INTL_LOCALE_CTOR,
        1,
        &[
            ("getCalendars", INTL_LOCALE_CALENDARS, 0),
            ("getCollations", INTL_LOCALE_COLLATIONS, 0),
            ("getHourCycles", INTL_LOCALE_HOURS, 0),
            ("getNumberingSystems", INTL_LOCALE_NUMBERS, 0),
            ("getTextInfo", INTL_LOCALE_TEXT_INFO, 0),
            ("getTimeZones", INTL_LOCALE_ZONES, 0),
            ("getWeekInfo", INTL_LOCALE_WEEK_INFO, 0),
            ("maximize", INTL_LOCALE_MAXIMIZE, 0),
            ("minimize", INTL_LOCALE_MINIMIZE, 0),
            ("toString", INTL_LOCALE_STRING, 0),
        ],
        &[
            ("baseName", INTL_LOCALE_BASENAME),
            ("calendar", INTL_LOCALE_CALENDAR),
            ("caseFirst", INTL_LOCALE_CASE_FIRST),
            ("collation", INTL_LOCALE_COLLATION),
            ("firstDayOfWeek", INTL_LOCALE_FIRST_DAY),
            ("hourCycle", INTL_LOCALE_HOUR_CYCLE),
            ("language", INTL_LOCALE_LANGUAGE),
            ("numberingSystem", INTL_LOCALE_NUMBERING),
            ("numeric", INTL_LOCALE_NUMERIC),
            ("region", INTL_LOCALE_REGION),
            ("script", INTL_LOCALE_SCRIPT),
            ("variants", INTL_LOCALE_VARIANTS),
        ],
    );
}

fn invalid() -> InterpError {
    range_error("Invalid Unicode locale identifier")
}

pub(super) fn valid_type(s: &str) -> bool {
    s.split('-').all(|part| {
        (3..=8).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_alphanumeric())
    })
}

fn canonicalize(loc: &mut Locale) {
    LocaleCanonicalizer::new_extended().canonicalize(loc);
    let keywords = &mut loc.extensions.unicode.keywords;
    let replacements: Vec<_> = keywords
        .iter()
        .filter_map(|(k, v)| {
            let alias = data::lookup(&format!("{k}/{v}"))?;
            Some((*k, alias.parse::<unicode::Value>().ok()?))
        })
        .collect();
    for (key, value) in replacements {
        keywords.set(key, value);
    }
    let fields = &mut loc.extensions.transform.fields;
    for name in ["d0", "m0"] {
        let key: transform::Key = name.parse().unwrap();
        if let Some(value) = fields.get(&key) {
            if let Some(alias) = data::lookup(&format!("{name}/{value}")) {
                if let Ok(value) = alias.parse() {
                    fields.set(key, value);
                }
            }
        }
    }
}

// ICU4X stores ISO language subtags in three bytes. Unicode locale IDs
// also permit future 5–8 letter codes. Preserve them across operations;
// the private-use placeholder is used only to parse the remaining subtags.
pub(super) struct Tag {
    pub locale: Locale,
    long: Option<String>,
}

impl Tag {
    pub(super) fn language(&self) -> &str {
        self.long
            .as_deref()
            .unwrap_or(self.locale.id.language.as_str())
    }

    pub(super) fn render(&self, base: bool) -> String {
        let text = if base {
            self.locale.id.to_string()
        } else {
            self.locale.to_string()
        };
        match &self.long {
            None => text,
            Some(lang) => format!("{}{}", lang, &text[3..]),
        }
    }
}

fn long_language(s: &str) -> bool {
    (5..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic())
}

pub(super) fn parse(tag: &str) -> Result<Tag> {
    if tag.contains('_') || !tag.is_ascii() {
        return Err(invalid());
    }
    let language = tag.split('-').next().unwrap_or("");
    let long = long_language(language).then(|| language.to_ascii_lowercase());
    let mut locale = if long.is_some() {
        format!("qaa{}", &tag[language.len()..]).parse()
    } else {
        tag.parse()
    }
    .map_err(|_| invalid())?;
    canonicalize(&mut locale);
    Ok(Tag { locale, long })
}

fn canonical_tag(vm: &mut Interpreter, m: &BytecodeGraph<'_>, value: Value) -> Result<String> {
    if let Some(data) = slot(&value, "Locale") {
        return Ok(data.locale.clone());
    }
    if !value.is_object() && !matches!(value.data(), ValueData::String(_)) {
        return Err(type_error("Locale identifiers must be strings or objects"));
    }
    let tag = string(vm, m, value)?;
    Ok(parse(&tag)?.render(false))
}

pub(super) fn canonical_list(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Vec<String>> {
    if value.is_undefined() {
        return Ok(Vec::new());
    }
    if matches!(value.data(), ValueData::String(_)) || slot(&value, "Locale").is_some() {
        return Ok(vec![canonical_tag(vm, m, value)?]);
    }
    let obj = vm.to_object_value(&value)?;
    let raw = get(vm, m, &obj, "length")?;
    let len = vm.to_length_value(m, raw)?;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for i in 0..len {
        let key = Value::string(i.to_string());
        if vm.has_property_observable(m, &obj, &key)? {
            let v = vm.get_property_value(m, &obj, &key, &obj)?;
            let tag = canonical_tag(vm, m, v)?;
            if seen.insert(tag.clone()) {
                result.push(tag);
            }
        }
    }
    Ok(result)
}

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

fn weekday(value: &str) -> Option<i32> {
    DAYS.iter().position(|&s| s == value).map(|i| i as i32 + 1)
}

fn new_locale(vm: &Interpreter, loc: Tag) -> Value {
    instance(vm, IntlData::new("Locale", loc.render(false)))
}

pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let tag = canonical_tag(vm, m, arg(args, 0))?;
    let mut tag = parse(&tag)?;
    let loc = &mut tag.locale;
    let mut options = arg(args, 1);
    if !options.is_undefined() {
        options = vm.to_object_value(&options)?;
    }
    if let Some(lang) = option(vm, m, &options, "language", &[])? {
        tag.long = long_language(&lang).then(|| lang.to_ascii_lowercase());
        loc.id.language = if tag.long.is_some() { "qaa" } else { &lang }
            .parse()
            .map_err(|_| invalid())?;
    }
    if let Some(s) = option(vm, m, &options, "script", &[])? {
        loc.id.script = Some(s.parse().map_err(|_| invalid())?);
    }
    if let Some(s) = option(vm, m, &options, "region", &[])? {
        loc.id.region = Some(s.parse().map_err(|_| invalid())?);
    }
    if let Some(s) = option(vm, m, &options, "variants", &[])? {
        loc.id.variants.clear();
        for v in s.split('-') {
            if !loc.id.variants.push(v.parse().map_err(|_| invalid())?) {
                return Err(invalid());
            }
        }
    }
    for (name, key, allowed) in [
        ("calendar", "ca", &[][..]),
        ("collation", "co", &[][..]),
        ("firstDayOfWeek", "fw", &[][..]),
        ("hourCycle", "hc", &["h11", "h12", "h23", "h24"][..]),
        ("caseFirst", "kf", &["upper", "lower", "false"][..]),
        ("numeric", "kn", &[][..]),
        ("numberingSystem", "nu", &[][..]),
    ] {
        let mut value = if key == "kn" {
            let v = get(vm, m, &options, name)?;
            if v.is_undefined() {
                continue;
            }
            v.to_boolean().to_string()
        } else if let Some(v) = option(vm, m, &options, name, allowed)? {
            v
        } else {
            continue;
        };
        if key == "fw" && value.len() == 1 && matches!(value.as_bytes()[0], b'0'..=b'7') {
            let day = (value.as_bytes()[0] - b'0') as usize;
            value = DAYS[(day + 6) % 7].to_owned();
        }
        if !valid_type(&value) {
            return Err(invalid());
        }
        loc.extensions
            .unicode
            .keywords
            .set(key.parse().unwrap(), value.parse().map_err(|_| invalid())?);
    }
    canonicalize(loc);
    Ok(new_locale(vm, tag))
}

pub(super) fn keyword(loc: &Locale, key: &str) -> Option<String> {
    loc.extensions
        .unicode
        .keywords
        .get(&key.parse::<unicode::Key>().ok()?)
        .map(ToString::to_string)
}

pub(super) fn maximized(loc: &Locale) -> icu_locale::LanguageIdentifier {
    let mut id = loc.id.clone();
    LocaleExpander::new_extended().maximize(&mut id);
    id
}

pub(super) fn numbers(loc: &Locale) -> &'static str {
    data::lookup(&format!("numbering/{}", loc.id))
        .or_else(|| data::lookup(&format!("numbering/{}", loc.id.language)))
        .unwrap_or("latn")
}

pub(super) fn dispatch(vm: &Interpreter, id: u16, this: &Value) -> Result<Value> {
    let data = brand(this, "Locale")?;
    if id == INTL_LOCALE_STRING {
        return Ok(Value::string(data.locale.as_str()));
    }
    let mut tag = parse(&data.locale)?;
    let loc = &mut tag.locale;
    let key = |k| keyword(&loc, k);
    let attr = |k| key(k).map(Value::string).unwrap_or_else(Value::undefined);
    let preferred = |k, values: &str| {
        if let Some(v) = key(k) {
            strings(vm, [v])
        } else {
            strings(vm, values.split_ascii_whitespace())
        }
    };
    let expanded = maximized(&loc);
    let region = expanded
        .region
        .map(|r| r.to_string())
        .unwrap_or_else(|| "001".into());
    let local = |k| data::region(k, &region);
    Ok(match id {
        INTL_LOCALE_BASENAME => Value::string(tag.render(true)),
        INTL_LOCALE_CALENDAR => attr("ca"),
        INTL_LOCALE_CASE_FIRST => attr("kf"),
        INTL_LOCALE_COLLATION => attr("co"),
        INTL_LOCALE_FIRST_DAY => attr("fw"),
        INTL_LOCALE_HOUR_CYCLE => attr("hc"),
        INTL_LOCALE_LANGUAGE => Value::string(tag.language()),
        INTL_LOCALE_NUMBERING => attr("nu"),
        INTL_LOCALE_NUMERIC => Value::boolean(key("kn").is_some_and(|v| v.is_empty())),
        INTL_LOCALE_REGION => loc
            .id
            .region
            .map(|v| Value::string(v.to_string()))
            .unwrap_or_else(Value::undefined),
        INTL_LOCALE_SCRIPT => loc
            .id
            .script
            .map(|v| Value::string(v.to_string()))
            .unwrap_or_else(Value::undefined),
        INTL_LOCALE_VARIANTS => {
            let v: Vec<String> = loc.id.variants.iter().map(ToString::to_string).collect();
            if v.is_empty() {
                Value::undefined()
            } else {
                Value::string(v.join("-"))
            }
        }
        INTL_LOCALE_CALENDARS => preferred("ca", local("calendars")),
        INTL_LOCALE_COLLATIONS => preferred("co", data::collations(loc.id.language.as_str())),
        INTL_LOCALE_HOURS => preferred("hc", local("hours")),
        INTL_LOCALE_NUMBERS => preferred("nu", numbers(&loc)),
        INTL_LOCALE_TEXT_INFO => {
            let rtl = expanded
                .script
                .is_some_and(|s| data::contains(data::lookup("rtl").unwrap(), s.as_str()));
            object(
                vm,
                &[("direction", Value::string(if rtl { "rtl" } else { "ltr" }))],
            )
        }
        INTL_LOCALE_ZONES => match loc.id.region {
            Some(r) => strings(
                vm,
                data::lookup(&format!("zones/{r}"))
                    .unwrap_or("")
                    .split_ascii_whitespace(),
            ),
            None => Value::undefined(),
        },
        INTL_LOCALE_WEEK_INFO => {
            let first = key("fw")
                .as_deref()
                .and_then(weekday)
                .or_else(|| weekday(local("firstDay")))
                .unwrap_or(1);
            let start = weekday(local("weekendStart")).unwrap_or(6);
            let end = weekday(local("weekendEnd")).unwrap_or(7);
            let weekend = (1..=7)
                .filter(|&d| (d - start + 7) % 7 <= (end - start + 7) % 7)
                .map(Value::integer)
                .collect();

            object(
                vm,
                &[
                    ("firstDay", Value::integer(first)),
                    ("weekend", make_array(weekend, vm.array_prototype())),
                ],
            )
        }
        INTL_LOCALE_MAXIMIZE | INTL_LOCALE_MINIMIZE => {
            if tag.long.is_some() {
                return Ok(new_locale(vm, tag));
            }
            if id == INTL_LOCALE_MAXIMIZE {
                loc.id = expanded;
            } else {
                LocaleExpander::new_extended().minimize(&mut loc.id);
            }
            new_locale(vm, tag)
        }
        _ => unreachable!(),
    })
}

pub(super) fn expanded_region(base: &str) -> Option<String> {
    let mut id = base.parse::<icu_locale::LanguageIdentifier>().ok()?;
    if id.region.is_none() || id.script.is_some() {
        return None;
    }
    let language = id.language;
    LocaleExpander::new_extended().maximize(&mut id);
    (id.language == language && id.script.is_some()).then(|| id.to_string())
}

/// Lookup removes extensions before truncating the requested subtags.
fn lookup_tag(tag: &str) -> Option<&str> {
    static AVAILABLE: std::sync::OnceLock<HashSet<&'static str>> = std::sync::OnceLock::new();
    let available = AVAILABLE.get_or_init(|| {
        data::lookup("locales")
            .unwrap()
            .split_ascii_whitespace()
            .collect()
    });
    let mut base = tag;
    for (pos, _) in tag.match_indices('-') {
        if tag.len() == pos + 2 || tag.as_bytes().get(pos + 2) == Some(&b'-') {
            base = &tag[..pos];
            break;
        }
    }
    // Keep the requested language-region tag in resolvedOptions. The
    // script expanded for CLDR storage is an internal lookup detail.
    if !available.contains(base)
        && expanded_region(base).is_some_and(|id| available.contains(id.as_str()))
    {
        return Some(base);
    }
    loop {
        if let Some(&value) = available.get(base) {
            return Some(value);
        }
        (base, _) = base.rsplit_once('-')?;
    }
}

pub(super) fn supported_locales(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let mut tags = canonical_list(vm, m, arg(args, 0))?;
    let options = arg(args, 1);
    if !options.is_undefined() {
        let options = vm.to_object_value(&options)?;
        option(vm, m, &options, "localeMatcher", &["lookup", "best fit"])?;
    }
    tags.retain(|s| lookup_tag(s).is_some());
    Ok(strings(vm, tags))
}

pub(super) fn resolve(tags: &[String]) -> (String, Locale) {
    for tag in tags {
        if let Some(base) = lookup_tag(tag) {
            // All tags here have already passed CanonicalizeLocaleList.
            if let Ok(parsed) = parse(tag) {
                return (base.into(), parsed.locale);
            }
        }
    }
    ("en-US".to_owned(), "en-US".parse().unwrap())
}

pub(super) fn options(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
    coerce: bool,
) -> Result<(String, Locale, Value)> {
    let tags = canonical_list(vm, m, arg(args, 0))?;
    let mut opts = arg(args, 1);
    if !opts.is_undefined() && !opts.is_object() {
        if !coerce {
            return Err(type_error("Intl options must be an object"));
        }
        opts = vm.to_object_value(&opts)?;
    }
    option(vm, m, &opts, "localeMatcher", &["lookup", "best fit"])?;
    let (base, loc) = resolve(&tags);
    Ok((base, loc, opts))
}

/// Preserve relevant Unicode extension keys, except those overridden by
/// explicit options. Empty keyword values are the BCP-47 spelling of true.
pub(super) fn with_extensions(
    mut base: String,
    requested: &Locale,
    options: &[(&str, &str)],
) -> String {
    let mut prefix = "-u";
    for &(k, v) in options {
        if keyword(requested, k).as_deref() == Some(v) {
            base.push_str(prefix);
            prefix = "";
            base.push('-');
            base.push_str(k);
            if !v.is_empty() {
                base.push('-');
                base.push_str(v);
            }
        }
    }
    base
}
