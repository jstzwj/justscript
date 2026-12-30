//! Proxy 构造器与 revoke（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


pub fn create_proxy(target: Value, handler: Value) -> Result<Value, InterpError> {
    if crate::interp::obj_as_object(&target).is_none()
        || crate::interp::obj_as_object(&handler).is_none()
    {
        return Err(InterpError::Throw(type_error_value(
            "Proxy target and handler must be objects",
        )));
    }
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Proxy";
        data.set_callable(target.is_function());
        data.set_proxy(Some(js_runtime::object::ProxyData {
            target: target.clone(),
            handler,
            revoked: false,
        }));
    }
    if let Some(target_function) = target.as_function() {
        let mut proxy_function = target_function.clone();
        proxy_function.object = object;
        proxy_function.is_html_dda = false;
        Ok(Value::function(proxy_function))
    } else {
        Ok(Value::object(object))
    }
}

pub fn proxy_constructor(args: &[Value], is_construct: bool) -> Result<NativeResult, InterpError> {
    if !is_construct {
        return Err(InterpError::Throw(type_error_value(
            "Proxy constructor requires new",
        )));
    }
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let handler = args.get(1).cloned().unwrap_or_else(Value::undefined);
    Ok(NativeResult::Value(create_proxy(target, handler)?))
}

pub fn proxy_revocable(interp: &Interpreter, args: &[Value]) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let handler = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let proxy = create_proxy(target, handler)?;
    let proxy_object = crate::interp::obj_as_object(&proxy)
        .cloned()
        .ok_or_else(|| InterpError::Internal("created Proxy has no object identity".into()))?;

    let mut revoke = JsFunction::new_with_length("", 0, 0, 0);
    revoke.native = Some(id::PROXY_REVOKE);
    revoke.bound_object = Some(proxy_object);
    revoke.is_constructor = false;
    revoke.object.borrow_mut().proto = interp.function_prototype();
    revoke
        .object
        .borrow_mut()
        .remove_string_property("prototype");

    let result = js_runtime::object::ObjectData::new_handle();
    result.borrow_mut().proto = interp.object_prototype();
    result.borrow_mut().insert_string_property(
        "proxy".into(),
        js_runtime::object::PropertyDescriptor::data(proxy),
    );
    result.borrow_mut().insert_string_property(
        "revoke".into(),
        js_runtime::object::PropertyDescriptor::data(Value::function(revoke)),
    );
    Ok(NativeResult::Value(Value::object(result)))
}

pub fn proxy_revoke(function: &JsFunction) -> Result<NativeResult, InterpError> {
    if let Some(object) = &function.bound_object {
        if let Some(proxy) = object.borrow_mut().proxy_mut() {
            proxy.revoked = true;
        }
    }
    Ok(NativeResult::Value(Value::undefined()))
}

/// The post-trap invariant shared by every Proxy `[[DefineOwnProperty]]`
/// entry. `true` means a truthy trap result is consistent with the target;
/// `false` must become a TypeError even for `Reflect.defineProperty`.
pub fn proxy_define_property_is_valid(
    extensible: bool,
    record: &DescriptorRecord,
    target: Option<PropertyDescriptor>,
) -> bool {
    let setting_config_false = record.presence.configurable && !record.descriptor.configurable();
    let setting_writable_false =
        record.presence.writable && record.descriptor.is_data() && !record.descriptor.writable();
    match target {
        None => extensible && !setting_config_false,
        Some(current) => {
            is_compatible_property_descriptor(extensible, record, Some(current.clone()))
                && !(setting_config_false && current.configurable())
                && !(setting_writable_false
                    && !current.configurable()
                    && current.is_data()
                    && current.writable())
        }
    }
}
