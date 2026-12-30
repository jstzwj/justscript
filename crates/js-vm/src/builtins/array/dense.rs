//! Bulk operations on ordinary array elements. Holes require checking the
//! live prototype chain: an inherited setter or a read-only data descriptor
//! may be observable. All guards run before the first change to the vector.
use js_runtime::object::{ObjectData, PropertyDescriptor, SPARSE_DEGRADE_GAP};
use js_runtime::value::{Value, ValueData};
use std::ops::Range;

fn length(data: &ObjectData, writable: bool) -> Option<usize> {
    if !data.dense_for_ic() {
        return None;
    }
    let PropertyDescriptor::Data { value, attr } = data.properties.get("length")? else {
        return None;
    };
    if writable && !attr.writable {
        return None;
    }
    match value.data() {
        ValueData::Integer(i) if *i >= 0 => Some(*i as usize),
        ValueData::Number(n) if f64::from(*n as u32) == *n => Some(*n as usize),
        _ => None,
    }
}

fn can_create(data: &ObjectData, range: Range<usize>) -> bool {
    if data.properties.has_index_in(&range) {
        return false;
    }
    let mut parent = data.proto.clone();
    for _ in 0..8 {
        let Some(value) = parent else { return true };
        if value.is_null() {
            return true;
        }
        let ValueData::Object(o) = value.data() else {
            return false;
        };
        let p = o.borrow();
        if !(p.plain_for_ic() || p.dense_for_ic()) || p.properties.has_index_in(&range) {
            return false;
        }
        if p.elements.as_ref().is_some_and(|a| a.len() > range.start) {
            return false;
        }
        parent = p.proto.clone();
    }
    false
}

// Recheck the current length *after* both relative-index conversions.
// A valueOf can shrink the array or introduce a setter in the filled span.
pub(super) fn fill(array: &Value, range: Range<usize>, value: &Value) -> Option<()> {
    let ValueData::Object(o) = array.data() else {
        return None;
    };
    let data = o.borrow();
    if range.end > length(&data, false)? || range.is_empty() {
        return None;
    }
    let old = data.elements.as_deref().unwrap_or(&[]);
    if range.start.saturating_sub(old.len()) > SPARSE_DEGRADE_GAP {
        return None;
    }
    let covered = old
        .get(range.clone())
        .is_some_and(|s| s.iter().all(|v| !v.is_array_hole()));
    if !covered && !can_create(&data, range.clone()) {
        return None;
    }
    drop(data);
    // Borrow mutably once to include object-valued fills in the GC barrier.
    let mut data = o.borrow_mut();
    let out = data.elements.get_or_insert_with(Vec::new);
    if out.len() < range.start {
        out.resize(range.start, Value::array_hole());
    }
    let split = out.len().min(range.end);
    out[range.start..split].fill(value.clone());
    if split < range.end {
        out.resize(range.end, value.clone());
    }
    Some(())
}

pub(super) fn push(array: &Value, start: usize, values: &[Value]) -> Option<Value> {
    let ValueData::Object(o) = array.data() else {
        return None;
    };
    let new = start.checked_add(values.len())?;
    let result = crate::interp::array_length_value(u32::try_from(new).ok()?);
    let data = o.borrow();
    if length(&data, true)? != start
        || data.elements.as_ref().map_or(0, Vec::len) != start
        || !can_create(&data, start..new)
    {
        return None;
    }
    drop(data);
    let mut data = o.borrow_mut();
    data.elements
        .get_or_insert_with(Vec::new)
        .extend_from_slice(values);
    set_length(&mut data, result.clone());
    Some(result)
}

pub(super) fn pop(array: &Value, start: usize) -> Option<Value> {
    let ValueData::Object(o) = array.data() else {
        return None;
    };
    let data = o.borrow();
    if length(&data, true)? != start {
        return None;
    }
    let dense = data.elements.as_ref()?;
    if dense.len() != start || dense.last()?.is_array_hole() {
        return None;
    }
    drop(data);
    let mut data = o.borrow_mut();
    let value = data.elements.as_mut()?.pop()?;
    set_length(
        &mut data,
        crate::interp::array_length_value((start - 1) as u32),
    );
    Some(value)
}

fn set_length(data: &mut ObjectData, new: Value) {
    let Some(PropertyDescriptor::Data { value, .. }) = data.properties.get_mut("length") else {
        unreachable!("checked writable length")
    };
    *value = new;
}
