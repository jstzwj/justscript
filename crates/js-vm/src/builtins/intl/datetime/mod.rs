//! ECMA-402 DateTimeFormat and locale-sensitive Date and Temporal methods.
//! Formatting a single value and a range share the same field patterns.
use super::*;
use number::{finish, Part};
use options::Kind;
use value::{Fields, Input};
mod options;
mod pattern;
mod render;
mod value;

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "DateTimeFormat",
        INTL_DATE_CTOR,
        0,
        &[
            ("resolvedOptions", INTL_DATE_OPTIONS, 0),
            ("formatToParts", INTL_DATE_PARTS, 1),
            ("formatRange", INTL_DATE_RANGE, 2),
            ("formatRangeToParts", INTL_DATE_RANGE_PARTS, 2),
        ],
        &[("format", INTL_DATE_FORMAT)],
    );
}
pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let d = options::read(vm, m, args, None)?;
    Ok(instance(vm, d))
}

pub(in crate::builtins) fn date_locale(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    ms: f64,
    args: &[Value],
    name: &str,
) -> Result<Value> {
    if !ms.is_finite() {
        return Ok(Value::string("Invalid Date"));
    }
    let defaults = match name {
        "toLocaleDateString" => Kind::Date,
        "toLocaleTimeString" => Kind::Time,
        _ => Kind::DateTime,
    };
    let request = options::read(vm, m, args, None)?;
    let d = options::project(&request, Kind::Legacy, true, defaults)?;
    let fields = Input::Milliseconds(ms).fields(&d)?;
    Ok(finish(vm, pattern::format(&d, &fields, None), false))
}

pub(in crate::builtins) fn temporal_locale(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    id: u16,
) -> Result<Value> {
    let input = Input::receiver(this, id)?;
    let request = options::read(vm, m, args, input.zone()?)?;
    let d = options::project(&request, input.kind(), true, input.kind())?;
    let fields = input.fields(&d)?;
    Ok(finish(vm, pattern::format(&d, &fields, None), false))
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    let receiver = if matches!(id, INTL_DATE_OPTIONS | INTL_DATE_FORMAT) {
        unwrap_receiver(vm, m, this, "DateTimeFormat")?
    } else {
        this.clone()
    };
    let d = brand(&receiver, "DateTimeFormat")?;
    match id {
        INTL_DATE_OPTIONS => {
            let mut opts = options::project(&d, Kind::Legacy, false, Kind::Date)?;
            pattern::resolve(&mut opts);
            Ok(resolved(vm, &opts, options::KEYS, None))
        }
        INTL_DATE_FORMAT => bound(vm, &receiver, INTL_DATE_BOUND, 1),
        INTL_DATE_BOUND | INTL_DATE_PARTS | INTL_DATE_RANGE | INTL_DATE_RANGE_PARTS => {
            let range = matches!(id, INTL_DATE_RANGE | INTL_DATE_RANGE_PARTS);
            if range && (arg(args, 0).is_undefined() || arg(args, 1).is_undefined()) {
                return Err(type_error("Missing range endpoint"));
            }
            let start = Input::read(vm, m, arg(args, 0))?;
            let end = range
                .then(|| Input::read(vm, m, arg(args, 1)))
                .transpose()?;
            let kind = start.kind();
            if kind == Kind::Zoned || end.as_ref().is_some_and(|v| v.kind() != kind) {
                return Err(type_error("Incompatible date/time values"));
            }
            let defaults = if kind == Kind::Legacy {
                Kind::Date
            } else {
                kind
            };
            let opts = options::project(&d, kind, false, defaults)?;
            let first = start.fields(&opts)?;
            let last = end.as_ref().map(|v| v.fields(&opts)).transpose()?;
            let parts = pattern::format(&opts, &first, last.as_ref());
            Ok(finish(
                vm,
                parts,
                matches!(id, INTL_DATE_PARTS | INTL_DATE_RANGE_PARTS),
            ))
        }
        _ => unreachable!(),
    }
}
