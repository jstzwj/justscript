//! JSON text and the per-parse source records used by InternalizeJSONProperty.
//! Both walks use explicit stacks so input nesting does not consume Rust stack.

use super::*;
use rustc_hash::FxHashMap;
use std::ops::Range;

pub fn json_parse(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let input = args.first().cloned().unwrap_or_else(Value::undefined);
    let primitive = interp.to_primitive(module, input, crate::interp::ToPrimitiveHint::String)?;
    let reviver = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let with_source = interp.is_callable_value(&reviver)?;
    let converted;
    let units = match primitive.data() {
        ValueData::String(value) => value.code_units(),
        _ => {
            converted = crate::interp::to_string_of_primitive(&primitive)?
                .encode_utf16()
                .collect::<Vec<_>>();
            &converted
        }
    };
    let (value, records) = parse_text(
        units,
        interp.array_prototype(),
        interp.object_prototype(),
        with_source,
    )
    .map_err(|error| {
        InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string(error)],
            "SyntaxError",
        ))
    })?;
    if !with_source {
        return Ok(NativeResult::Value(value));
    }
    let root = js_runtime::object::ObjectData::new_handle();
    root.borrow_mut().proto = interp.object_prototype();
    root.borrow_mut()
        .insert_string_property(String::new(), PropertyDescriptor::data(value));
    revive(
        interp,
        module,
        Value::object(root),
        "",
        &reviver,
        units,
        &records,
    )
    .map(NativeResult::Value)
}

/// Host JSON modules also call the intrinsic, avoiding an observable lookup
/// of the realm's JSON.parse property.
pub fn parse_json_intrinsic(
    source: &str,
    array_proto: Option<Value>,
    object_proto: Option<Value>,
) -> Result<Value, String> {
    let units = source.encode_utf16().collect::<Vec<_>>();
    parse_text(&units, array_proto, object_proto, false).map(|(value, _)| value)
}

/// Owned version of the source records for callers outside JSON.parse.
/// No GC handles are retained by these records.
pub struct JsonSourceNode {
    units: Vec<u16>,
    records: Vec<Record>,
}

pub fn parse_json_with_source_tree(
    source: &str,
    array_proto: Option<Value>,
    object_proto: Option<Value>,
) -> Result<(Value, Rc<JsonSourceNode>), String> {
    let units = source.encode_utf16().collect::<Vec<_>>();
    let (value, records) = parse_text(&units, array_proto, object_proto, true)?;
    Ok((value, Rc::new(JsonSourceNode { units, records })))
}

pub fn internalize_json_property(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    holder: &Value,
    name: &str,
    reviver: &Value,
    node: &Rc<JsonSourceNode>,
) -> Result<Value, InterpError> {
    revive(
        interp,
        module,
        holder.clone(),
        name,
        reviver,
        &node.units,
        &node.records,
    )
}

// Source validity is SameValue, including signed zero and *object identity*.
// A reviver may replace an entire subtree with lookalike data. Only descend
// through the corresponding records while all ancestors are still originals.
enum Original {
    Null,
    Bool(bool),
    Number(u64),
    Text(Box<[u16]>),
}

impl Original {
    fn scalar(value: &Value) -> Self {
        match value.data() {
            ValueData::String(s) => Self::Text(s.code_units().into()),
            ValueData::Boolean(b) => Self::Bool(*b),
            ValueData::Null => Self::Null,
            ValueData::Integer(n) => Self::Number(f64::from(*n).to_bits()),
            ValueData::Number(n) => Self::Number(n.to_bits()),
            _ => unreachable!("non-scalar JSON token"),
        }
    }

    fn matches(&self, value: &Value) -> bool {
        match (self, value.data()) {
            (Self::Text(text), ValueData::String(s)) => text.as_ref() == s.code_units(),
            (Self::Bool(b), ValueData::Boolean(actual)) => b == actual,
            (Self::Null, ValueData::Null) => true,
            (Self::Number(n), ValueData::Integer(i)) => *n == f64::from(*i).to_bits(),
            (Self::Number(n), ValueData::Number(f)) => *n == f.to_bits(),
            _ => false,
        }
    }
}

enum Record {
    Scalar(Original, Range<usize>),
    Object(usize, FxHashMap<String, usize>),
    Array(usize, Vec<usize>),
}

enum Container {
    Object(JsObject, String, FxHashMap<String, usize>),
    Array(Vec<Value>, Vec<usize>),
}

fn parse_text(
    units: &[u16],
    array_proto: Option<Value>,
    object_proto: Option<Value>,
    with_source: bool,
) -> Result<(Value, Vec<Record>), String> {
    let mut parser = JsonParser { units, pos: 0 };
    let mut records = Vec::new();
    let mut stack = Vec::new();
    'next: loop {
        parser.skip_ws();
        let start = parser.pos;
        let mut value = match parser.peek() {
            Some('{') => {
                parser.pos += 1;
                parser.skip_ws();
                let object = js_runtime::object::ObjectData::new_handle();
                object.borrow_mut().proto = object_proto.clone();
                if !parser.take('}') {
                    stack.push(Container::Object(
                        object,
                        parser.key()?,
                        FxHashMap::default(),
                    ));
                    continue;
                }
                if with_source {
                    records.push(Record::Object(object.addr(), FxHashMap::default()));
                }
                Value::object(object)
            }
            Some('[') => {
                parser.pos += 1;
                parser.skip_ws();
                if !parser.take(']') {
                    stack.push(Container::Array(Vec::new(), Vec::new()));
                    continue;
                }
                finish_array(
                    Vec::new(),
                    Vec::new(),
                    &array_proto,
                    with_source,
                    &mut records,
                )
            }
            _ => {
                let value = parser.scalar()?;
                if with_source {
                    records.push(Record::Scalar(Original::scalar(&value), start..parser.pos));
                }
                value
            }
        };

        // Each completed child is the last record. Repeated keys replace
        // both the value and its source without changing enumeration order.
        loop {
            parser.skip_ws();
            match stack.pop() {
                None => {
                    if parser.pos != units.len() {
                        return Err("unexpected trailing characters".into());
                    }
                    return Ok((value, records));
                }
                Some(Container::Object(object, key, mut children)) => {
                    if with_source {
                        children.insert(key.clone(), records.len() - 1);
                    }
                    object
                        .borrow_mut()
                        .insert_string_property(key, PropertyDescriptor::data(value));
                    if parser.take(',') {
                        parser.skip_ws();
                        stack.push(Container::Object(object, parser.key()?, children));
                        continue 'next;
                    }
                    if !parser.take('}') {
                        return Err("expected ',' or '}'".into());
                    }
                    if with_source {
                        records.push(Record::Object(object.addr(), children));
                    }
                    value = Value::object(object);
                }
                Some(Container::Array(mut items, mut children)) => {
                    items.push(value);
                    if with_source {
                        children.push(records.len() - 1);
                    }
                    if parser.take(',') {
                        stack.push(Container::Array(items, children));
                        continue 'next;
                    }
                    if !parser.take(']') {
                        return Err("expected ',' or ']'".into());
                    }
                    value = finish_array(items, children, &array_proto, with_source, &mut records);
                }
            }
        }
    }
}

fn finish_array(
    items: Vec<Value>,
    children: Vec<usize>,
    array_proto: &Option<Value>,
    with_source: bool,
    records: &mut Vec<Record>,
) -> Value {
    let array = make_array(items, array_proto.clone());
    if with_source {
        records.push(Record::Array(
            obj_as_object(&array).unwrap().addr(),
            children,
        ));
    }
    array
}

/// Cursor over UTF-16. Structural tokens are ASCII. String contents may
/// contain any code unit including unpaired surrogates.
pub struct JsonParser<'a> {
    units: &'a [u16],
    pos: usize,
}

impl JsonParser<'_> {
    fn peek(&self) -> Option<char> {
        char::from_u32(u32::from(*self.units.get(self.pos)?))
    }

    fn take(&mut self, expected: char) -> bool {
        if self.peek() != Some(expected) {
            return false;
        }
        self.pos += 1;
        true
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn key(&mut self) -> Result<String, String> {
        let key = String::from_utf16_lossy(&self.string()?);
        self.skip_ws();
        if !self.take(':') {
            return Err("expected ':'".into());
        }
        Ok(key)
    }

    fn scalar(&mut self) -> Result<Value, String> {
        match self.peek() {
            Some('"') => self
                .string()
                .map(|units| Value::string(JsString::from_code_units(units))),
            Some('t') => self.literal("true", Value::boolean(true)),
            Some('f') => self.literal("false", Value::boolean(false)),
            Some('n') => self.literal("null", Value::null()),
            Some('-' | '0'..='9') => self.number(),
            _ => Err("unexpected token".into()),
        }
    }

    fn literal(&mut self, text: &str, val: Value) -> Result<Value, String> {
        if !text.chars().all(|c| self.take(c)) {
            return Err(format!("expected {text}"));
        }
        Ok(val)
    }

    fn digits(&mut self) -> Result<(), String> {
        let start = self.pos;
        while matches!(self.peek(), Some('0'..='9')) {
            self.pos += 1;
        }
        if start == self.pos {
            return Err("expected a digit".into());
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        self.take('-');
        if !self.take('0') {
            self.digits()?;
        }
        if self.take('.') {
            self.digits()?;
        }
        if self.take('e') || self.take('E') {
            if !self.take('-') {
                self.take('+');
            }
            self.digits()?;
        }
        // All accepted digits and signs are ASCII.
        let text: String = self.units[start..self.pos]
            .iter()
            .map(|&c| char::from(c as u8))
            .collect();
        let number = text.parse::<f64>().map_err(|_| "invalid number")?;
        let integer = number as i32;
        if f64::from(integer).to_bits() == number.to_bits() {
            Ok(Value::integer(integer))
        } else {
            Ok(Value::number(number))
        }
    }

    fn string(&mut self) -> Result<Vec<u16>, String> {
        if !self.take('"') {
            return Err("expected quoted property name".into());
        }
        let mut out = Vec::new();
        let mut start = self.pos;
        loop {
            let unit = *self.units.get(self.pos).ok_or("unterminated string")?;
            self.pos += 1;
            match unit {
                0x00..=0x1f => return Err("unescaped control character in string".into()),
                0x22 => {
                    out.extend_from_slice(&self.units[start..self.pos - 1]);
                    return Ok(out);
                }
                0x5c => {
                    out.extend_from_slice(&self.units[start..self.pos - 1]);
                    let escape = self.peek().ok_or("unterminated escape")?;
                    self.pos += 1;
                    out.push(match escape {
                        'n' => 10,
                        't' => 9,
                        'r' => 13,
                        '"' | '\\' | '/' => escape as u16,
                        'b' => 8,
                        'f' => 12,
                        'u' => {
                            let mut code = 0;
                            for _ in 0..4 {
                                let digit = self
                                    .peek()
                                    .and_then(|c| c.to_digit(16))
                                    .ok_or("bad unicode escape")?;
                                self.pos += 1;
                                code = code * 16 + digit as u16;
                            }
                            code
                        }
                        _ => return Err("bad escape".into()),
                    });
                    start = self.pos;
                }
                _ => {}
            }
        }
    }
}

enum Keys {
    None,
    Array(Range<usize>),
    Object(std::vec::IntoIter<String>),
}

struct Visit<'a> {
    name: String,
    value: Value,
    record: Option<&'a Record>,
    keys: Keys,
}

impl<'a> Visit<'a> {
    fn read(
        interp: &mut Interpreter,
        module: &BytecodeGraph<'_>,
        holder: &Value,
        name: String,
        record: Option<&'a Record>,
    ) -> Result<Self, InterpError> {
        let value =
            interp.get_property_value(module, holder, &Value::string(name.clone()), holder)?;
        let record = record.filter(|record| match record {
            Record::Scalar(original, _) => original.matches(&value),
            Record::Array(id, _) | Record::Object(id, _) => {
                obj_as_object(&value).is_some_and(|o| o.addr() == *id)
            }
        });
        let keys = if !value.is_object() {
            Keys::None
        } else if interp.is_array_value(&value)? {
            let length =
                interp.get_property_value(module, &value, &Value::string("length"), &value)?;
            Keys::Array(0..interp.to_length_value(module, length)?)
        } else {
            // Snapshot EnumerableOwnProperties before visiting any children.
            // Proxy traps may throw here, including on a later key.
            let mut keys = Vec::new();
            for key in interp.own_property_keys(module, &value)? {
                if let PropertyKey::String(name) = &key {
                    if interp
                        .get_own_property(module, &value, &key)?
                        .is_some_and(|d| d.enumerable())
                    {
                        keys.push(name.clone());
                    }
                }
            }
            Keys::Object(keys.into_iter())
        };
        Ok(Self {
            name,
            value,
            record,
            keys,
        })
    }

    fn next_child(&mut self) -> Option<(String, Option<usize>)> {
        match &mut self.keys {
            Keys::None => None,
            Keys::Object(keys) => {
                let key = keys.next()?;
                let index = match self.record {
                    Some(Record::Object(_, map)) => map.get(&key).copied(),
                    _ => None,
                };
                Some((key, index))
            }
            Keys::Array(keys) => {
                let i = keys.next()?;
                let index = match self.record {
                    Some(Record::Array(_, items)) => items.get(i).copied(),
                    _ => None,
                };
                Some((i.to_string(), index))
            }
        }
    }
}

fn revive(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    root: Value,
    name: &str,
    reviver: &Value,
    units: &[u16],
    records: &[Record],
) -> Result<Value, InterpError> {
    let mut stack = Vec::new();
    let mut current = Visit::read(interp, module, &root, name.to_owned(), records.last())?;
    loop {
        if let Some((key, index)) = current.next_child() {
            // A reviver can create cycles or a getter that manufactures an
            // infinite stream of objects. Bound only these newly added paths.
            if index.is_none() && stack.len() >= crate::interp::MAX_FRAMES {
                return Err(InterpError::Throw(range_error_value(
                    "JSON reviver recursion limit",
                )));
            }
            let child = Visit::read(
                interp,
                module,
                &current.value,
                key,
                index.map(|i| &records[i]),
            )?;
            stack.push(current);
            current = child;
            continue;
        }
        let context = js_runtime::object::ObjectData::new_handle();
        context.borrow_mut().proto = interp.object_prototype();
        if let Some(Record::Scalar(_, range)) = current.record {
            let source = JsString::from_code_units(units[range.clone()].to_vec());
            context.borrow_mut().insert_string_property(
                "source".into(),
                PropertyDescriptor::data(Value::string(source)),
            );
        }
        let holder = stack.last().map_or(&root, |parent| &parent.value);
        let key = Value::string(current.name);
        let result = interp.call_value(
            module,
            reviver.clone(),
            vec![key.clone(), current.value, Value::object(context)],
            holder.clone(),
        )?;
        if stack.is_empty() {
            return Ok(result);
        }
        if result.is_undefined() {
            interp.delete_property_value(module, holder, &key)?;
        } else {
            // CreateDataProperty (without OrThrow) ignores a false return,
            // but preserves exceptions and invariants of exotic objects.
            object_define_property_record(
                interp,
                module,
                holder.clone(),
                key,
                DescriptorRecord {
                    descriptor: PropertyDescriptor::data(result),
                    presence: Presence {
                        value: true,
                        writable: true,
                        enumerable: true,
                        configurable: true,
                        ..Presence::default()
                    },
                },
                true,
            )?;
        }
        current = stack.pop().unwrap();
    }
}
