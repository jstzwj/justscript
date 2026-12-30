//! 类操作域：类元素/私有成员安装、SetFunctionName/类元素命名、模板对象、构造器链（阶段 3 从原 interp.rs 机械搬出）



use super::*;



impl Interpreter {

    /// Use the defining code store entry even when another Script calls
    /// toString. Bound and proxy functions have no source text of their own.
    pub(crate) fn function_source(&self, value: &Value) -> Option<Value> {
        let function = value.as_function()?;
        if function.bound_target.is_some() || function.object.borrow().proxy().is_some() {
            return None;
        }
        if function.native.is_some() || function.id == 0 {
            return None;
        }
        let module = self.persistent.borrow().resolve_code(function.code)?;
        let span = module.functions.get(function.id as usize - 1)?.span;
        let source = module.source.as_ref()?;
        let start = span.start.0 as usize;
        let text = source.src.get(start..span.end.0 as usize)?;
        if text.is_empty() {
            return None;
        }
        if source.lone_surrogates.is_empty() {
            return Some(Value::string(text));
        }
        let mut units = Vec::with_capacity(text.len());
        for (index, c) in text.char_indices() {
            let pos = js_syntax::BytePos((start + index) as u32);
            if let Some(unit) = source.lone_surrogate_at(pos) {
                units.push(unit);
            } else {
                units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            }
        }
        Some(Value::string(js_runtime::JsString::from_code_units(units)))
    }

    pub(crate) fn initialize_instance_elements(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: &Value,
        instance: &Value,
    ) -> Result<(), InterpError> {
        let function = constructor.as_function().ok_or_else(|| {
            InterpError::Internal("instance element owner is not a constructor".into())
        })?;
        let templates = function.object.borrow().private_instance_elements.clone();
        let initializer = function.instance_initializer.as_deref().cloned();
        drop(function);
        let instance_object = obj_as_object(instance)
            .ok_or_else(|| InterpError::Throw(type_error("constructed value is not an object")))?;
        install_private_elements(instance_object, &templates)?;
        if let Some(initializer) = initializer {
            // Run the synthesized bytecode before the next constructor PC.
            // A field may itself construct another instance. Keep that chain
            // on the VM stack, and ignore the initializer's return value.
            self.invoke(modules, initializer, Vec::new(), instance.clone(), false, None, 0)?;
            self.top().return_action = ReturnAction::DiscardInitializer;
        }
        Ok(())
    }

    /// Build a [`JsFunction`] value for function-table index `id`, capturing
    /// upvalue cells from the currently executing frame per the function's
    /// compiled [`UpvalueSpec`]s.
    pub(crate) fn function_value(
        &mut self,
        module: &BytecodeModule,
        _graph_slot: Option<usize>,
        id: u32,
    ) -> Result<JsFunction, InterpError> {
        // `module_instance` is inherited from the caller frame below; the
        // `graph_slot` parameter is no longer needed here since nested function
        // identity comes from the enclosing frame, not the slot. Kept in the
        // signature to avoid churning the dispatch call site.
        let func = func_ref(module, id as usize);
        let is_arrow = func.is_arrow;
        // Capture upvalue cells from the current (enclosing) frame.
        // 阶段 2b：先将被捕获的 Inline 局部提升为 Shared（cell 引用将随
        // 闭包离开本帧的 locals 向量，提升保证闭包与后续帧内读写共享同
        // 一单元）；已 Shared 的槽 ensure_shared 幂等直通。提升后再走原
        // 不可变捕获循环（含 deferred module 环境的 fallback —— 那一套
        // cells 由引擎侧构造，天生 Shared）。
        if !func.upvalues.is_empty() {
            let frame = self.frames.last_mut().unwrap();
            for spec in &func.upvalues {
                if spec.is_local {
                    if let Some(slot) = frame.locals.get_mut(spec.index as usize) {
                        slot.ensure_shared();
                    }
                }
            }
        }
        let mut upvalues = Vec::with_capacity(func.upvalues.len());
        for spec in &func.upvalues {
            let frame = self.frames.last().unwrap();
            let cell = if spec.is_local {
                frame
                    .locals
                    .get(spec.index as usize)
                    .cloned()
                    .or_else(|| {
                        self.deferred_modules
                            .as_ref()
                            .and_then(|graph| {
                                frame.graph_slot.and_then(|slot| graph.locals.get(slot))
                            })
                            .and_then(|locals| locals.get(spec.index as usize))
                            .cloned()
                    })
                    .expect("captured local must exist in the frame or module environment")
            } else {
                frame.upvalues[spec.index as usize].clone()
            };
            upvalues.push(cell);
        }
        // Arrows capture `this` lexically from the enclosing frame. The
        // enclosing frame's own this_binding may still be Inline（阶段 3a）—
        // the capture takes it out of the frame, so promote first.
        let this_cell = if is_arrow {
            let frame = self.frames.last_mut().unwrap();
            Some(
                frame
                    .captured_this
                    .clone()
                    .unwrap_or_else(|| frame.this_binding.ensure_shared()),
            )
        } else {
            None
        };
        let mut f = JsFunction::new_with_length(
            func.name.clone(),
            id,
            func.param_count,
            func.function_length,
        );
        f.object.borrow_mut().set_function_realm(Some(self.realm_id));
        f.is_generator = func.is_generator;
        f.generator_default_proto = if func.is_generator {
            if func.is_async {
                self.ctx.realm.borrow().async_generator_proto.clone()
            } else {
                self.ctx.realm.borrow().generator_proto.clone()
            }
        } else {
            None
        };
        f.is_constructor = func.is_class_constructor
            || (!func.is_arrow && !func.is_async && !func.is_generator && !func.is_method);
        if !f.is_constructor && !func.is_generator {
            f.object.borrow_mut().remove_string_property("prototype");
        } else if func.is_class_constructor {
            if let Some(PropertyDescriptor::Data { attr, .. }) =
                f.object.borrow_mut().properties.get_mut("prototype")
            {
                attr.writable = false;
            }
        }
        f.object.borrow_mut().proto = if func.is_generator {
            if func.is_async {
                self.async_generator_function_prototype()
            } else {
                self.generator_function_prototype()
            }
        } else if func.is_async {
            self.async_function_prototype()
        } else {
            self.function_prototype()
        };
        if !func.is_strict
            && !func.is_arrow
            && !func.is_generator
            && !func.is_async
            && !func.is_method
        {
            f.object.borrow_mut().insert_string_property(
                "caller".into(),
                PropertyDescriptor::Data {
                    value: Value::undefined(),
                    attr: js_runtime::object::Attribute::read_only(),
                },
            );
        }
        let object_prototype = self.object_prototype();
        if let Some(object_prototype) = object_prototype {
            let function_prototype = f.object.borrow().properties.get("prototype").and_then(
                |descriptor| match descriptor {
                    PropertyDescriptor::Data { value, .. } => obj_as_object(value).cloned(),
                    PropertyDescriptor::Accessor { .. } => None,
                },
            );
            if let Some(function_prototype) = function_prototype {
                function_prototype.borrow_mut().proto = if func.is_generator {
                    if func.is_async {
                        self.async_generator_prototype()
                    } else {
                        self.generator_prototype()
                    }
                } else {
                    Some(object_prototype)
                };
            }
        }
        // Inherit the caller frame's Module Record identity: a nested function
        // declaration/expression runs in the same Module Record as its enclosing
        // frame. Script/eval frames have `module_instance = None`, so their
        // nested functions correctly carry `None`.
        f.module_instance = self.frames.last().map(|fr| fr.module_instance).flatten();
        f.code = self
            .frames
            .last()
            .map(|frame| frame.code_id())
            .unwrap_or(js_runtime::code::CodeId::NULL);
        f.code_owner = self.persistent.borrow().code_owner(f.code);
        f.upvalues = std::rc::Rc::new(upvalues);
        // 闭包创建必须**物化**本帧动态环境再捕获：sloppy eval 的 var
        // 引入可以发生在捕获之后的任何时刻（本帧参数初始化器、或任何
        // 嵌套调用里的 eval），写入必须对已创建的闭包可见 —— 共享同一
        // Gc 记录是可观察语义（scope-param-elem-var-open 家族）。仅
        // 创建闭包的帧付这次分配;纯调用帧保持懒。
        f.dynamic_environments = self
            .frames
            .last_mut()
            .map(|frame| {
                let own = frame
                    .dynamic_environment
                    .get_or_insert_with(js_runtime::value::new_dynamic_environment)
                    .clone();
                std::iter::once(own)
                    .chain(frame.outer_dynamic_environments.iter().cloned())
                    .collect()
            })
            .unwrap_or_default();
        f.with_environments = self
            .frames
            .last()
            .map(|frame| frame.with_environments.clone())
            .unwrap_or_default();
        f.this_cell = this_cell;
        f.lexical_new_target = is_arrow
            .then(|| {
                self.frames
                    .last()
                    .and_then(CallFrame::lexical_new_target)
                    .map(Box::new)
            })
            .flatten();
        f.lexical_constructor = is_arrow
            .then(|| {
                self.frames
                    .last()
                    .and_then(|frame| frame.constructor.clone())
                    .map(Box::new)
            })
            .flatten();
        if is_arrow {
            f.superclass = self
                .frames
                .last()
                .and_then(|frame| frame.superclass.clone())
                .map(Box::new);
            f.home_object = self
                .frames
                .last()
                .and_then(|frame| frame.home_object.clone())
                .map(Box::new);
            f.reject_eval_arguments = self
                .frames
                .last()
                .is_some_and(|frame| frame.reject_eval_arguments);
        }
        f.private_brands = self
            .frames
            .last()
            .map(|frame| frame.private_brands.clone())
            .unwrap_or_default();
        // A private brand belongs to a ClassDefinitionEvaluation, not to an
        // arbitrary function-table entry.  Allocate it exactly when the class
        // constructor value is materialized, and always replace a colliding
        // inherited numeric id: eval bytecode has its own function table, so a
        // local constructor id can legitimately equal an enclosing code id.
        // `eval_value` remaps inherited private environments away from the
        // local function-id range before compilation; the unconditional insert
        // here is the final guard that every class evaluation is fresh.
        if func.is_class_constructor {
            let brand = self.allocate_private_brand()?;
            f.private_brands.insert(id, brand);
            // ClassDefinitionEvaluation creates the constructor as a method
            // whose [[HomeObject]] is the class prototype. Keep the shared
            // prototype handle here: SetClassHeritage may update its
            // [[Prototype]] afterwards, and GetSuperBase must observe that
            // update even for a base-class constructor using `super.prop`.
            f.home_object =
                f.object.borrow().properties.get("prototype").and_then(
                    |descriptor| match descriptor {
                        PropertyDescriptor::Data { value, .. } => Some(Box::new(value.clone())),
                        PropertyDescriptor::Accessor { .. } => None,
                    },
                );
        }
        // Install the public prototype's constructor backlink only after the
        // function has its final CodeId, module identity, captured environments
        // and private brands. Storing an earlier clone leaves a callable that
        // shares the public object but cannot resolve its bytecode when code
        // later reaches it through `instance.constructor` (for example
        // SpeciesConstructor in ArrayBuffer.prototype.slice).
        if !func.is_generator {
            let function_prototype = f.object.borrow().properties.get("prototype").and_then(
                |descriptor| match descriptor {
                    PropertyDescriptor::Data { value, .. } => obj_as_object(value).cloned(),
                    PropertyDescriptor::Accessor { .. } => None,
                },
            );
            if let Some(function_prototype) = function_prototype {
                function_prototype.borrow_mut().insert_string_property(
                    "constructor".into(),
                    PropertyDescriptor::Data {
                        value: Value::function(f.clone()),
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
            }
        }
        Ok(f)
    }

    pub(crate) fn private_name(
        &self,
        module: &BytecodeModule,
        operand: u16,
    ) -> Result<js_runtime::object::PrivateName, InterpError> {
        let (class_id, description) = module.constants.private_name(operand).ok_or_else(|| {
            InterpError::Internal("invalid private-name constant".into())
        })?;
        let brand = self
            .frames
            .last()
            .and_then(|frame| frame.private_brands.get(&class_id))
            .copied()
            .ok_or_else(|| {
                InterpError::Internal(format!(
                    "private environment for class function {class_id} was not captured"
                ))
            })?;
        Ok(js_runtime::object::PrivateName {
            brand,
            description: description.to_string(),
        })
    }
}

/// Initialize the immutable name Environment Record of a named function
/// expression before FunctionDeclarationInstantiation evaluates any parameter
/// initializers. Bound calls still expose the original target through the
/// inner name, not the bound exotic wrapper used at the call site.
pub(crate) fn initialize_function_name_binding(
    func: &BytecodeFunction,
    callee: &Value,
    locals: &[js_runtime::value::Cell],
) -> Result<(), InterpError> {
    let Some(slot) = func.function_name_slot else {
        return Ok(());
    };
    let mut target = callee.clone();
    while let Some(bound_target) = target
        .as_function()
        .and_then(|function| function.bound_target.clone().map(|b| *b))
    {
        target = bound_target;
    }
    let cell = locals.get(slot as usize).ok_or_else(|| {
        InterpError::Internal(format!("function-name slot {slot} is out of range"))
    })?;
    cell.initialize(target).map_err(binding_error_value)
}

// ---- value semantics (milestone subset) ----------------------------------

pub(crate) fn create_template_object(site: &js_bytecode::module::TemplateSite) -> Value {
    use js_runtime::object::{Attribute, ObjectData, PropertyDescriptor};

    let element_attributes = Attribute {
        writable: false,
        enumerable: true,
        configurable: false,
    };
    let fixed_attributes = Attribute::read_only();
    let cooked = ObjectData::new_handle();
    let raw = ObjectData::new_handle();
    {
        let mut object = raw.borrow_mut();
        object.class = "Array";
        object.set_is_exotic_array(true);
        object.set_non_extensible(true);
        for (index, value) in site.raw.iter().enumerate() {
            object.insert_string_property(
                index.to_string(),
                PropertyDescriptor::Data {
                    value: Value::string(value),
                    attr: element_attributes,
                },
            );
        }
        object.insert_string_property(
            "length".into(),
            PropertyDescriptor::Data {
                value: Value::integer(site.raw.len() as i32),
                attr: fixed_attributes,
            },
        );
    }
    {
        let mut object = cooked.borrow_mut();
        object.class = "Array";
        object.set_is_exotic_array(true);
        object.set_non_extensible(true);
        for (index, value) in site.cooked.iter().enumerate() {
            object.insert_string_property(
                index.to_string(),
                PropertyDescriptor::Data {
                    value: value
                        .as_ref()
                        .map(Value::string)
                        .unwrap_or_else(Value::undefined),
                    attr: element_attributes,
                },
            );
        }
        object.insert_string_property(
            "length".into(),
            PropertyDescriptor::Data {
                value: Value::integer(site.cooked.len() as i32),
                attr: fixed_attributes,
            },
        );
        object.properties.insert(
            "raw".into(),
            PropertyDescriptor::Data {
                value: Value::object(raw),
                attr: fixed_attributes,
            },
        );
    }
    Value::object(cooked)
}

/// Both object and class definitions consume an already converted key.
pub(crate) fn set_function_name_from_key(function: &mut Value, key: &Value) {
    set_class_element_name(function, key, "");
}

/// SetFunctionName with the optional getter/setter prefix.
pub(crate) fn set_class_element_name(function: &mut Value, key: &Value, prefix: &str) {
    let Some(mut callable) = function.as_function_mut() else {
        return;
    };
    // SetFunctionName resolves the key-derived base name first (§9.2.10
    // step 3: a Symbol with no [[Description]] becomes the empty string),
    // then appends the accessor prefix (step 4). So `get [anonSym]() {}`
    // with an underscripted Symbol yields the name "get ".
    let base = match key.data() {
        ValueData::String(s) => s.as_str().to_string(),
        // Canonical index keys remain unboxed through ToPropertyKey.
        ValueData::Integer(i) => i.to_string(),
        ValueData::Number(n) => format_number(*n),
        ValueData::Symbol(symbol) => match symbol.description_text().as_deref() {
            Some(desc) => format!("[{desc}]"),
            None => String::new(),
        },
        _ => return,
    };
    let name = format!("{prefix}{base}");
    callable.name = name.clone();
    callable.object.borrow_mut().insert_string_property(
        "name".into(),
        js_runtime::object::PropertyDescriptor::Data {
            value: Value::string(name),
            attr: js_runtime::object::Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
}

pub(crate) fn define_accessor(
    object: &Value,
    key: &Value,
    function: Value,
    getter: bool,
    enumerable: bool,
) -> bool {
    let Some(handle) = obj_as_object(object) else {
        return false;
    };
    let data = handle.borrow();
    let (mut get, mut set) = if let ValueData::Symbol(symbol) = key.data() {
        // Symbol-keyed accessors live in `symbol_properties`; a string key
        // (incl. a numeric index) lives in `properties`. Coalescing a getter
        // and setter for the same symbol/name requires consulting the right
        // table.
        let (get, set) = match data.symbol_properties.get(&symbol.id) {
            Some(js_runtime::object::PropertyDescriptor::Accessor { get, set, .. }) => {
                (get.clone(), set.clone())
            }
            _ => (None, None),
        };
        (get, set)
    } else {
        let name = prop_name(key);
        match data.properties.get(&name) {
            Some(js_runtime::object::PropertyDescriptor::Accessor { get, set, .. }) => {
                (get.clone(), set.clone())
            }
            _ => (None, None),
        }
    };
    drop(data);
    if getter {
        get = Some(function);
    } else {
        set = Some(function);
    }
    let descriptor = js_runtime::object::PropertyDescriptor::Accessor {
        get,
        set,
        attr: js_runtime::object::Attribute {
            writable: false,
            enumerable,
            configurable: true,
        },
    };
    define_own_property(handle, key, descriptor)
}

pub(crate) fn define_private_element(
    object: &Value,
    name: js_runtime::object::PrivateName,
    value: Value,
    opcode: Opcode,
) -> Result<(), InterpError> {
    let handle = obj_as_object(object)
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error("private element base is not an object")))?;
    let mut data = handle.borrow_mut();
    let templates = matches!(
        opcode,
        Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate
    );
    if !templates && data.non_extensible() && !data.private_elements.contains_key(&name) {
        return Err(InterpError::Throw(type_error(
            "private element cannot be added to a non-extensible object",
        )));
    }
    let descriptor = match opcode {
        Opcode::DefinePrivate => PropertyDescriptor::Data {
            value,
            attr: js_runtime::object::Attribute {
                writable: true,
                enumerable: false,
                configurable: false,
            },
        },
        Opcode::DefinePrivateMethod | Opcode::DefinePrivateMethodTemplate => {
            PropertyDescriptor::Data {
                value,
                attr: js_runtime::object::Attribute::read_only(),
            }
        }
        Opcode::DefinePrivateGetter
        | Opcode::DefinePrivateSetter
        | Opcode::DefinePrivateGetterTemplate
        | Opcode::DefinePrivateSetterTemplate => {
            let existing = if templates {
                data.private_instance_elements.remove(&name)
            } else {
                data.private_elements.remove(&name)
            };
            let (mut get, mut set) = match existing {
                Some(PropertyDescriptor::Accessor { get, set, .. }) => (get, set),
                Some(previous) => {
                    if templates {
                        data.private_instance_elements.insert(name, previous);
                    } else {
                        data.private_elements.insert(name, previous);
                    }
                    return Err(InterpError::Throw(type_error(
                        "private element is already declared",
                    )));
                }
                None => (None, None),
            };
            if matches!(
                opcode,
                Opcode::DefinePrivateGetter | Opcode::DefinePrivateGetterTemplate
            ) {
                get = Some(value);
            } else {
                set = Some(value);
            }
            PropertyDescriptor::Accessor {
                get,
                set,
                attr: js_runtime::object::Attribute::read_only(),
            }
        }
        _ => unreachable!("non-private-definition opcode"),
    };
    let previous = if matches!(
        opcode,
        Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate
    ) {
        data.private_instance_elements.insert(name, descriptor)
    } else {
        data.private_elements.insert(name, descriptor)
    };
    if previous.is_some() {
        return Err(InterpError::Throw(type_error(
            "private element is already declared",
        )));
    }
    Ok(())
}

pub(crate) fn install_private_elements(
    object: &js_runtime::object::JsObject,
    elements: &HashMap<js_runtime::object::PrivateName, PropertyDescriptor>,
) -> Result<(), InterpError> {
    let mut data = object.borrow_mut();
    if data.non_extensible() && !elements.is_empty() {
        return Err(InterpError::Throw(type_error(
            "private elements cannot be added to a non-extensible object",
        )));
    }
    if elements
        .keys()
        .any(|name| data.private_elements.contains_key(name))
    {
        return Err(InterpError::Throw(type_error(
            "private element is already installed on this object",
        )));
    }
    data.private_elements.extend(elements.clone());
    Ok(())
}

pub(crate) fn set_constructor_chain(object: &Value, constructor: &Value) {
    fn collect(value: &Value, identities: &mut Vec<js_runtime::object::ConstructorIdentity>) {
        let Some(function) = value.as_function() else {
            return;
        };
        let identity = js_runtime::object::ConstructorIdentity {
            module_instance: function.module_instance,
            code: function.code,
            function_id: function.id,
            native_id: function.native,
        };
        if !identities.contains(&identity) {
            identities.push(identity);
        }
        if let Some(superclass) = &function.superclass {
            collect(superclass, identities);
        }
    }
    let ValueData::Object(object) = object.data() else {
        return;
    };
    collect(constructor, object.borrow_mut().constructor_chain_mut());
}

/// Keep a constructor's public `prototype.constructor` backlink aligned with
/// the function metadata assembled after `LdaFunction`. Class evaluation adds
/// the instance initializer and heritage in later opcodes; without refreshing
/// here, property lookup returns an earlier function clone that shares the
/// object identity but lacks the final superclass/CodeId/captured state.
pub(crate) fn refresh_function_prototype_constructor(constructor: &Value) {
    let Some(function) = constructor.as_function() else {
        return;
    };
    let prototype = function
        .object
        .borrow()
        .properties
        .get("prototype")
        .and_then(|descriptor| match descriptor {
            PropertyDescriptor::Data { value, .. } => obj_as_object(value).cloned(),
            PropertyDescriptor::Accessor { .. } => None,
        });
    if let Some(prototype) = prototype {
        prototype.borrow_mut().insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: js_runtime::object::Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
}
