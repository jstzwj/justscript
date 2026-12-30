//! Harness methods are installed only when the host provides an agent cluster.
use super::*;
use id::*;

pub fn install_agent(realm: &js_runtime::Realm) {
    let Some(host) = realm.globals.get("$262").and_then(obj_as_object) else {
        return;
    };
    let agent = js_runtime::object::ObjectData::new_handle();
    agent.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    for (name, id, length) in [
        ("start", AGENT_START, 1),
        ("broadcast", AGENT_BROADCAST, 2),
        ("receiveBroadcast", AGENT_RECEIVE, 1),
        ("report", AGENT_REPORT, 1),
        ("getReport", AGENT_GET_REPORT, 0),
        ("leaving", AGENT_LEAVING, 0),
        ("monotonicNow", AGENT_NOW, 0),
        ("sleep", AGENT_SLEEP, 1),
    ] {
        agent.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::data(native_method(realm, name, id, length)),
        );
    }
    host.borrow_mut().insert_string_property(
        "agent".into(),
        PropertyDescriptor::data(Value::object(agent)),
    );
}

pub(super) fn agent_method(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    id: u16,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let agent = interp
        .agent()
        .ok_or_else(|| InterpError::Throw(type_error_value("no agent host is installed")))?;
    let first = args.first().cloned().unwrap_or_default();
    let fail = |message: String| InterpError::Throw(type_error_value(&message));
    match id {
        AGENT_START | AGENT_REPORT => {
            let input =
                interp.to_primitive(modules, first, crate::interp::ToPrimitiveHint::String)?;
            let text = crate::interp::to_string_of_primitive(&input)?;
            if id == AGENT_START {
                agent.borrow_mut().start(text).map_err(fail)?;
            } else {
                agent.borrow().report(text);
            }
        }
        AGENT_BROADCAST => {
            let storage = array_buffer_storage(&first)?;
            let shared = storage.shared().ok_or_else(|| {
                InterpError::Throw(type_error_value("broadcast requires a SharedArrayBuffer"))
            })?;
            let tag = atomics_to_number(interp, modules, args.get(1).cloned().unwrap_or_default())?;
            agent.borrow().broadcast(shared.clone(), to_int32_f64(tag));
        }
        AGENT_RECEIVE => {
            let (shared, tag) = agent.borrow().receive().map_err(fail)?;
            let buffer = js_runtime::object::ObjectData::new_handle();
            {
                let mut object = buffer.borrow_mut();
                object.class = "SharedArrayBuffer";
                object.proto = interp.shared_array_buffer_prototype();
                object.set_array_buffer(Some(js_runtime::object::ArrayBufferStore::Shared(shared)));
            }
            interp.call_value(
                modules,
                first,
                vec![Value::object(buffer), Value::integer(tag)],
                Value::undefined(),
            )?;
        }
        AGENT_GET_REPORT => {
            let text = agent.borrow().get_report().map_err(fail)?;
            return Ok(NativeResult::Value(
                text.map_or_else(Value::null, Value::string),
            ));
        }
        AGENT_LEAVING => agent.borrow_mut().keep_alive = false,
        AGENT_NOW => return Ok(NativeResult::Value(Value::number(agent.borrow().now()))),
        AGENT_SLEEP => {
            let ms = atomics_to_number(interp, modules, first)?;
            if let Ok(delay) = std::time::Duration::try_from_secs_f64(ms / 1000.0) {
                agent.borrow().sleep(delay);
            }
        }
        _ => unreachable!(),
    }
    Ok(NativeResult::Value(Value::undefined()))
}
