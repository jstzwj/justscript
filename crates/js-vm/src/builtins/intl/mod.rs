//! ECMA-402 intrinsics. Constructor and prototype identity is realm-local.
//! CLDR tables and locale algorithms are shared and do not hold JS handles.
use super::*;
use id::*;
use js_runtime::object::{IntlData, ObjectData};
use js_runtime::value::JsSymbol;
use js_runtime::Realm;

mod categories;
mod collator;
mod data;
mod datetime;
mod digits;
mod display;
mod duration;
mod list;
mod locale;
pub(super) use datetime::{date_locale, temporal_locale};
pub(super) use duration::temporal_duration_string;
mod number;
mod plural;
mod relative;
pub(super) use collator::compare_strings;
mod segmenter;

type Result<T> = std::result::Result<T, InterpError>;
type Method = (&'static str, u16, u16);

const METHOD: Attribute = Attribute {
    writable: true,
    enumerable: false,
    configurable: true,
};
const ACCESSOR: Attribute = Attribute {
    writable: false,
    ..METHOD
};

fn type_error(message: &str) -> InterpError {
    InterpError::Throw(type_error_value(message))
}
fn range_error(message: &str) -> InterpError {
    InterpError::Throw(range_error_value(message))
}

fn tag(object: &JsObject, name: &str) {
    object.borrow_mut().insert_symbol_property(
        JsSymbol::to_string_tag().id,
        PropertyDescriptor::data_with(Value::string(name), ACCESSOR),
    );
}

fn method(realm: &Realm, object: &JsObject, (key, native, length): Method) {
    let function = native_method(realm, key, native, length);
    object
        .borrow_mut()
        .insert_string_property(key.into(), PropertyDescriptor::data_with(function, METHOD));
}

fn install_class(
    realm: &mut Realm,
    namespace: &JsObject,
    name: &'static str,
    id: u16,
    length: u16,
    methods: &[Method],
    getters: &[(&str, u16)],
) {
    let proto = ObjectData::new_handle();
    proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    tag(&proto, &format!("Intl.{name}"));
    let ctor = native_method(realm, name, id, length);
    let function = ctor.as_function().unwrap();
    if id != INTL_LOCALE_CTOR {
        method(
            realm,
            &function.object,
            ("supportedLocalesOf", INTL_SUPPORTED_LOCALES, 1),
        );
    }
    function.object.borrow_mut().insert_string_property(
        "prototype".into(),
        PropertyDescriptor::data_with(Value::object(proto.clone()), Attribute::read_only()),
    );
    proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::data_with(ctor.clone(), METHOD),
    );
    for &entry in methods {
        method(realm, &proto, entry);
    }
    for &(key, native) in getters {
        let get = native_method(realm, &format!("get {key}"), native, 0);
        proto.borrow_mut().insert_string_property(
            key.into(),
            PropertyDescriptor::Accessor {
                get: Some(get),
                set: None,
                attr: ACCESSOR,
            },
        );
    }
    realm.intl_prototypes.insert(name, proto);
    namespace.borrow_mut().insert_string_property(
        name.into(),
        PropertyDescriptor::data_with(ctor.clone(), METHOD),
    );
}

pub(crate) fn install(realm: &mut Realm) {
    let intl = ObjectData::new_handle();
    intl.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    tag(&intl, "Intl");
    method(
        realm,
        &intl,
        ("getCanonicalLocales", INTL_CANONICAL_LOCALES, 1),
    );
    method(
        realm,
        &intl,
        ("supportedValuesOf", INTL_SUPPORTED_VALUES, 1),
    );
    locale::install(realm, &intl);
    datetime::install(realm, &intl);
    display::install(realm, &intl);
    duration::install(realm, &intl);
    relative::install(realm, &intl);
    number::install(realm, &intl);
    plural::install(realm, &intl);
    collator::install(realm, &intl);
    list::install(realm, &intl);
    segmenter::install(realm, &intl);
    realm.globals.insert("Intl".into(), Value::object(intl));
}

fn instance(vm: &Interpreter, data: IntlData) -> Value {
    let obj = ObjectData::new_handle();
    {
        let mut record = obj.borrow_mut();
        record.proto = vm.intl_prototype(data.kind);
        record.set_intl(Some(Rc::new(data)));
    }
    Value::object(obj)
}

fn slot(obj: &Value, kind: &str) -> Option<Rc<IntlData>> {
    obj_as_object(obj)?
        .borrow()
        .intl()
        .filter(|data| data.kind == kind)
        .cloned()
}

fn brand(this: &Value, kind: &str) -> Result<Rc<IntlData>> {
    slot(this, kind).ok_or_else(|| type_error("Incompatible receiver for Intl method"))
}

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or_else(Value::undefined)
}

fn strings(vm: &Interpreter, values: impl IntoIterator<Item = impl Into<JsString>>) -> Value {
    make_array(
        values.into_iter().map(Value::string).collect(),
        vm.array_prototype(),
    )
}

fn object(vm: &Interpreter, fields: &[(&str, Value)]) -> Value {
    let obj = ObjectData::new_handle();
    {
        let mut o = obj.borrow_mut();
        o.proto = vm.object_prototype();
        for (k, v) in fields {
            o.insert_string_property((*k).into(), PropertyDescriptor::data(v.clone()));
        }
    }
    Value::object(obj)
}

fn string(vm: &mut Interpreter, m: &BytecodeGraph<'_>, value: Value) -> Result<String> {
    let p = vm.to_primitive(m, value, crate::interp::ToPrimitiveHint::String)?;
    crate::interp::to_string_of_primitive(&p)
}

fn get(vm: &mut Interpreter, m: &BytecodeGraph<'_>, object: &Value, name: &str) -> Result<Value> {
    if object.is_undefined() {
        return Ok(Value::undefined());
    }
    vm.get_property_value(m, object, &Value::string(name), object)
}

fn option(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    object: &Value,
    name: &str,
    allowed: &[&str],
) -> Result<Option<String>> {
    let value = get(vm, m, object, name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let s = string(vm, m, value)?;
    if allowed.is_empty() || allowed.contains(&s.as_str()) {
        Ok(Some(s))
    } else {
        Err(range_error(&format!("Invalid {name} option for Intl")))
    }
}

pub(crate) fn constructor_name(id: u16) -> Option<&'static str> {
    match id {
        INTL_LOCALE_CTOR => Some("Locale"),
        INTL_DATE_CTOR => Some("DateTimeFormat"),
        INTL_DISPLAY_CTOR => Some("DisplayNames"),
        INTL_DURATION_CTOR => Some("DurationFormat"),
        INTL_RELATIVE_CTOR => Some("RelativeTimeFormat"),
        INTL_NUMBER_CTOR => Some("NumberFormat"),
        INTL_PLURAL_CTOR => Some("PluralRules"),
        INTL_COLLATOR_CTOR => Some("Collator"),
        INTL_LIST_CTOR => Some("ListFormat"),
        INTL_SEGMENTER_CTOR => Some("Segmenter"),
        _ => None,
    }
}

pub(crate) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    args: &[Value],
) -> Result<Value> {
    match id {
        INTL_LOCALE_CTOR => locale::construct(vm, m, args),
        INTL_DATE_CTOR => datetime::construct(vm, m, args),
        INTL_DISPLAY_CTOR => display::construct(vm, m, args),
        INTL_DURATION_CTOR => duration::construct(vm, m, args),
        INTL_RELATIVE_CTOR => relative::construct(vm, m, args),
        INTL_NUMBER_CTOR => number::construct(vm, m, args),
        INTL_PLURAL_CTOR => plural::construct(vm, m, args),
        INTL_COLLATOR_CTOR => collator::construct(vm, m, args),
        INTL_LIST_CTOR => list::construct(vm, m, args),
        INTL_SEGMENTER_CTOR => segmenter::construct(vm, m, args),
        _ => unreachable!(),
    }
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    function: &JsFunction,
    args: &[Value],
) -> Result<Value> {
    match id {
        INTL_CANONICAL_LOCALES => {
            let tags = locale::canonical_list(vm, m, arg(args, 0))?;
            Ok(strings(vm, tags))
        }
        INTL_SUPPORTED_LOCALES => locale::supported_locales(vm, m, args),
        INTL_SUPPORTED_VALUES => {
            let key = string(vm, m, arg(args, 0))?;
            Ok(strings(vm, data::supported(&key)?.split_ascii_whitespace()))
        }
        INTL_LOCALE_CTOR => Err(type_error("Intl.Locale requires new")),
        INTL_DATE_CTOR => {
            let value = datetime::construct(vm, m, args)?;
            chain(vm, m, this, value, "DateTimeFormat")
        }
        INTL_DATE_BOUND => datetime::dispatch(vm, m, id, &bound_receiver(function)?, args),
        INTL_DATE_OPTIONS..=INTL_DATE_RANGE_PARTS => datetime::dispatch(vm, m, id, this, args),
        INTL_DISPLAY_CTOR => Err(type_error("Intl.DisplayNames requires new")),
        INTL_DISPLAY_OPTIONS..=INTL_DISPLAY_OF => display::dispatch(vm, m, id, this, args),
        INTL_DURATION_CTOR => Err(type_error("Intl.DurationFormat requires new")),
        INTL_DURATION_OPTIONS..=INTL_DURATION_PARTS => duration::dispatch(vm, m, id, this, args),
        INTL_RELATIVE_CTOR => Err(type_error("Intl.RelativeTimeFormat requires new")),
        INTL_RELATIVE_OPTIONS..=INTL_RELATIVE_PARTS => relative::dispatch(vm, m, id, this, args),
        INTL_NUMBER_CTOR => {
            let value = number::construct(vm, m, args)?;
            chain(vm, m, this, value, "NumberFormat")
        }
        INTL_NUMBER_BOUND => number::dispatch(vm, m, id, &bound_receiver(function)?, args),
        INTL_NUMBER_OPTIONS..=INTL_NUMBER_LOCAL_BIGINT => number::dispatch(vm, m, id, this, args),
        INTL_PLURAL_CTOR => Err(type_error("Intl.PluralRules requires new")),
        INTL_PLURAL_OPTIONS..=INTL_PLURAL_RANGE => plural::dispatch(vm, m, id, this, args),
        INTL_COLLATOR_CTOR => collator::construct(vm, m, args),
        INTL_COLLATOR_BOUND => collator::dispatch(vm, m, id, &bound_receiver(function)?, args),
        INTL_COLLATOR_OPTIONS..=INTL_COLLATOR_UPPER => collator::dispatch(vm, m, id, this, args),
        INTL_LIST_CTOR => Err(type_error("Intl.ListFormat requires new")),
        INTL_LIST_OPTIONS..=INTL_LIST_PARTS => list::dispatch(vm, m, id, this, args),
        INTL_SEGMENTER_CTOR => Err(type_error("Intl.Segmenter requires new")),
        INTL_SEGMENTER_OPTIONS..=INTL_SEGMENTER_NEXT => segmenter::dispatch(vm, m, id, this, args),
        INTL_LOCALE_BASENAME..=INTL_LOCALE_STRING => locale::dispatch(vm, id, this),
        _ => unreachable!(),
    }
}

/// ECMA-402 accessors cache a native function whose receiver cannot be
/// changed by Function.prototype.call. Both edges are traced by the GC.
fn bound(vm: &Interpreter, this: &Value, native: u16, length: u16) -> Result<Value> {
    let obj = obj_as_object(this).ok_or_else(|| type_error("Expected an Intl instance"))?;
    if let Some(f) = obj.borrow().intl_bound() {
        return Ok(f.clone());
    }
    let value = native_fn_with_length("", native, length);
    if let Some(f) = value.as_function() {
        let mut data = f.object.borrow_mut();
        data.proto = vm.function_prototype();
        data.set_intl_bound(Some(this.clone()));
    }
    obj.borrow_mut().set_intl_bound(Some(value.clone()));
    Ok(value)
}

fn bound_receiver(f: &JsFunction) -> Result<Value> {
    f.object
        .borrow()
        .intl_bound()
        .cloned()
        .ok_or_else(|| type_error("Missing bound Intl object"))
}

fn boolean_option(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    opts: &Value,
    key: &str,
) -> Result<Option<bool>> {
    let v = get(vm, m, opts, key)?;
    Ok((!v.is_undefined()).then(|| v.to_boolean()))
}

fn to_number(vm: &mut Interpreter, m: &BytecodeGraph<'_>, v: Value) -> Result<f64> {
    let primitive = vm.to_primitive(m, v, crate::interp::ToPrimitiveHint::Number)?;
    let n = crate::interp::to_number_of_primitive(&primitive)?;
    Ok(crate::interp::num_f64(&n))
}

fn integer_option(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    value: Value,
    min: i32,
    max: i32,
) -> Result<Option<i32>> {
    if value.is_undefined() {
        return Ok(None);
    }
    let n = to_number(vm, m, value)?;
    if !(min as f64..=max as f64).contains(&n) {
        return Err(range_error("Intl numeric option out of range"));
    }
    Ok(Some(n.floor() as i32))
}

fn resolved(vm: &Interpreter, d: &IntlData, keys: &[&str], extra: Option<(&str, Value)>) -> Value {
    let mut fields = vec![("locale", Value::string(d.locale.as_str()))];
    for &key in keys {
        if let Some((_, value)) = extra.as_ref().filter(|(k, _)| *k == key) {
            fields.push((key, value.clone()));
            continue;
        }
        let v = d.get(key);
        if v.is_empty() {
            continue;
        }
        let value = match key {
            "minimumIntegerDigits"
            | "minimumFractionDigits"
            | "maximumFractionDigits"
            | "minimumSignificantDigits"
            | "maximumSignificantDigits"
            | "roundingIncrement"
            | "fractionalSecondDigits"
            | "fractionalDigits" => Value::integer(v.parse().unwrap()),
            "useGrouping" if v == "false" => Value::boolean(false),
            "hour12" | "numeric" if matches!(v, "false" | "true") => Value::boolean(v == "true"),
            _ => Value::string(v),
        };
        fields.push((key, value));
    }
    object(vm, &fields)
}

/// Normative optional ChainNumberFormat and ChainDateTimeFormat use
/// OrdinaryHasInstance, ignoring a custom Symbol.hasInstance.
fn chain(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    this: &Value,
    value: Value,
    kind: &str,
) -> Result<Value> {
    let proto = vm.intl_prototype(kind).unwrap();
    if !object_proto_is_prototype_of(vm, m, &proto, Some(this))? {
        return Ok(value);
    }
    let descriptor = DescriptorRecord {
        descriptor: PropertyDescriptor::data_with(value, Attribute::read_only()),
        presence: Presence {
            value: true,
            writable: true,
            enumerable: true,
            configurable: true,
            ..Default::default()
        },
    };
    object_define_property_record(vm, m, this.clone(), vm.intl_fallback(), descriptor, false)?;
    Ok(this.clone())
}

fn unwrap_receiver(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    this: &Value,
    kind: &str,
) -> Result<Value> {
    if slot(this, kind).is_some() {
        return Ok(this.clone());
    }
    let proto = vm.intl_prototype(kind).unwrap();
    if object_proto_is_prototype_of(vm, m, &proto, Some(this))? {
        let value = vm.get_property_value(m, this, &vm.intl_fallback(), this)?;
        if slot(&value, kind).is_some() {
            return Ok(value);
        }
    }
    Err(type_error("Invalid Intl receiver"))
}
