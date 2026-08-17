//! Map/Set/WeakMap/WeakSet/WeakRef/FinalizationRegistry（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


pub fn collection_object(class: &'static str) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = class;
        data.collection = Some(match class {
            "Map" => CollectionData::Map(Vec::new()),
            "Set" => CollectionData::Set(Vec::new()),
            "WeakMap" => CollectionData::WeakMap(Vec::new()),
            "WeakSet" => CollectionData::WeakSet(Vec::new()),
            _ => unreachable!("unknown collection class"),
        });
    }
    // 弱集合进入 GC 弱容器登记表(弱处理阶段只扫这张表)。
    if matches!(class, "WeakMap" | "WeakSet") {
        js_runtime::gc::heap::register_weak_container(object.header_ptr());
    }
    Value::object(object)
}

pub fn set_property_or_throw(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    key: &Value,
    value: Value,
) -> Result<(), InterpError> {
    if interp.set_property_value(module, object, key, value, object)? {
        Ok(())
    } else {
        Err(InterpError::Throw(type_error_value(
            "Array.prototype.splice could not set a property",
        )))
    }
}

/// `Map.prototype.getOrInsert(key, value)` (ES2025 §24.1.3.10): the existing
/// value for `key` or the inserted `value`.
pub fn map_get_or_insert(
    this: &Value,
    args: Vec<Value>,
    _computed: bool,
) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = canonical_collection_key(args.first().cloned().unwrap_or_else(Value::undefined));
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::Map(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter_mut()
        .filter_map(Option::as_mut)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        return Ok(NativeResult::Value(existing.clone()));
    }
    entries.push(Some((key, value.clone())));
    Ok(NativeResult::Value(value))
}

/// `Map.prototype.getOrInsertComputed(key, callbackfn)` (ES2025 §24.1.3.11):
/// like `getOrInsert` with the value produced by `callbackfn(key)`.
pub fn map_get_or_insert_computed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let callback = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "callbackfn is not callable",
        )));
    }
    let key = canonical_collection_key(args.first().cloned().unwrap_or_else(Value::undefined));
    // Drop the borrow before the user callback runs.
    let existing = {
        let data = object.borrow();
        let Some(CollectionData::Map(entries)) = data.collection.as_ref() else {
            unreachable!()
        };
        entries
            .iter()
            .filter_map(Option::as_ref)
            .find(|(existing, _)| same_value_zero(existing, &key))
            .map(|(_, value)| value.clone())
    };
    if let Some(value) = existing {
        return Ok(NativeResult::Value(value));
    }
    let value = interp.call_value(module, callback, vec![key.clone()], Value::undefined())?;
    let mut data = object.borrow_mut();
    let Some(CollectionData::Map(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter_mut()
        .filter_map(Option::as_mut)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        return Ok(NativeResult::Value(existing.clone()));
    }
    entries.push(Some((key, value.clone())));
    Ok(NativeResult::Value(value))
}

/// `Map.groupBy` / `Object.groupBy` (ES2025): group iterable values by the
/// property key returned from `callbackfn(value, index)`. `as_map` selects
/// the null-prototype Map (insertion-ordered groups) or the null-prototype
/// Object result.
pub fn group_by(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    as_map: bool,
) -> Result<NativeResult, InterpError> {
    let callback = args
        .get(1)
        .cloned()
        .unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "callbackfn is not callable",
        )));
    }
    let items = args
        .first()
        .cloned()
        .unwrap_or_else(Value::undefined);
    let iterator = crate::interp::iterator_record_value(get_sync_iterator(
        interp, module, items,
    )?);
    // `Object.groupBy` accumulates in a plain map first and materializes the
    // null-prototype object at the end (property insertion order preserved).
    let mut groups: Vec<(Value, Vec<Value>)> = Vec::new();
    let mut index = 0usize;
    loop {
        let step = match interp.iterator_step(module, &iterator) {
            Ok(Some(result)) => result,
            Ok(None) => break,
            Err(error) => {
                interp.iterator_close_on_abrupt(module, &iterator);
                return Err(error);
            }
        };
        let value = match interp.iterator_value(module, &step) {
            Ok(value) => value,
            Err(error) => {
                interp.iterator_close_on_abrupt(module, &iterator);
                return Err(error);
            }
        };
        let key = interp.call_value(
            module,
            callback.clone(),
            vec![value.clone(), Value::number(index as f64)],
            Value::undefined(),
        )?;
        // Object.groupBy keys are ToPropertyKey'd; Map.groupBy keeps the raw
        // key with only -0 canonicalized to +0 (1 and '1' stay distinct).
        // ToPropertyKey 的规范产物是 String/Symbol —— Integer 直通形态
        // (`a[i]` 下标优化)在此规范化为十进制字符串,保证 SameValueZero
        // 分组判等与键插入一致(1 与 '1' 归同组)。
        let key = if as_map {
            canonical_collection_key(key)
        } else {
            let key = interp.to_property_key_value(module, key)?;
            match key.data() {
                ValueData::Integer(i) => Value::string(i.to_string()),
                _ => key,
            }
        };
        match groups
            .iter_mut()
            .find(|(existing, _)| same_value_zero(existing, &key))
        {
            Some((_, list)) => list.push(value),
            None => groups.push((key, vec![value])),
        }
        index += 1;
    }
    let _ = this;
    if as_map {
        // A Map of key → Array linked to the realm's %MapPrototype% (spec:
        // OrdinaryCreateFromConstructor(%Map%, ...)).
        let handle = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = handle.borrow_mut();
            data.class = "Map";
            if let Some(proto) = interp.map_prototype() {
                data.proto = Some(proto);
            }
            data.collection = Some(CollectionData::Map(
                groups
                    .into_iter()
                    .map(|(key, list)| {
                        Some((
                            key,
                            make_array(list, interp.array_prototype()),
                        ))
                    })
                    .collect(),
            ));
        }
        Ok(NativeResult::Value(Value::object(handle)))
    } else {
        let handle = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = handle.borrow_mut();
            // OrdinaryObjectCreate(null): mark the explicit null prototype so
            // inherited Object.prototype members do NOT resolve (§20.4.1.9).
            data.explicit_null_prototype = true;
            for (key, list) in groups {
                let array = make_array(list, interp.array_prototype());
                match &key.data() {
                    ValueData::String(name) => {
                        data.insert_string_property(
                            name.to_string(),
                            PropertyDescriptor::data(array),
                        );
                    }
                    ValueData::Symbol(symbol) => {
                        data.insert_symbol_property(
                            symbol.id,
                            PropertyDescriptor::data(array),
                        );
                    }
                    // ToPropertyKey 的 Integer 直通形态:属性键的最终
                    // 形态是十进制字符串。
                    ValueData::Integer(i) => {
                        data.insert_string_property(
                            i.to_string(),
                            PropertyDescriptor::data(array),
                        );
                    }
                    _ => unreachable!("ToPropertyKey produced a non-key"),
                }
            }
        }
        Ok(NativeResult::Value(Value::object(handle)))
    }
}

/// A resolved Set Record from the ES2025 set-methods `GetSetRecord`.
pub struct SetRecord {
    object: Value,
    size: f64,
    has: Value,
    keys: Value,
}

pub fn get_set_record(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    other: &Value,
) -> Result<SetRecord, InterpError> {
    if obj_as_object(other).is_none() {
        return Err(InterpError::Throw(type_error_value(
            "Set operation argument is not an object",
        )));
    }
    let raw_size = interp.get_property_value(module, other, &Value::string("size"), other)?;
    let primitive =
        interp.to_primitive(module, raw_size, crate::interp::ToPrimitiveHint::Number)?;
    let num_size = match crate::interp::to_number_of_primitive(&primitive)?.data() {
        ValueData::Integer(i) => *i as f64,
        ValueData::Number(n) => *n,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    if num_size.is_nan() {
        return Err(InterpError::Throw(type_error_value(
            "Set-like argument size is NaN",
        )));
    }
    let int_size = num_size.trunc();
    if int_size < 0.0 {
        return Err(InterpError::Throw(range_error_value(
            "Set-like argument size is negative",
        )));
    }
    let has = interp.get_property_value(module, other, &Value::string("has"), other)?;
    if !interp.is_callable_value(&has)? {
        return Err(InterpError::Throw(type_error_value(
            "Set-like argument has-method is not callable",
        )));
    }
    let keys = interp.get_property_value(module, other, &Value::string("keys"), other)?;
    if !interp.is_callable_value(&keys)? {
        return Err(InterpError::Throw(type_error_value(
            "Set-like argument keys-method is not callable",
        )));
    }
    Ok(SetRecord {
        object: other.clone(),
        size: int_size,
        has,
        keys,
    })
}

/// Snapshot a Set's [[SetData]] as the spec List of optional values.
pub fn set_data_entries(object: &JsObject) -> Vec<Option<Value>> {
    match &object.borrow().collection {
        Some(CollectionData::Set(entries)) => entries.clone(),
        _ => Vec::new(),
    }
}

pub fn set_data_has(entries: &[Option<Value>], value: &Value) -> bool {
    entries
        .iter()
        .filter_map(Option::as_ref)
        .any(|existing| same_value_zero(existing, value))
}

pub fn set_data_index(entries: &[Option<Value>], value: &Value) -> Option<usize> {
    entries
        .iter()
        .position(|slot| {
            slot.as_ref()
                .is_some_and(|existing| same_value_zero(existing, value))
        })
}

/// Materialize a fresh `%Set%` instance from a [[SetData]] list.
pub fn make_set_from_entries(
    entries: Vec<Option<Value>>,
    interp: &Interpreter,
) -> Value {
    let handle = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = handle.borrow_mut();
        data.class = "Set";
        data.collection = Some(CollectionData::Set(entries));
    }
    if let Some(proto) = interp.set_prototype() {
        handle.borrow_mut().proto = Some(proto);
    }
    Value::object(handle)
}

pub fn canonical_set_value(value: &Value) -> Value {
    // -0 normalizes to +0 on insertion (Set.prototype.add step 4).
    match value.data() {
        ValueData::Integer(n) if *n == 0 => Value::integer(0),
        ValueData::Number(n) if *n == 0.0 && n.is_sign_negative() => Value::number(0.0),
        _ => value.clone(),
    }
}

#[derive(Clone, Copy)]
pub enum SetOp {
    Union,
    Intersection,
    Difference,
    SymmetricDifference,
    IsDisjointFrom,
    IsSubsetOf,
    IsSupersetOf,
}

/// The seven ES2025 `Set.prototype` set operations, following the
/// proposal's algorithms (size-based strategy choice, observable `has`/`keys`
/// call order, no @@species — results are plain `OrdinaryObjectCreate(%Set
/// .prototype%)` instances).
pub fn set_operation(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    op: SetOp,
) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    // `Set.prototype` itself carries a collection slot in this engine, but
    // the spec's methods must reject it as a receiver (no [[SetData]]).
    if let Some(proto) = interp.set_prototype() {
        if value_eq_strict(this, &proto) {
            return Err(InterpError::Throw(type_error_value(
                "Method Set.prototype.<op> called on incompatible receiver",
            )));
        }
    }
    let other = args
        .first()
        .cloned()
        .unwrap_or_else(Value::undefined);
    let other_rec = get_set_record(interp, module, &other)?;
    // The [[SetData]] snapshot is taken AFTER GetSetRecord: observing the
    // argument's `size`/`has`/`keys` accessors may mutate `this`, and those
    // mutations ARE part of the copied data (test262 set-like-class-mutation).
    let this_entries = set_data_entries(&object);
    let this_size = this_entries.iter().filter(|slot| slot.is_some()).count();
    let other_has = |interp: &mut Interpreter, value: &Value| -> Result<bool, InterpError> {
        let result = interp.call_value(
            module,
            other_rec.has.clone(),
            vec![value.clone()],
            other_rec.object.clone(),
        )?;
        Ok(is_truthy(&result))
    };
    // Step-wise iteration over the other record's keys (call counts are
    // observable). The iterator is created lazily on the first pull and kept
    // in a cell so the closers can reach it without fighting the borrowck.
    let other_iter: RefCell<Option<Value>> = RefCell::new(None);
    let mut next_other =
        |interp: &mut Interpreter| -> Result<Option<Value>, InterpError> {
            let record = {
                let mut slot = other_iter.borrow_mut();
                if slot.is_none() {
                    let record = get_iterator_from_method(
                        interp,
                        module,
                        other_rec.object.clone(),
                        other_rec.keys.clone(),
                    )?;
                    *slot = Some(crate::interp::iterator_record_value(record));
                }
                slot.clone().expect("iterator initialized")
            };
            match interp.iterator_step(module, &record) {
                Ok(Some(result)) => {
                    Ok(Some(interp.iterator_value(module, &result)?))
                }
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            }
        };
    let close_other = |interp: &mut Interpreter| {
        if let Some(record) = other_iter.borrow().clone() {
            interp.iterator_close_on_abrupt(module, &record);
        }
    };

    let result = match op {
        SetOp::Union => {
            let mut result_entries = this_entries.clone();
            while let Some(value) = next_other(interp)? {
                let value = canonical_set_value(&value);
                if !set_data_has(&result_entries, &value) {
                    result_entries.push(Some(value));
                }
            }
            make_set_from_entries(result_entries, interp)
        }
        SetOp::Intersection => {
            let mut result_entries: Vec<Option<Value>> = Vec::new();
            if (this_size as f64) <= other_rec.size {
                let mut index = 0;
                while index < this_entries.len() {
                    if let Some(e) = this_entries[index].clone() {
                        if other_has(interp, &e)? {
                            if !set_data_has(&result_entries, &e) {
                                result_entries.push(Some(e));
                            }
                        }
                    }
                    index += 1;
                }
            } else {
                while let Some(value) = next_other(interp)? {
                    let value = canonical_set_value(&value);
                    let already = set_data_has(&result_entries, &value);
                    let in_this = set_data_has(&this_entries, &value);
                    if !already && in_this {
                        result_entries.push(Some(value));
                    }
                }
            }
            make_set_from_entries(result_entries, interp)
        }
        SetOp::Difference => {
            let mut result_entries = this_entries.clone();
            if (this_size as f64) <= other_rec.size {
                let mut index = 0;
                while index < result_entries.len() {
                    if let Some(e) = result_entries[index].clone() {
                        if other_has(interp, &e)? {
                            result_entries[index] = None;
                        }
                    }
                    index += 1;
                }
            } else {
                while let Some(value) = next_other(interp)? {
                    let value = canonical_set_value(&value);
                    if let Some(index) = set_data_index(&result_entries, &value) {
                        result_entries[index] = None;
                    }
                }
            }
            make_set_from_entries(result_entries, interp)
        }
        SetOp::SymmetricDifference => {
            // §24.2.3.9: start from a copy of this, then for each other-key —
            //   SetDataHas(O.[[SetData]] **live**, e)? → remove e from the
            //   RESULT (if present)  [a deleted-from-this key is NOT removed,
            //   even though the copy still holds it]
            //   else → append e to the RESULT **tail** (if not already there)
            // Both sides are keyed on different sets by design (test262
            // set-like-class-mutation + set-like-class-order pin each).
            let mut result_entries = this_entries.clone();
            while let Some(value) = next_other(interp)? {
                let value = canonical_set_value(&value);
                let in_this_live = set_data_has(&set_data_entries(&object), &value);
                if in_this_live {
                    if let Some(index) = set_data_index(&result_entries, &value) {
                        result_entries[index] = None;
                    }
                } else if !set_data_has(&result_entries, &value) {
                    result_entries.push(Some(value));
                }
            }
            make_set_from_entries(result_entries, interp)
        }
        SetOp::IsDisjointFrom => {
            let mut disjoint = true;
            if (this_size as f64) <= other_rec.size {
                // Iterate THIS live (§24.2.3.4): a `has` getter that mutates
                // this must not be asked about entries deleted before the
                // cursor reaches them (a snapshot would ask about ghosts).
                let mut cursor = 0usize;
                loop {
                    let entries = set_data_entries(&object);
                    while cursor < entries.len() && entries[cursor].is_none() {
                        cursor += 1;
                    }
                    if cursor >= entries.len() {
                        break;
                    }
                    let e = entries[cursor].clone().expect("non-empty slot");
                    cursor += 1;
                    if other_has(interp, &e)? {
                        disjoint = false;
                        break;
                    }
                }
            } else {
                while let Some(value) = next_other(interp)? {
                    if set_data_has(&this_entries, &value) {
                        close_other(interp);
                        disjoint = false;
                        break;
                    }
                }
            }
            Value::boolean(disjoint)
        }
        SetOp::IsSubsetOf => {
            if (this_size as f64) > other_rec.size {
                Value::boolean(false)
            } else {
                // Live cursor over THIS (§24.2.3.7): deleted entries are never
                // presented to the other's `has`.
                let mut subset = true;
                let mut cursor = 0usize;
                loop {
                    let entries = set_data_entries(&object);
                    while cursor < entries.len() && entries[cursor].is_none() {
                        cursor += 1;
                    }
                    if cursor >= entries.len() {
                        break;
                    }
                    let e = entries[cursor].clone().expect("non-empty slot");
                    cursor += 1;
                    if !other_has(interp, &e)? {
                        subset = false;
                        break;
                    }
                }
                Value::boolean(subset)
            }
        }
        SetOp::IsSupersetOf => {
            if (this_size as f64) < other_rec.size {
                Value::boolean(false)
            } else {
                let mut superset = true;
                while let Some(value) = next_other(interp)? {
                    if !set_data_has(&this_entries, &value) {
                        close_other(interp);
                        superset = false;
                        break;
                    }
                }
                Value::boolean(superset)
            }
        }
    };
    Ok(NativeResult::Value(result))
}

pub fn collection_receiver(this: &Value, map: bool) -> Result<JsObject, InterpError> {
    let object = crate::interp::obj_as_object(this)
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error_value("incompatible collection receiver")))?;
    let valid = matches!(
        (&object.borrow().collection, map),
        (Some(CollectionData::Map(_)), true) | (Some(CollectionData::Set(_)), false)
    );
    if valid {
        Ok(object)
    } else {
        Err(InterpError::Throw(type_error_value(
            "incompatible collection receiver",
        )))
    }
}

pub fn same_value_zero(left: &Value, right: &Value) -> bool {
    let number = |value: &Value| match value.data() {
        ValueData::Integer(value) => Some(*value as f64),
        ValueData::Number(value) => Some(*value),
        _ => None,
    };
    match (number(left), number(right)) {
        (Some(left), Some(right)) => left == right || (left.is_nan() && right.is_nan()),
        (None, None) => crate::interp::eq_strict(left.clone(), right.clone()),
        _ => false,
    }
}

pub fn canonical_collection_key(value: Value) -> Value {
    match value.data() {
        ValueData::Number(number) if *number == 0.0 => Value::integer(0),
        _ => value,
    }
}

pub fn is_weak_key(interp: &Interpreter, value: &Value) -> bool {
    value.is_object()
        || matches!(value.data(), ValueData::Symbol(symbol) if !interp.is_registered_symbol(symbol.id))
}

pub fn weak_collection_receiver(this: &Value, map: bool) -> Result<JsObject, InterpError> {
    let object = crate::interp::obj_as_object(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value("incompatible weak collection receiver"))
    })?;
    let valid = matches!(
        (&object.borrow().collection, map),
        (Some(CollectionData::WeakMap(_)), true) | (Some(CollectionData::WeakSet(_)), false)
    );
    if valid {
        Ok(object)
    } else {
        Err(InterpError::Throw(type_error_value(
            "incompatible weak collection receiver",
        )))
    }
}

pub fn weak_map_set(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Err(InterpError::Throw(type_error_value(
            "WeakMap key must be an object or symbol",
        )));
    }
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter_mut()
        .filter_map(Option::as_mut)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        *existing = value;
    } else {
        entries.push(Some((key, value)));
    }
    Ok(NativeResult::Value(this.clone()))
}

pub fn weak_map_get(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let data = object.borrow();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(
        entries
            .iter()
            .filter_map(Option::as_ref)
            .find(|(existing, _)| same_value_zero(existing, &key))
            .map(|(_, value)| value.clone())
            .unwrap_or_else(Value::undefined),
    ))
}

pub fn weak_map_has(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let data = object.borrow();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(Value::boolean(entries.iter().any(
        |entry| {
            entry
                .as_ref()
                .is_some_and(|(existing, _)| same_value_zero(existing, &key))
        },
    ))))
}

pub fn weak_map_delete(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry
            .as_ref()
            .is_some_and(|(existing, _)| same_value_zero(existing, &key))
    }) {
        *entry = None;
        Ok(NativeResult::Value(Value::boolean(true)))
    } else {
        Ok(NativeResult::Value(Value::boolean(false)))
    }
}

pub fn weak_map_get_or_insert(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Err(InterpError::Throw(type_error_value(
            "WeakMap key cannot be held weakly",
        )));
    }
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter()
        .filter_map(Option::as_ref)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        return Ok(NativeResult::Value(existing.clone()));
    }
    entries.push(Some((key, value.clone())));
    Ok(NativeResult::Value(value))
}

pub fn weak_map_get_or_insert_computed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Err(InterpError::Throw(type_error_value(
            "WeakMap key cannot be held weakly",
        )));
    }
    let callback = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if !callback.is_function() {
        return Err(InterpError::Throw(type_error_value(
            "WeakMap getOrInsertComputed callback must be callable",
        )));
    }

    {
        let data = object.borrow();
        let Some(CollectionData::WeakMap(entries)) = data.collection.as_ref() else {
            unreachable!()
        };
        if let Some((_, existing)) = entries
            .iter()
            .filter_map(Option::as_ref)
            .find(|(existing, _)| same_value_zero(existing, &key))
        {
            return Ok(NativeResult::Value(existing.clone()));
        }
    }

    // No collection borrow may cross this user-code call. If the callback
    // mutates the same key, the returned value replaces that mutation below.
    let value = interp.call_value(module, callback, vec![key.clone()], Value::undefined())?;
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter_mut()
        .filter_map(Option::as_mut)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        *existing = value.clone();
    } else {
        entries.push(Some((key, value.clone())));
    }
    Ok(NativeResult::Value(value))
}

pub fn weak_set_add(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &value) {
        return Err(InterpError::Throw(type_error_value(
            "WeakSet value must be an object or symbol",
        )));
    }
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakSet(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if !entries
        .iter()
        .filter_map(Option::as_ref)
        .any(|existing| same_value_zero(existing, &value))
    {
        entries.push(Some(value));
    }
    Ok(NativeResult::Value(this.clone()))
}

pub fn weak_set_has(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &value) {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let data = object.borrow();
    let Some(CollectionData::WeakSet(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(Value::boolean(
        entries
            .iter()
            .filter_map(Option::as_ref)
            .any(|existing| same_value_zero(existing, &value)),
    )))
}

pub fn weak_set_delete(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &value) {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakSet(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry
            .as_ref()
            .is_some_and(|existing| same_value_zero(existing, &value))
    }) {
        *entry = None;
        Ok(NativeResult::Value(Value::boolean(true)))
    } else {
        Ok(NativeResult::Value(Value::boolean(false)))
    }
}

pub fn map_set(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = canonical_collection_key(args.first().cloned().unwrap_or_else(Value::undefined));
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::Map(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter_mut()
        .filter_map(Option::as_mut)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        *existing = value;
    } else {
        entries.push(Some((key, value)));
    }
    Ok(NativeResult::Value(this.clone()))
}

pub fn map_get(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let data = object.borrow();
    let Some(CollectionData::Map(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    let value = entries
        .iter()
        .filter_map(Option::as_ref)
        .find(|(existing, _)| same_value_zero(existing, &key))
        .map(|(_, value)| value.clone())
        .unwrap_or_else(Value::undefined);
    Ok(NativeResult::Value(value))
}

pub fn map_has(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let data = object.borrow();
    let Some(CollectionData::Map(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(Value::boolean(entries.iter().any(
        |entry| {
            entry
                .as_ref()
                .is_some_and(|(existing, _)| same_value_zero(existing, &key))
        },
    ))))
}

pub fn map_delete(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::Map(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry
            .as_ref()
            .is_some_and(|(existing, _)| same_value_zero(existing, &key))
    }) {
        *entry = None;
        Ok(NativeResult::Value(Value::boolean(true)))
    } else {
        Ok(NativeResult::Value(Value::boolean(false)))
    }
}

pub fn map_clear(this: &Value) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let mut data = object.borrow_mut();
    let Some(CollectionData::Map(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    entries.iter_mut().for_each(|entry| *entry = None);
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn set_add(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    let value = canonical_collection_key(args.first().cloned().unwrap_or_else(Value::undefined));
    let mut data = object.borrow_mut();
    let Some(CollectionData::Set(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if !entries
        .iter()
        .filter_map(Option::as_ref)
        .any(|existing| same_value_zero(existing, &value))
    {
        entries.push(Some(value));
    }
    Ok(NativeResult::Value(this.clone()))
}

pub fn set_has(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let data = object.borrow();
    let Some(CollectionData::Set(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(Value::boolean(
        entries
            .iter()
            .filter_map(Option::as_ref)
            .any(|existing| same_value_zero(existing, &value)),
    )))
}

pub fn set_delete(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::Set(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry
            .as_ref()
            .is_some_and(|existing| same_value_zero(existing, &value))
    }) {
        *entry = None;
        Ok(NativeResult::Value(Value::boolean(true)))
    } else {
        Ok(NativeResult::Value(Value::boolean(false)))
    }
}

pub fn set_clear(this: &Value) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    let mut data = object.borrow_mut();
    let Some(CollectionData::Set(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    entries.iter_mut().for_each(|entry| *entry = None);
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn collection_size(this: &Value, map: bool) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, map)?;
    let data = object.borrow();
    let size = match data.collection.as_ref() {
        Some(CollectionData::Map(entries)) => entries.iter().flatten().count(),
        Some(CollectionData::Set(entries)) => entries.iter().flatten().count(),
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(Value::number(size as f64)))
}

pub fn collection_iterator(
    interp: &Interpreter,
    this: &Value,
    map: bool,
    kind: CollectionIteratorKind,
) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, map)?;
    let source = if map {
        IteratorSource::Map(object)
    } else {
        IteratorSource::Set(object)
    };
    let proto = interp.collection_iterator_prototype(map);
    Ok(NativeResult::Value(make_collection_iterator(
        source,
        kind,
        proto,
        if map { "Map Iterator" } else { "Set Iterator" },
    )))
}

pub fn collection_for_each(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    map: bool,
) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, map)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !callback.is_function() {
        return Err(InterpError::Throw(type_error_value(
            "collection forEach callback is not callable",
        )));
    }
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let receiver = this.clone();
    let mut index = 0;
    loop {
        let entry = {
            let data = object.borrow();
            match data.collection.as_ref() {
                Some(CollectionData::Map(entries)) if map => {
                    if index >= entries.len() {
                        None
                    } else {
                        let value = entries[index].clone().map(|(key, value)| (value, key));
                        index += 1;
                        Some(value)
                    }
                }
                Some(CollectionData::Set(entries)) if !map => {
                    if index >= entries.len() {
                        None
                    } else {
                        let value = entries[index].clone().map(|value| (value.clone(), value));
                        index += 1;
                        Some(value)
                    }
                }
                _ => unreachable!(),
            }
        };
        let Some(entry) = entry else { break };
        let Some((value, key)) = entry else { continue };
        interp.call_value(
            module,
            callback.clone(),
            vec![value, key, receiver.clone()],
            this_arg.clone(),
        )?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn can_be_held_weakly(interp: &Interpreter, value: &Value) -> bool {
    value.is_object()
        || matches!(value.data(), ValueData::Symbol(symbol) if !interp.is_registered_symbol(symbol.id))
}

pub fn weak_ref_create(target: Value, prototype: Option<Value>) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "WeakRef";
        data.proto = prototype;
        data.weak_ref_brand = true;
        data.weak_ref_target = Some(target);
    }
    js_runtime::gc::heap::register_weak_container(object.header_ptr());
    Value::object(object)
}

pub fn weak_ref_deref(this: &Value) -> Result<Value, InterpError> {
    // Brand 检查靠独立 brand 位(`class` 不行 —— %WeakRefPrototype% 自身
    // 也带 class "WeakRef")。
    let object = obj_as_object_value(this)
        .filter(|o| o.borrow().weak_ref_brand)
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "WeakRef.prototype.deref receiver has no [[WeakRefTarget]]",
            ))
        })?;
    // [[Target]] 被回收(GC 清空)后 deref 返回 undefined(ECMA-262 20.27.3.3)。
    let target = object.borrow().weak_ref_target.clone();
    Ok(target.unwrap_or_else(Value::undefined))
}

pub fn finalization_registry_create(
    cleanup_callback: Value,
    prototype: Option<Value>,
) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "FinalizationRegistry";
        data.proto = prototype;
        data.finalization_registry = Some(js_runtime::object::FinalizationRegistryData {
            cleanup_callback,
            registrations: Vec::new(),
        });
    }
    js_runtime::gc::heap::register_weak_container(object.header_ptr());
    Value::object(object)
}

pub fn finalization_registry_object(this: &Value) -> Result<JsObject, InterpError> {
    let object = obj_as_object_value(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "FinalizationRegistry method receiver is not an object",
        ))
    })?;
    if object.borrow().finalization_registry.is_none() {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry method receiver has no [[Cells]]",
        )));
    }
    Ok(object)
}

pub fn finalization_registry_register(
    interp: &Interpreter,
    this: &Value,
    args: &[Value],
) -> Result<Value, InterpError> {
    let object = finalization_registry_object(this)?;
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if !can_be_held_weakly(interp, &target) {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry target cannot be held weakly",
        )));
    }
    let held_value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if crate::interp::same_value_runtime(&target, &held_value) {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry target and held value must differ",
        )));
    }
    let unregister_token = args.get(2).filter(|value| !value.is_undefined()).cloned();
    if unregister_token
        .as_ref()
        .is_some_and(|token| !can_be_held_weakly(interp, token))
    {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry unregister token cannot be held weakly",
        )));
    }
    object
        .borrow_mut()
        .finalization_registry
        .as_mut()
        .expect("brand checked above")
        .registrations
        .push(js_runtime::object::FinalizationRegistration {
            target,
            held_value,
            unregister_token,
        });
    Ok(Value::undefined())
}

pub fn finalization_registry_unregister(
    interp: &Interpreter,
    this: &Value,
    args: &[Value],
) -> Result<Value, InterpError> {
    let object = finalization_registry_object(this)?;
    let token = args.first().cloned().unwrap_or_else(Value::undefined);
    if !can_be_held_weakly(interp, &token) {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry unregister token cannot be held weakly",
        )));
    }
    let mut data = object.borrow_mut();
    let registrations = &mut data
        .finalization_registry
        .as_mut()
        .expect("brand checked above")
        .registrations;
    let old_len = registrations.len();
    registrations.retain(|registration| {
        !registration
            .unregister_token
            .as_ref()
            .is_some_and(|candidate| crate::interp::same_value_runtime(candidate, &token))
    });
    Ok(Value::boolean(registrations.len() != old_len))
}

pub fn set_regexp_last_index(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    value: Value,
) -> Result<(), InterpError> {
    if interp.set_property_value(module, this, &Value::string("lastIndex"), value, this)? {
        Ok(())
    } else {
        Err(InterpError::Throw(type_error_value(
            "cannot assign to RegExp lastIndex",
        )))
    }
}

pub fn make_collection_iterator(
    source: IteratorSource,
    kind: CollectionIteratorKind,
    proto: Option<Value>,
    class: &'static str,
) -> Value {
    let handle = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = handle.borrow_mut();
        b.class = class;
        b.proto = proto;
        b.iterator = Some(IteratorData {
            source: Some(source),
            next_index: 0,
            kind,
        });
    }
    Value::object(handle)
}


pub fn wire_weak_ref_constructor(realm: &mut js_runtime::Realm) {
    let Some(constructor) = realm.globals.get("WeakRef").cloned() else {
        return;
    };
    let prototype = js_runtime::object::ObjectData::new_handle();
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    {
        let mut data = prototype.borrow_mut();
        data.class = "WeakRef";
        data.proto = realm.object_proto.clone().map(Value::object);
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: method_attr,
            },
        );
        data.insert_string_property(
            "deref".into(),
            PropertyDescriptor::Data {
                value: native_fn_with_length("deref", id::WEAK_REF_DEREF, 0),
                attr: method_attr,
            },
        );
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("WeakRef"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    if let Some(function) = constructor.as_function() {
        function.object.borrow_mut().insert_string_property(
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
    }
    realm.weak_ref_proto = Some(prototype);
}

pub fn wire_finalization_registry_constructor(realm: &mut js_runtime::Realm) {
    let Some(constructor) = realm.globals.get("FinalizationRegistry").cloned() else {
        return;
    };
    let prototype = js_runtime::object::ObjectData::new_handle();
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    {
        let mut data = prototype.borrow_mut();
        data.class = "FinalizationRegistry";
        data.proto = realm.object_proto.clone().map(Value::object);
        for (name, value) in [
            ("constructor", constructor.clone()),
            (
                "register",
                native_fn_with_length("register", id::FINALIZATION_REGISTRY_REGISTER, 2),
            ),
            (
                "unregister",
                native_fn_with_length("unregister", id::FINALIZATION_REGISTRY_UNREGISTER, 1),
            ),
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
                value: Value::string("FinalizationRegistry"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    if let Some(function) = constructor.as_function() {
        function.object.borrow_mut().insert_string_property(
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
    }
    realm.finalization_registry_proto = Some(prototype);
}
