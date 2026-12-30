//! ECMA-402 Collator and String internationalization methods.
use super::*;
use icu_collator::{
    options::{AlternateHandling, CaseLevel, CollatorOptions, Strength},
    preferences::{CollationCaseFirst, CollationNumericOrdering},
    Collator, CollatorPreferences,
};

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "Collator",
        INTL_COLLATOR_CTOR,
        0,
        &[("resolvedOptions", INTL_COLLATOR_OPTIONS, 0)],
        &[("compare", INTL_COLLATOR_COMPARE)],
    );
}

fn settings(vm: &mut Interpreter, m: &BytecodeGraph<'_>, args: &[Value]) -> Result<IntlData> {
    let tags = locale::canonical_list(vm, m, arg(args, 0))?;
    let mut opts = arg(args, 1);
    if !opts.is_undefined() {
        opts = vm.to_object_value(&opts)?;
    }
    let usage =
        option(vm, m, &opts, "usage", &["sort", "search"])?.unwrap_or_else(|| "sort".into());
    option(vm, m, &opts, "localeMatcher", &["lookup", "best fit"])?;
    let co = option(vm, m, &opts, "collation", &[])?;
    if co.as_deref().is_some_and(|v| !locale::valid_type(v)) {
        return Err(range_error("Invalid collation type"));
    }
    let numeric = boolean_option(vm, m, &opts, "numeric")?;
    let case_first = option(vm, m, &opts, "caseFirst", &["lower", "upper", "false"])?;
    let (base, requested) = locale::resolve(&tags);
    let supported = data::collations(base.split('-').next().unwrap_or_default());
    let usable = |s: &String| usage != "search" && data::contains(supported, s);
    let co = co
        .filter(usable)
        .or_else(|| locale::keyword(&requested, "co").filter(usable))
        .unwrap_or_else(|| "default".into());
    let numeric = numeric
        .unwrap_or_else(|| locale::keyword(&requested, "kn").is_some_and(|kn| kn.is_empty()));
    let case_first = case_first
        .or_else(|| {
            locale::keyword(&requested, "kf")
                .filter(|v| matches!(v.as_str(), "upper" | "lower" | "false"))
        })
        .unwrap_or_else(|| "false".into());
    let sensitivity = option(
        vm,
        m,
        &opts,
        "sensitivity",
        &["base", "accent", "case", "variant"],
    )?
    .unwrap_or_else(|| "variant".into());
    let punctuation = boolean_option(vm, m, &opts, "ignorePunctuation")?
        .unwrap_or_else(|| base.split('-').next() == Some("th"));
    let locale = locale::with_extensions(
        base,
        &requested,
        &[
            ("co", &co),
            ("kf", &case_first),
            ("kn", if numeric { "" } else { "false" }),
        ],
    );
    let mut data = IntlData::new("Collator", locale);
    data.options.extend([
        ("usage", usage),
        ("sensitivity", sensitivity),
        ("ignorePunctuation", punctuation.to_string()),
        ("collation", co),
        ("numeric", numeric.to_string()),
        ("caseFirst", case_first),
    ]);
    Ok(data)
}

pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let d = settings(vm, m, args)?;
    Ok(instance(vm, d))
}

fn compare(d: &IntlData, left: &JsString, right: &JsString) -> Result<Value> {
    if left.code_units() == right.code_units() {
        return Ok(Value::integer(0));
    }
    let mut opts = CollatorOptions::default();
    opts.strength = Some(match d.get("sensitivity") {
        "case" | "base" => Strength::Primary,
        "accent" => Strength::Secondary,
        _ => Strength::Tertiary,
    });
    if d.get("sensitivity") == "case" {
        opts.case_level = Some(CaseLevel::On);
    }
    opts.alternate_handling = Some(if d.get("ignorePunctuation") == "true" {
        AlternateHandling::Shifted
    } else {
        AlternateHandling::NonIgnorable
    });
    let mut locale: icu_locale::Locale = d
        .locale
        .parse()
        .map_err(|_| range_error("Invalid collation locale"))?;
    let co = if d.get("usage") == "search" {
        // ICU4X omits the search tailoring. In German the phonebook
        // tailoring supplies the required umlaut expansions (ä = ae).
        if locale.id.language.as_str() == "de" {
            "phonebk"
        } else {
            "search"
        }
    } else {
        d.get("collation")
    };
    if co != "default" {
        locale.extensions.unicode.keywords.set(
            "co".parse().unwrap(),
            co.parse().map_err(|_| range_error("Invalid collation"))?,
        );
    }
    let mut prefs: CollatorPreferences = locale.into();
    prefs.numeric_ordering = Some(if d.get("numeric") == "true" {
        CollationNumericOrdering::True
    } else {
        CollationNumericOrdering::False
    });
    prefs.case_first = Some(match d.get("caseFirst") {
        "upper" => CollationCaseFirst::Upper,
        "lower" => CollationCaseFirst::Lower,
        _ => CollationCaseFirst::False,
    });
    let collator =
        Collator::try_new(prefs, opts).map_err(|_| range_error("Collation data unavailable"))?;
    Ok(Value::integer(
        collator.compare_utf16(left.code_units(), right.code_units()) as i32,
    ))
}

pub(crate) fn compare_strings(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    let left = string_this_value(vm, m, this, "localeCompare")?;
    let right = string_value(vm, m, arg(args, 0))?;
    let d = settings(vm, m, args.get(1..).unwrap_or_default())?;
    compare(&d, &left, &right)
}

fn case_map(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    upper: bool,
) -> Result<Value> {
    let input = string_this_value(
        vm,
        m,
        this,
        if upper {
            "toLocaleUpperCase"
        } else {
            "toLocaleLowerCase"
        },
    )?;
    let list = locale::canonical_list(vm, m, arg(args, 0))?;
    // Case mapping considers only the first locale after validating the full list.
    let lang = locale::parse(list.first().map(String::as_str).unwrap_or("en-US"))?
        .locale
        .id;
    Ok(super::super::string::map_case(&input, &lang, upper))
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    if matches!(id, INTL_COLLATOR_LOWER | INTL_COLLATOR_UPPER) {
        return case_map(vm, m, this, args, id == INTL_COLLATOR_UPPER);
    }
    let d = brand(this, "Collator")?;
    match id {
        INTL_COLLATOR_COMPARE => bound(vm, this, INTL_COLLATOR_BOUND, 2),
        INTL_COLLATOR_BOUND => {
            let left = string_value(vm, m, arg(args, 0))?;
            let right = string_value(vm, m, arg(args, 1))?;
            compare(&d, &left, &right)
        }
        INTL_COLLATOR_OPTIONS => Ok(object(
            vm,
            &[
                ("locale", Value::string(d.locale.as_str())),
                ("usage", Value::string(d.get("usage"))),
                ("sensitivity", Value::string(d.get("sensitivity"))),
                (
                    "ignorePunctuation",
                    Value::boolean(d.get("ignorePunctuation") == "true"),
                ),
                ("collation", Value::string(d.get("collation"))),
                ("numeric", Value::boolean(d.get("numeric") == "true")),
                ("caseFirst", Value::string(d.get("caseFirst"))),
            ],
        )),
        _ => unreachable!(),
    }
}
