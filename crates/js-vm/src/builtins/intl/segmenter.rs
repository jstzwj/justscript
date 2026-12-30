//! ECMA-402 Segmenter, Segments, and Segment Iterator objects.
use super::*;
use icu_segmenter::{GraphemeClusterSegmenter, SentenceSegmenter, WordSegmenter};
use js_runtime::object::SegmentData;

const SEGMENTS: &str = "Segments";
const ITERATOR: &str = "Segment Iterator";

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "Segmenter",
        INTL_SEGMENTER_CTOR,
        0,
        &[
            ("resolvedOptions", INTL_SEGMENTER_OPTIONS, 0),
            ("segment", INTL_SEGMENTER_SEGMENT, 1),
        ],
        &[],
    );
    let segments = ObjectData::new_handle();
    segments.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    method(
        realm,
        &segments,
        ("containing", INTL_SEGMENTER_CONTAINING, 1),
    );
    segments.borrow_mut().insert_symbol_property(
        JsSymbol::iterator().id,
        PropertyDescriptor::data_with(
            native_method(realm, "[Symbol.iterator]", INTL_SEGMENTER_ITERATOR, 0),
            METHOD,
        ),
    );
    realm.intl_prototypes.insert(SEGMENTS, segments);

    let iterator = ObjectData::new_handle();
    iterator.borrow_mut().proto = realm.iterator_proto.clone().map(Value::object);
    method(realm, &iterator, ("next", INTL_SEGMENTER_NEXT, 0));
    tag(&iterator, ITERATOR);
    realm.intl_prototypes.insert(ITERATOR, iterator);
}

pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let (base, _, opts) = locale::options(vm, m, args, false)?;
    let granularity = option(
        vm,
        m,
        &opts,
        "granularity",
        &["grapheme", "word", "sentence"],
    )?
    .unwrap_or_else(|| "grapheme".into());
    let mut data = IntlData::new("Segmenter", base);
    data.options.push(("granularity", granularity));
    Ok(instance(vm, data))
}

fn split(input: JsString, granularity: &str) -> SegmentData {
    let units = input.code_units();
    // ICU break iterators include a leading zero. Store only end offsets
    // so that each entry corresponds to exactly one nonempty segment.
    let ends = match granularity {
        "word" => WordSegmenter::new_auto(Default::default())
            .segment_utf16(units)
            .iter_with_word_type()
            .skip(1)
            .map(|(end, ty)| (end, ty.is_word_like()))
            .collect(),
        "sentence" => SentenceSegmenter::new(Default::default())
            .segment_utf16(units)
            .skip(1)
            .map(|end| (end, false))
            .collect(),
        _ => GraphemeClusterSegmenter::new()
            .segment_utf16(units)
            .skip(1)
            .map(|end| (end, false))
            .collect(),
    };
    SegmentData {
        input: Value::string(input),
        ends,
        word: granularity == "word",
    }
}

fn segment_at(vm: &Interpreter, data: &SegmentData, i: usize) -> Option<Value> {
    let &(end, wordlike) = data.ends.get(i)?;
    let start = if i == 0 { 0 } else { data.ends[i - 1].0 };
    let ValueData::String(input) = data.input.data() else {
        unreachable!()
    };
    let segment = JsString::from_code_units(input.code_units()[start..end].to_vec());
    let fields = [
        ("segment", Value::string(segment)),
        ("index", Value::number(start as f64)),
        ("input", data.input.clone()),
        ("isWordLike", Value::boolean(wordlike)),
    ];
    Some(object(vm, &fields[..if data.word { 4 } else { 3 }]))
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    match id {
        INTL_SEGMENTER_OPTIONS => {
            let d = brand(this, "Segmenter")?;
            Ok(object(
                vm,
                &[
                    ("locale", Value::string(d.locale.as_str())),
                    ("granularity", Value::string(d.get("granularity"))),
                ],
            ))
        }
        INTL_SEGMENTER_SEGMENT => {
            let d = brand(this, "Segmenter")?;
            let primitive =
                vm.to_primitive(m, arg(args, 0), crate::interp::ToPrimitiveHint::String)?;
            let text = crate::interp::to_js_string_of_primitive(&primitive)?;
            let mut segments = IntlData::new(SEGMENTS, String::new());
            segments.segments = Some(Rc::new(split(text, d.get("granularity"))));
            Ok(instance(vm, segments))
        }
        INTL_SEGMENTER_ITERATOR => {
            let data = brand(this, SEGMENTS)?;
            let mut it = IntlData::new(ITERATOR, String::new());
            it.segments = data.segments.clone();
            Ok(instance(vm, it))
        }
        INTL_SEGMENTER_CONTAINING => {
            let d = brand(this, SEGMENTS)?;
            let idx = to_integer_or_infinity(vm, m, arg(args, 0))?;
            if idx < 0.0 || !idx.is_finite() {
                return Ok(Value::undefined());
            }
            let data = d.segments.as_deref().unwrap();
            let i = data.ends.partition_point(|&(end, _)| end <= idx as usize);
            Ok(segment_at(vm, data, i).unwrap_or_else(Value::undefined))
        }
        INTL_SEGMENTER_NEXT => {
            let it = brand(this, ITERATOR)?;
            let i = it.position.get();
            let entry = segment_at(vm, it.segments.as_deref().unwrap(), i);
            if entry.is_some() {
                it.position.set(i + 1);
            }
            let done = entry.is_none();
            Ok(crate::interp::iter_result(
                entry.unwrap_or_else(Value::undefined),
                done,
            ))
        }
        _ => unreachable!(),
    }
}
