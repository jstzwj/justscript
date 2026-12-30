//! 运算符/抽象转换域：ToPrimitive/ToNumeric/ToString 数值工具与二元/一元/比较运算（阶段 3 从原 interp.rs 机械搬出）



use super::*;



impl Interpreter {

    /// `registers[dst] ← f(r[a], r[b])`（比较类）。
    pub(crate) fn cmp_reg<F: Fn(Value, Value) -> bool>(&mut self, dst: u16, a: u16, b: u16, f: F) {
        let bv = self.top().registers[b as usize].clone();
        let av = self.top().registers[a as usize].clone();
        self.top().registers[dst as usize] = Value::boolean(f(av, bv));
    }

    /// `registers[dst] ← f(r[src])`（一元）。
    pub(crate) fn unary_reg<F: Fn(Value) -> Value>(&mut self, dst: u16, src: u16, f: F) {
        let a = self.top().registers[src as usize].clone();
        self.top().registers[dst as usize] = f(a);
    }

    /// The `this` value for the current frame (ordinary frame `this`, or the
    /// arrow's lexically captured `this`).
    pub(crate) fn current_this(&self) -> Result<Value, InterpError> {
        let frame = self.frames.last().unwrap();
        if let Some(c) = &frame.captured_this {
            return c.get().map_err(binding_error_value);
        }
        frame.this_binding.get().map_err(binding_error_value)
    }

    /// ECMA-262 §7.1.1 ToPrimitive(input, hint). Primitives — including Symbol
    /// and BigInt — are returned unchanged; only objects invoke user conversion
    /// (`@@toPrimitive`, else OrdinaryToPrimitive). Every abrupt (a getter, a
    /// Proxy trap, a thrown conversion) propagates as `Throw`. This is the
    /// SINGLE conversion trunk shared by every operator and ToPropertyKey.
    pub(crate) fn to_primitive(
        &mut self,
        modules: &BytecodeGraph<'_>,
        input: Value,
        hint: ToPrimitiveHint,
    ) -> Result<Value, InterpError> {
        if !is_object_like(input.data()) {
            return Ok(input);
        }
        // Generator objects in this engine carry no prototype chain (their
        // `GeneratorState` is pure execution data), so they cannot resolve
        // `%ObjectPrototype%` methods. Their only primitive conversion is the
        // `Object.prototype.toString` tag they would inherit ("[object
        // Generator]" / "[object AsyncGenerator]").
        if let ValueData::Generator(g) = input.data() {
            let tag = if g.borrow().is_async {
                "AsyncGenerator"
            } else {
                "Generator"
            };
            return Ok(Value::string(format!("[object {tag}]")));
        }
        let exotic_key = Value::symbol(js_runtime::value::JsSymbol::to_primitive());
        let exotic = self.get_property_value(modules, &input, &exotic_key, &input)?;
        if !exotic.is_nullish() {
            if !exotic.is_function() {
                return Err(InterpError::Throw(type_error(
                    "@@toPrimitive is not callable",
                )));
            }
            let result = self.call_value(
                modules,
                exotic,
                vec![Value::string(hint.as_str())],
                input.clone(),
            )?;
            if is_object_like(result.data()) {
                return Err(InterpError::Throw(type_error(
                    "cannot convert object to primitive value",
                )));
            }
            return Ok(result);
        }
        self.ordinary_to_primitive(modules, input, hint)
    }

    /// ECMA-262 §7.1.1.1 OrdinaryToPrimitive(O, hint). Trials the hint's method
    /// order on the prototype chain (observable); returns the first primitive
    /// result. After the loop, throws TypeError unconditionally — exactly the
    /// spec contract. Plain ordinary objects convert because `%ObjectPrototype%`
    /// now provides real non-enumerable `valueOf`/`toString`; an object whose
    /// chain has neither callable method (e.g. `Object.create(null)`, or
    /// `%ObjectPrototype%` overwritten with non-functions) genuinely has no
    /// primitive conversion and throws, as the spec requires.
    pub(crate) fn ordinary_to_primitive(
        &mut self,
        modules: &BytecodeGraph<'_>,
        input: Value,
        hint: ToPrimitiveHint,
    ) -> Result<Value, InterpError> {
        for name in hint.methods() {
            let method = self.get_property_value(modules, &input, &Value::string(name), &input)?;
            if method.as_function().is_none() {
                continue;
            }
            let result = self.call_value(modules, method, Vec::new(), input.clone())?;
            if !is_object_like(result.data()) {
                return Ok(result);
            }
        }
        Err(InterpError::Throw(type_error(
            "cannot convert object to primitive value",
        )))
    }

    /// ECMA-262 §7.1.3 ToNumeric(value) for an engine without a BigInt numeric
    /// type. Runs ToPrimitive(hint=number); BigInt is preserved as numeric,
    /// otherwise ToNumber the primitive (Symbol → TypeError). The `Number()`
    /// builtin routes through this so `Number({valueOf(){return 7}})` runs the
    /// user conversion and `Number(Object(1n))` reaches the BigInt.
    pub(crate) fn to_numeric(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<Value, InterpError> {
        // 数值恒等快路径:ToPrimitive 与 to_number_of_primitive 的
        // Integer/Number arm 都是原值返回(阶段7:i++ 的 ToNumeric 每循环
        // 一次,免掉两次函数调用 + Result 包装)。
        if matches!(
            value.data(),
            ValueData::Integer(_) | ValueData::Number(_) | ValueData::BigInt(_)
        ) {
            return Ok(value);
        }
        let prim = self.to_primitive(modules, value, ToPrimitiveHint::Number)?;
        match prim.data() {
            ValueData::BigInt(_) => Ok(prim),
            _ => to_number_of_primitive(&prim),
        }
    }

    /// ECMA-262 ToLength: observable ToNumber followed by clamping to
    /// [0, 2^53-1]. Iterator implementations use this instead of casting the
    /// `length` property so accessors and conversion failures propagate.
    pub(crate) fn to_length_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<usize, InterpError> {
        let primitive = self.to_primitive(modules, value, ToPrimitiveHint::Number)?;
        let number = to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => unreachable!(),
        };
        if number.is_nan() || number <= 0.0 {
            return Ok(0);
        }
        let integer = if number.is_infinite() {
            9_007_199_254_740_991.0
        } else {
            number.floor().min(9_007_199_254_740_991.0)
        };
        Ok(integer.min(usize::MAX as f64) as usize)
    }

    /// ECMA-262 §7.1.22 ToIndex. Unlike ToLength, negative and infinite
    /// values are errors rather than clamped. Buffer and view constructors use
    /// this single observable conversion path for lengths and byte offsets.
    pub(crate) fn to_index_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<usize, InterpError> {
        let primitive = self.to_primitive(modules, value, ToPrimitiveHint::Number)?;
        let number = to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => unreachable!(),
        };
        let integer = if number.is_nan() || number == 0.0 {
            0.0
        } else {
            number.trunc()
        };
        if integer < 0.0
            || !integer.is_finite()
            || integer > 9_007_199_254_740_991.0
            || integer > usize::MAX as f64
        {
            return Err(InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string("index is outside the valid range")],
                "RangeError",
            )));
        }
        Ok(integer as usize)
    }

    /// ECMAScript ToPropertyKey (§7.1.2): Symbol keys are kept; everything else
    /// is ToPrimitive(hint=string) then ToString. Class computed names use this
    /// at definition time, so user conversion and abrupt completion cannot be
    /// deferred. Implemented on the shared `to_primitive` — no second semantics.
    pub(crate) fn to_property_key_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<Value, InterpError> {
        // ToPropertyKey 快路径:String/Symbol 已是属性键终态,恒等返回
        //(clone = GC 指针拷贝,零分配)。GetMember/SetProp 每次属性访问
        // 都经此处;此前对 String key 重新构造 JsString 是属性路径临时
        // GC 分配的最大头(实测 prop-dense 每轮 minor ~14k 个 107B 临时
        // 字符串)。Integer 不做恒等:下游(Object.groupBy 的 key 处理、
        // Proxy 转发等)存在"转换产物必为 String/Symbol"的窄契约,
        // 恒等会让 Integer 漏进这些路径(built-ins 8 项 pass→fail 实证)。
        match value.data() {
            ValueData::String(_) | ValueData::Symbol(_) | ValueData::Integer(_) => {
                return Ok(value)
            }
            _ => {}
        }
        let prim = self.to_primitive(modules, value, ToPrimitiveHint::String)?;
        if let ValueData::Symbol(_) = prim.data() {
            return Ok(prim);
        }
        Ok(Value::string(to_string_of_primitive(&prim)?))
    }

    /// Spec ToObject using the active realm's intrinsic wrapper prototypes.
    /// The borrow is contained entirely inside this leaf operation; callers
    /// never hold the Realm RefCell across observable user code.
    pub(crate) fn to_object_value(&self, value: &Value) -> Result<Value, InterpError> {
        crate::builtins::to_object(value, &self.ctx.realm.borrow())
    }

    // ---- operator implementations (all route through shared ToPrimitive) ----

    /// `+` (ECMA-262 §13.16.3): ToPrimitive(default) left then right; if either
    /// result is a String → ToString concat; else numeric — BigInt+BigInt adds,
    /// a BigInt/Number mix throws TypeError, otherwise ToNumber both and add.
    /// String-vs-numeric is decided AFTER both conversions, so the observable
    /// conversion order is strictly left→right.
    pub(crate) fn op_add(
        &mut self,
        modules: &BytecodeGraph<'_>,
        dst: u16,
        a_: u16,
        b_: u16,
    ) -> Result<(), InterpError> {
        let b = self.top().registers[b_ as usize].clone();
        let a = self.top().registers[a_ as usize].clone();
        // Primitive fast path: both operands already numeric (the dominant
        // loop-arithmetic shape) skips the ToPrimitive round-trips —
        // ToPrimitive of a primitive is an identity, so this is purely
        // saving two calls, two `Ok` wrappers and two value moves.
        let result = match (a.data(), b.data()) {
            (ValueData::Integer(_), ValueData::Integer(_))
            | (ValueData::Integer(_), ValueData::Number(_))
            | (ValueData::Number(_), ValueData::Integer(_))
            | (ValueData::Number(_), ValueData::Number(_)) => numeric_add(a, b),
            (ValueData::String(ls), ValueData::String(rs)) => {
                let mut units = Vec::with_capacity(ls.len() + rs.len());
                units.extend_from_slice(ls.code_units());
                units.extend_from_slice(rs.code_units());
                Value::string(js_runtime::value::JsString::from_code_units(units))
            }
            _ => self.add_slow(modules, a, b)?,
        };
        self.top().registers[dst as usize] = result;
        Ok(())
    }

    /// `+` for operands needing real ToPrimitive (objects/symbols/bigints or
    /// mixed string/numeric) — the observable conversion order stays
    /// strictly left→right.
    fn add_slow(
        &mut self,
        modules: &BytecodeGraph<'_>,
        a: Value,
        b: Value,
    ) -> Result<Value, InterpError> {
        let lp = self.to_primitive(modules, a, ToPrimitiveHint::Default)?;
        let rp = self.to_primitive(modules, b, ToPrimitiveHint::Default)?;
        if matches!(lp.data(), ValueData::String(_)) || matches!(rp.data(), ValueData::String(_))
        {
            let ls = to_js_string_of_primitive(&lp)?;
            let rs = to_js_string_of_primitive(&rp)?;
            let mut units = Vec::with_capacity(ls.len() + rs.len());
            units.extend_from_slice(ls.code_units());
            units.extend_from_slice(rs.code_units());
            Ok(Value::string(js_runtime::value::JsString::from_code_units(units)))
        } else {
            match (lp.data(), rp.data()) {
                (ValueData::BigInt(x), ValueData::BigInt(y)) => Ok(Value::bigint(x.add(y))),
                (ValueData::BigInt(_), _) | (_, ValueData::BigInt(_)) => {
                    Err(InterpError::Throw(type_error(
                        "cannot mix BigInt and other types",
                    )))
                }
                _ => Ok(numeric_add(
                    to_number_of_primitive(&lp)?,
                    to_number_of_primitive(&rp)?,
                )),
            }
        }
    }

    /// Numeric binary ops (Sub/Mul/Div/Mod/Exp/BitAnd/Or/Xor/Shl/Shr/Ushr):
    /// ToNumeric both (Symbol → TypeError). BigInt+BigInt computes via the
    /// matching BigInt method; a BigInt/Number mix throws TypeError; otherwise
    /// the pure Number/Integer leaf.
    pub(crate) fn op_numeric_binary(
        &mut self,
        modules: &BytecodeGraph<'_>,
        op: NumericBinOp,
        dst: u16,
        a_: u16,
        b_: u16,
    ) -> Result<(), InterpError> {
        let b = self.top().registers[b_ as usize].clone();
        let a = self.top().registers[a_ as usize].clone();
        let an = self.to_numeric(modules, a)?;
        let bn = self.to_numeric(modules, b)?;
        let result = match (an.data(), bn.data()) {
            (ValueData::BigInt(x), ValueData::BigInt(y)) => bigint_binop(op, x, y)?,
            (ValueData::BigInt(_), _) | (_, ValueData::BigInt(_)) => {
                return Err(InterpError::Throw(type_error(
                    "cannot mix BigInt and other types",
                )));
            }
            _ => op.leaf()(an, bn),
        };
        self.top().registers[dst as usize] = result;
        Ok(())
    }

    /// Numeric unary (Neg/Pos/BitNot): ToNumeric (Symbol → TypeError). BigInt
    /// negates / bitwise-nots in-kind; `+bigint` is ToNumber(bigint) → TypeError.
    pub(crate) fn op_numeric_unary(
        &mut self,
        modules: &BytecodeGraph<'_>,
        op: UnaryOp,
        dst: u16,
        src: u16,
    ) -> Result<(), InterpError> {
        let a = self.top().registers[src as usize].clone();
        let n = self.to_numeric(modules, a)?;
        let result = match n.data() {
            ValueData::BigInt(b) => match op {
                UnaryOp::Neg => Value::bigint(b.negated()),
                UnaryOp::BitNot => Value::bigint(b.bit_not()),
                UnaryOp::Pos => {
                    return Err(InterpError::Throw(type_error(
                        "cannot convert a BigInt to a number",
                    )))
                }
            },
            _ => op.leaf()(n),
        };
        self.top().registers[dst as usize] = result;
        Ok(())
    }

    /// `ToNumeric` opcode (§7.1.3): pop, run `to_numeric`, push. This is the
    /// SOLE conversion point for `++`/`--` — `compile_update` emits it right
    /// after the target load, so valueOf runs exactly once, here, and the
    /// postfix `Dup` that follows copies the converted primitive (1n) rather
    /// than the raw object. `Inc`/`Dec` then delta the value without
    /// re-converting.
    pub(crate) fn op_to_numeric(
        &mut self,
        modules: &BytecodeGraph<'_>,
        dst: u16,
        src: u16,
    ) -> Result<(), InterpError> {
        let a = self.top().registers[src as usize].clone();
        let n = self.to_numeric(modules, a)?;
        self.top().registers[dst as usize] = n;
        Ok(())
    }

    pub(crate) fn op_to_string(
        &mut self,
        modules: &BytecodeGraph<'_>,
        dst: u16,
        src: u16,
    ) -> Result<(), InterpError> {
        let value = self.top().registers[src as usize].clone();
        let primitive = self.to_primitive(modules, value, ToPrimitiveHint::String)?;
        self.top().registers[dst as usize] =
            Value::string(to_string_of_primitive(&primitive)?);
        Ok(())
    }

    /// `++`/`--` delta (§13.4.3 prefix / §13.4.4 postfix). The operand is
    /// ALREADY `ToNumeric`'d by the preceding `ToNumeric` opcode emitted by
    /// `compile_update` after the target load — so valueOf already ran exactly
    /// once there. This is a pure ±1/±1n step: it must NOT re-run `to_numeric`,
    /// which (for an object operand that reached here without the preceding
    /// `ToNumeric`) would call valueOf a *second* time. The BigInt unit is 1n;
    /// Number/Integer reuse `numeric_add`/`numeric_sub` so the Integer fast-path
    /// is identical to `n + 1`.
    pub(crate) fn op_update(
        &mut self,
        _modules: &BytecodeGraph<'_>,
        inc: bool,
        dst: u16,
        src: u16,
    ) -> Result<(), InterpError> {
        let n = self.top().registers[src as usize].clone();
        let result = match n.data() {
            ValueData::BigInt(b) => {
                let one = JsBigInt::from_i64(1);
                Value::bigint(if inc { b.add(&one) } else { b.sub(&one) })
            }
            _ => {
                if inc {
                    numeric_add(n, Value::integer(1))
                } else {
                    numeric_sub(n, Value::integer(1))
                }
            }
        };
        self.top().registers[dst as usize] = result;
        Ok(())
    }

    /// Relational comparison (Lt/Le/Gt/Ge) — §13.10.1 Abstract Relational
    /// Comparison (LeftFirst = true). ToPrimitive(number) left then right; if
    /// both results are String → lexicographic; else the numeric comparison.
    /// If either operand is a BigInt the comparison is BigInt-flavoured: a
    /// String on the other side is parsed by `StringToBigInt` (a failed parse
    /// is "incomparable" → `undefined` → false for all four directions, so
    /// `1n > "0e0"` is false), and a Number is compared by exact mathematical
    /// value (ℝ), so `1n < 2` is true. With no BigInt, both sides coerce to
    /// Number and compare as f64 (NaN → false).
    pub(crate) fn op_compare(
        &mut self,
        modules: &BytecodeGraph<'_>,
        dir: OrdDir,
        dst: u16,
        a_: u16,
        b_: u16,
    ) -> Result<(), InterpError> {
        let b = self.top().registers[b_ as usize].clone();
        let a = self.top().registers[a_ as usize].clone();
        // 数值快路径(阶段7):双方已是 Integer/Number 时,ToPrimitive 与
        // cmp_num 的相应 arm 都是恒等,直接比较。i32→f64 全保真,NaN 语义
        // 由 ord_apply_f64 保持(全部方向 false),与慢路径逐位等价。
        let result = match (a.data(), b.data()) {
            (ValueData::Integer(x), ValueData::Integer(y)) => {
                ord_apply_f64(*x as f64, *y as f64, dir)
            }
            (ValueData::Integer(x), ValueData::Number(y)) => ord_apply_f64(*x as f64, *y, dir),
            (ValueData::Number(x), ValueData::Integer(y)) => ord_apply_f64(*x, *y as f64, dir),
            (ValueData::Number(x), ValueData::Number(y)) => ord_apply_f64(*x, *y, dir),
            _ => {
                let lp = self.to_primitive(modules, a, ToPrimitiveHint::Number)?;
                let rp = self.to_primitive(modules, b, ToPrimitiveHint::Number)?;
                if matches!(lp.data(), ValueData::String(_))
                    && matches!(rp.data(), ValueData::String(_))
                {
                    let (ValueData::String(left), ValueData::String(right)) = (lp.data(), rp.data()) else {
                        unreachable!("both relational operands were checked as strings")
                    };
                    ord_apply(js_string_cmp(left, right), dir)
                } else {
                    let big_mode = matches!(lp.data(), ValueData::BigInt(_))
                        || matches!(rp.data(), ValueData::BigInt(_));
                    let nx = cmp_num(&lp, big_mode)?;
                    let ny = cmp_num(&rp, big_mode)?;
                    ord_cmp(&nx, &ny, dir)
                }
            }
        };
        self.top().registers[dst as usize] = Value::boolean(result);
        Ok(())
    }

    /// OrdinaryHasInstance without invoking user code. The realm installs
    /// @@hasInstance on its Function.prototype as non-writable and
    /// non-configurable. Only this exact prototype and an unshadowed lookup
    /// can skip GetMethod. No result survives a single instruction.
    pub(super) fn ordinary_instanceof(&self, object: &Value, constructor: &Value) -> Option<bool> {
        let function = constructor.as_function()?;
        if !counted::unwrapped(&function, self.realm_id) {
            return None;
        }
        let data = function.object.borrow();
        if !Gc::ptr_eq(
            obj_as_object(data.proto.as_ref()?)?,
            obj_as_object(&self.function_prototype()?)?,
        ) || (!data.symbol_properties.is_empty()
            && data.symbol_properties.contains_key(&js_runtime::value::JsSymbol::has_instance().id))
        {
            return None;
        }
        if !is_object_value(object) {
            return Some(false);
        }
        let PropertyDescriptor::Data { value, .. } = data.properties.get("prototype")? else {
            return None;
        };
        let target = obj_as_object(value)?;
        let mut current = object.clone();
        for _ in 0..8 {
            let next = {
                let node = obj_as_object(&current)?.borrow();
                if node.proxy().is_some() {
                    return None;
                }
                let Some(parent) = node.proto.as_ref().filter(|p| !p.is_null()) else {
                    return Some(false);
                };
                if Gc::ptr_eq(obj_as_object(parent)?, target) {
                    return Some(true);
                }
                parent.clone()
            };
            current = next;
        }
        None
    }

    /// InstanceofOperator, including the observable @@hasInstance hook and
    /// OrdinaryHasInstance fallback.
    pub(crate) fn instanceof_operator(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        constructor: &Value,
    ) -> Result<bool, InterpError> {
        if let Some(result) = self.ordinary_instanceof(object, constructor) {
            return Ok(result);
        }
        if !is_object_value(constructor) {
            return Err(InterpError::Throw(type_error(
                "right-hand side of 'instanceof' is not an object",
            )));
        }

        let has_instance = self.get_property_value(
            modules,
            constructor,
            &Value::symbol(js_runtime::value::JsSymbol::has_instance()),
            constructor,
        )?;
        if !has_instance.is_nullish() {
            if !has_instance.is_function() {
                return Err(InterpError::Throw(type_error(
                    "@@hasInstance is not callable",
                )));
            }
            let result = self.call_value(
                modules,
                has_instance,
                vec![object.clone()],
                constructor.clone(),
            )?;
            return Ok(result.to_boolean());
        }

        let Some(function) = constructor.as_function() else {
            return Err(InterpError::Throw(type_error(
                "right-hand side of 'instanceof' is not callable",
            )));
        };
        if let Some(bound_target) = function.bound_target.as_deref() {
            return self.instanceof_operator(modules, object, bound_target);
        }
        // OrdinaryHasInstance returns false for a primitive before observing
        // C.prototype.
        if !is_object_value(object) {
            return Ok(false);
        }

        let prototype = self.get_property_value(
            modules,
            constructor,
            &Value::string("prototype"),
            constructor,
        )?;
        let Some(target) = obj_as_object(&prototype).cloned() else {
            return Err(InterpError::Throw(type_error(
                "Function has non-object prototype in instanceof check",
            )));
        };
        let mut current = object.clone();
        loop {
            current = self.get_prototype_of_value(modules, &current)?;
            if current.is_null() {
                return Ok(false);
            }
            let Some(candidate) = obj_as_object(&current) else {
                return Err(InterpError::Internal(
                    "GetPrototypeOf returned a non-object, non-null value".into(),
                ));
            };
            if Gc::ptr_eq(candidate, &target) {
                return Ok(true);
            }
        }
    }

    /// `==` — §7.2.14 Abstract Equality Comparison. Object-vs-primitive uses the
    /// `default` hint (so `Date` may differ from a plain number). Does NOT throw
    /// for Symbol-vs-other-type (→ false); throws only if a user conversion does.
    pub(crate) fn op_eq_loose(
        &mut self,
        modules: &BytecodeGraph<'_>,
        dst: u16,
        a_: u16,
        b_: u16,
    ) -> Result<(), InterpError> {
        let b = self.top().registers[b_ as usize].clone();
        let a = self.top().registers[a_ as usize].clone();
        let r = self.abstract_eq(modules, a, b)?;
        self.top().registers[dst as usize] = Value::boolean(r);
        Ok(())
    }

    /// `??` 的非短路二元形态（两侧均已求值；短路语义由编译器的
    /// JumpIfNullish 完成）。a=dst, b=lhs, c=rhs。
    pub(crate) fn op_eq_nullish_coal(
        &mut self,
        dst: u16,
        b_: u16,
        c_: u16,
    ) -> Result<(), InterpError> {
        let rhs = self.top().registers[c_ as usize].clone();
        let lhs = self.top().registers[b_ as usize].clone();
        let v = if lhs.is_nullish() { rhs } else { lhs };
        self.top().registers[dst as usize] = v;
        Ok(())
    }

    /// Recursive §7.2.14. Each branch strictly reduces object-ness or type
    /// count, so it always terminates.
    pub(crate) fn abstract_eq(
        &mut self,
        modules: &BytecodeGraph<'_>,
        a: Value,
        b: Value,
    ) -> Result<bool, InterpError> {
        let (ta, tb) = (type_tag(a.data()), type_tag(b.data()));
        if ta == tb {
            return Ok(eq_strict(a, b));
        }
        if (a.is_nullish() && b.is_html_dda()) || (b.is_nullish() && a.is_html_dda()) {
            return Ok(true);
        }
        if matches!(
            (ta, tb),
            (TypeTag::Null, TypeTag::Undefined) | (TypeTag::Undefined, TypeTag::Null)
        ) {
            return Ok(true);
        }
        match (ta, tb) {
            // BigInt vs Number: exact mathematical-value compare (a finite
            // integer Number reduces to its exact BigInt, so 2n**53n+1n ==
            // 2**53 is false; NaN/Infinity/non-integer → not equal).
            (TypeTag::BigInt, TypeTag::Number) => Ok(bigint_eq_number(&a, num_f64(&b))),
            (TypeTag::Number, TypeTag::BigInt) => Ok(bigint_eq_number(&b, num_f64(&a))),
            // BigInt vs String: §7.2.14 — `bigint == StringToBigInt(string)`.
            // A failed parse is NaN, so the comparison is false (1n == "1e0"
            // is false; 1n == "1" is true via the BigInt-BigInt recursion).
            (TypeTag::BigInt, TypeTag::String) => {
                if let ValueData::String(s) = b.data() {
                    match JsBigInt::parse(s.as_str()) {
                        Some(sb) => self.abstract_eq(modules, a, Value::bigint(sb)),
                        None => Ok(false),
                    }
                } else {
                    Ok(false)
                }
            }
            (TypeTag::String, TypeTag::BigInt) => {
                if let ValueData::String(s) = a.data() {
                    match JsBigInt::parse(s.as_str()) {
                        Some(sa) => self.abstract_eq(modules, Value::bigint(sa), b),
                        None => Ok(false),
                    }
                } else {
                    Ok(false)
                }
            }
            // BigInt vs Boolean: ToNumber the boolean, recurse BigInt-Number.
            (TypeTag::BigInt, TypeTag::Boolean) => {
                self.abstract_eq(modules, a, to_number_of_primitive(&b)?)
            }
            (TypeTag::Boolean, TypeTag::BigInt) => {
                self.abstract_eq(modules, to_number_of_primitive(&a)?, b)
            }
            (TypeTag::Number, TypeTag::String) => {
                self.abstract_eq(modules, a, to_number_of_primitive(&b)?)
            }
            (TypeTag::String, TypeTag::Number) => {
                self.abstract_eq(modules, to_number_of_primitive(&a)?, b)
            }
            (TypeTag::Boolean, _) => self.abstract_eq(modules, to_number_of_primitive(&a)?, b),
            (_, TypeTag::Boolean) => self.abstract_eq(modules, a, to_number_of_primitive(&b)?),
            (TypeTag::Object, _) if is_primitive_tag(tb) => {
                let ap = self.to_primitive(modules, a, ToPrimitiveHint::Default)?;
                self.abstract_eq(modules, ap, b)
            }
            (_, TypeTag::Object) if is_primitive_tag(ta) => {
                let bp = self.to_primitive(modules, b, ToPrimitiveHint::Default)?;
                self.abstract_eq(modules, a, bp)
            }
            // Symbol-vs-other-type, etc. → false (no throw).
            _ => Ok(false),
        }
    }

}



/// The ToPrimitive hint (ECMA-262 §7.1.1): drives OrdinaryToPrimitive's method
/// trial order and the argument passed to `@@toPrimitive`. `Default` only
/// arises for `==` and `+` (where Date overrides it to behave as String).
#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum ToPrimitiveHint {
    Number,
    String,
    Default,
}

/// A non-primitive value (object/function/generator) — one ToPrimitive must
/// actually convert via user code.
pub(crate) fn is_object_like(v: &ValueData) -> bool {
    matches!(
        v,
        ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(..)
    )
}

/// ECMA-262 §7.1.4 ToNumber restricted to a PRIMITIVE value (the caller has
/// already run ToPrimitive). Symbol/BigInt → TypeError (BigInt-to-Number is
/// forbidden; Symbol-to-Number throws). String parses via `parse_str_to_number`.
pub(crate) fn to_number_of_primitive(prim: &Value) -> Result<Value, InterpError> {
    Ok(match prim.data() {
        ValueData::Integer(_) | ValueData::Number(_) => prim.clone(),
        ValueData::Boolean(b) => Value::integer(if *b { 1 } else { 0 }),
        ValueData::Null => Value::integer(0),
        ValueData::Undefined => Value::number(f64::NAN),
        ValueData::String(_) => parse_str_to_number(prim),
        ValueData::Symbol(_) => {
            return Err(InterpError::Throw(type_error(
                "cannot convert a Symbol to a number",
            )))
        }
        ValueData::BigInt(_) => {
            return Err(InterpError::Throw(type_error(
                "cannot convert a BigInt to a number",
            )))
        }
        // Unreachable: ToPrimitive always yields a primitive before this runs.
        _ => Value::number(f64::NAN),
    })
}

/// ECMA-262 §7.1.12 ToString restricted to a PRIMITIVE value. Symbol →
/// TypeError (the reachable gate); other primitives use the pure `to_string`.
pub(crate) fn to_string_of_primitive(prim: &Value) -> Result<String, InterpError> {
    match prim.data() {
        ValueData::Symbol(_) => Err(InterpError::Throw(type_error(
            "cannot convert a Symbol to a string",
        ))),
        _ => Ok(to_string(prim)),
    }
}

pub(crate) fn to_js_string_of_primitive(
    primitive: &Value,
) -> Result<js_runtime::value::JsString, InterpError> {
    match primitive.data() {
        ValueData::String(value) => Ok(value.clone()),
        _ => to_string_of_primitive(primitive).map(js_runtime::value::JsString::from),
    }
}

/// Shared String→Number parse (ECMA-262 §7.1.4.1 StringToNumber): trim; `""`→0;
/// optional sign; `Infinity`/`±Infinity`; HexInteger (`0x`), OctalInteger (`0o`),
/// BinaryInteger (`0b`); else StrDecimalLiteral (`f64::parse`). A radix literal
/// is accumulated into an `f64` digit-by-digit so it has no integer-width cap
/// (huge values lose precision to the nearest double, matching `ToNumber` on a
/// Number type). Favouring an Integer result when integral keeps the `Integer`
/// fast-path. Used by ToNumber AND the `Number()` builtin so the two never
/// diverge.
pub(crate) fn parse_str_to_number(v: &Value) -> Value {
    let ValueData::String(s) = v.data() else {
        return Value::number(f64::NAN);
    };
    // StringToNumber trims §11.2 `StrWhiteSpace` (WhiteSpace ∪
    // LineTerminator). Rust's `str::trim` both over-accepts (it admits U+0085,
    // which is NOT an ECMAScript whitespace char → `Number("\u{0085}")` must be
    // NaN) and under-accepts (it leaves U+FEFF / BOM, which IS one). The shared
    // precise predicate matches the lexer exactly. An empty result is `+0`.
    let t = s.trim_matches(js_runtime::value::is_str_white_space);
    if t.is_empty() {
        return Value::integer(0);
    }
    // StringToNumber's `StringNumericLiteral` carries NO leading sign outside
    // `StrDecimalLiteral`, so the sign belongs only to the decimal/Infinity
    // forms — `"-0x10"` is NaN. The radix prefixes therefore match only a bare
    // (sign-less) body; a signed body ("-0x10", "+Infinity") falls through to
    // `f64` parsing, which rejects the radix form as NaN and accepts signed
    // Infinity/decimal literals directly.
    let n = if let Some(digits) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        match parse_radix_digits(digits, 16) {
            Some(n) => n,
            None => return Value::number(f64::NAN),
        }
    } else if let Some(digits) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        match parse_radix_digits(digits, 8) {
            Some(n) => n,
            None => return Value::number(f64::NAN),
        }
    } else if let Some(digits) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        match parse_radix_digits(digits, 2) {
            Some(n) => n,
            None => return Value::number(f64::NAN),
        }
    } else {
        // Rust accepts case-insensitive `inf` / `infinity`; ECMAScript's
        // StringNumericLiteral admits only the exact `Infinity` spelling
        // (optionally preceded by `+` or `-`).
        let unsigned = t
            .strip_prefix('+')
            .or_else(|| t.strip_prefix('-'))
            .unwrap_or(t);
        if unsigned.eq_ignore_ascii_case("infinity") && unsigned != "Infinity"
            || unsigned.eq_ignore_ascii_case("inf")
        {
            return Value::number(f64::NAN);
        }
        match t.parse::<f64>() {
            Ok(n) => n,
            Err(_) => return Value::number(f64::NAN),
        }
    };
    // -0 must survive: `Number("-0")` is observably −0 (SameValue(+0, −0) is
    // false), and the Integer representation cannot encode its sign.
    if n == 0.0 {
        Value::number(n)
    } else if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 {
        Value::integer(n as i32)
    } else {
        Value::number(n)
    }
}

/// Accumulate `digits` (in the given `radix`) into an `f64` with no integer cap;
/// returns `None` on any digit outside the radix or an empty body (the literal
/// grammar requires at least one digit after the prefix).
pub(crate) fn parse_radix_digits(digits: &str, radix: u32) -> Option<f64> {
    if digits.is_empty() {
        return None;
    }
    let radix_f = radix as f64;
    let mut acc = 0.0_f64;
    for c in digits.chars() {
        let d = c.to_digit(radix)?;
        acc = acc * radix_f + d as f64;
    }
    Some(acc)
}

pub(crate) fn as_f64(v: &ValueData) -> Option<f64> {
    match v {
        ValueData::Number(n) => Some(*n),
        ValueData::Integer(i) => Some(*i as f64),
        ValueData::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
        ValueData::Null => Some(0.0),
        ValueData::Undefined => Some(f64::NAN),
        _ => None,
    }
}

pub(crate) fn num_value(v: Value) -> Value {
    match v.data().clone() {
        ValueData::Integer(i) => Value::integer(i),
        ValueData::Number(n) => Value::number(n),
        other => match as_f64(&other) {
            Some(n) if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 => {
                Value::integer(n as i32)
            }
            Some(n) => Value::number(n),
            None => Value::number(f64::NAN),
        },
    }
}

/// Numeric `+` leaf: operates on already-coerced Number/Integer inputs (the
/// string-vs-numeric decision is made in `op_add`, which calls this only on the
/// numeric branch). Integer fast-path, else f64 add.
pub(crate) fn numeric_add(a: Value, b: Value) -> Value {
    add_numbers(&a, &b)
}

#[inline]
pub(crate) fn add_numbers(a: &Value, b: &Value) -> Value {
    if let (Some(x), Some(y)) = (as_int(a), as_int(b)) {
        if let Some(z) = x.checked_add(y) {
            return Value::integer(z);
        }
    }
    Value::number(num_f64(a) + num_f64(b))
}

pub(crate) fn numeric_sub(a: Value, b: Value) -> Value {
    if let (Some(x), Some(y)) = (as_int(&a), as_int(&b)) {
        if let Some(z) = x.checked_sub(y) {
            return Value::integer(z);
        }
    }
    Value::number(num_f64(&a) - num_f64(&b))
}

pub(crate) fn numeric_mul(a: Value, b: Value) -> Value {
    if let (Some(x), Some(y)) = (as_int(&a), as_int(&b)) {
        if let Some(z) = x.checked_mul(y) {
            // An exact integer product still needs the IEEE sign of zero.
            if z == 0 && (x < 0 || y < 0) {
                return Value::number(-0.0);
            }
            return Value::integer(z);
        }
    }
    Value::number(num_f64(&a) * num_f64(&b))
}

pub(crate) fn numeric_div(a: Value, b: Value) -> Value {
    Value::number(num_f64(&a) / num_f64(&b))
}

pub(crate) fn numeric_rem(a: Value, b: Value) -> Value {
    Value::number(num_f64(&a) % num_f64(&b))
}

pub(crate) fn numeric_pow(a: Value, b: Value) -> Value {
    let base = num_f64(&a);
    let exponent = num_f64(&b);
    if base.abs() == 1.0 && exponent.is_infinite() {
        Value::number(f64::NAN)
    } else {
        Value::number(base.powf(exponent))
    }
}

#[inline]
pub(crate) fn as_int(v: &Value) -> Option<i32> {
    match v.data() {
        ValueData::Integer(i) => Some(*i),
        ValueData::Number(n) => {
            // Same exact round trip as the native register store, including -0.
            let i = *n as i32;
            (f64::from(i).to_bits() == n.to_bits()).then_some(i)
        }
        _ => None,
    }
}

pub(crate) fn num_f64(v: &Value) -> f64 {
    as_f64(v.data()).unwrap_or(f64::NAN)
}

pub(crate) fn bitand(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a) & to_int32(&b))
}

pub(crate) fn bitor(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a) | to_int32(&b))
}

pub(crate) fn bitxor(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a) ^ to_int32(&b))
}

pub(crate) fn shl(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a).wrapping_shl((to_uint32(&b) & 31) as u32))
}

pub(crate) fn shr(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a).wrapping_shr((to_uint32(&b) & 31) as u32))
}

pub(crate) fn ushr(a: Value, b: Value) -> Value {
    let result = to_uint32(&a).wrapping_shr(to_uint32(&b) & 31);
    if result <= i32::MAX as u32 {
        Value::integer(result as i32)
    } else {
        Value::number(result as f64)
    }
}

#[inline]
pub(crate) fn to_int32(v: &Value) -> i32 {
    to_uint32(v) as i32
}

#[inline]
pub(crate) fn to_uint32(v: &Value) -> u32 {
    match v.data() {
        ValueData::Integer(n) => *n as u32,
        ValueData::Number(n) => number_word(*n),
        _ => number_word(num_f64(v)),
    }
}

pub(crate) use js_runtime::numeric::number_word;

pub(crate) fn neg(a: Value) -> Value {
    match a.data() {
        // Unary minus of +0 is the observably distinct Number -0. The Integer
        // representation cannot encode its sign, so leave the fast path for
        // every other exactly-negatable i32 only.
        ValueData::Integer(0) => Value::number(-0.0),
        ValueData::Integer(i) => i
            .checked_neg()
            .map(Value::integer)
            .unwrap_or_else(|| Value::number(-(*i as f64))),
        _ => Value::number(-num_f64(&a)),
    }
}

pub(crate) fn pos(a: Value) -> Value {
    num_value(a)
}

pub(crate) fn bitnot(a: Value) -> Value {
    Value::integer(!to_int32(&a))
}

pub(crate) fn typeof_(a: Value) -> Value {
    let s = match a.data() {
        ValueData::Undefined => "undefined",
        ValueData::Null => "object",
        ValueData::Boolean(_) => "boolean",
        ValueData::Number(_) | ValueData::Integer(_) => "number",
        ValueData::String(_) => "string",
        ValueData::Function(..) if a.is_html_dda() => "undefined",
        ValueData::Function(..) => "function",
        ValueData::Symbol(_) => "symbol",
        ValueData::BigInt(_) => "bigint",
        ValueData::Object(_) => "object",
        ValueData::Generator(..) => "object",
    };
    Value::string(s)
}

pub(crate) fn eq_strict(a: Value, b: Value) -> bool {
    eq_strict_ref(&a, &b)
}

#[inline]
pub(crate) fn eq_strict_ref(a: &Value, b: &Value) -> bool {
    use ValueData::*;
    match (a.data(), b.data()) {
        (Integer(x), Integer(y)) => x == y,
        (Integer(x), Number(y)) => (*x as f64) == *y,
        (Number(x), Integer(y)) => *x == (*y as f64),
        (Number(x), Number(y)) => x == y,
        (String(x), String(y)) => x == y,
        (Boolean(x), Boolean(y)) => x == y,
        (Null, Null) | (Undefined, Undefined) => true,
        (Object(x), Object(y)) => Gc::ptr_eq(x, y),
        (Function(xo), Function(yo)) => {
            Gc::ptr_eq(&unsafe { xo.as_immutable() }.object, &unsafe { yo.as_immutable() }.object)
        }
        (Generator(x), Generator(y)) => Gc::ptr_eq(x, y),
        (Symbol(x), Symbol(y)) => x.id == y.id,
        (BigInt(x), BigInt(y)) => **x == **y,
        (Symbol(_), _) | (_, Symbol(_)) => false,
        _ => false,
    }
}

/// Direction for `op_compare` (Lt/Le/Gt/Ge). One body owns the both-String +
/// NaN semantics for all four relational operators.
#[derive(Copy, Clone)]
pub(crate) enum OrdDir {
    Lt,
    Le,
    Gt,
    Ge,
}

/// The ECMAScript "Type" of a value for the abstract equality/relational
/// algorithms (Integer and Number collapse to Number).
#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum TypeTag {
    Undefined,
    Null,
    Boolean,
    Number,
    String,
    Symbol,
    BigInt,
    Object,
}

pub(crate) fn type_tag(v: &ValueData) -> TypeTag {
    use ValueData::*;
    match v {
        Undefined => TypeTag::Undefined,
        Null => TypeTag::Null,
        Boolean(_) => TypeTag::Boolean,
        Integer(_) | Number(_) => TypeTag::Number,
        String(_) => TypeTag::String,
        Symbol(_) => TypeTag::Symbol,
        BigInt(_) => TypeTag::BigInt,
        Object(_) | Function(..) | Generator(..) => TypeTag::Object,
    }
}

/// Whether a TypeTag is a "primitive other than null/undefined/boolean/object"
/// — the set an object operand of `==` is converted against.
pub(crate) fn is_primitive_tag(t: TypeTag) -> bool {
    matches!(
        t,
        TypeTag::Number | TypeTag::String | TypeTag::Symbol | TypeTag::BigInt
    )
}

/// Which numeric binary operator an opcode selects. Drives both the pure
/// Number/Integer leaf and the matching BigInt method, so `op_numeric_binary`
/// handles both numeric types in one dispatch.
#[derive(Copy, Clone)]
pub(crate) enum NumericBinOp {
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
}

/// Which unary numeric operator (Neg/Pos/BitNot). `op_numeric_unary` uses the
/// pure Number/Integer leaf for non-BigInt operands and the matching BigInt
/// method (Pos → TypeError) otherwise.
#[derive(Copy, Clone)]
pub(crate) enum UnaryOp {
    Neg,
    Pos,
    BitNot,
}

/// Apply a binary op to two BigInts, raising the spec error for the
/// out-of-range cases: division by zero → RangeError, `>>>` → TypeError.
pub(crate) fn bigint_binop(op: NumericBinOp, x: &JsBigInt, y: &JsBigInt) -> Result<Value, InterpError> {
    use NumericBinOp::*;
    let result = match op {
        Sub => x.sub(y),
        Mul => x.mul(y),
        Exp => x
            .pow(y)
            .ok_or_else(|| InterpError::Throw(range_error("exponent must be non-negative")))?,
        BitAnd => x.bit_and(y),
        BitOr => x.bit_or(y),
        BitXor => x.bit_xor(y),
        Shl => x
            .shl(y)
            .ok_or_else(|| InterpError::Throw(range_error("shift amount out of range")))?,
        Shr => x
            .shr(y)
            .ok_or_else(|| InterpError::Throw(range_error("shift amount out of range")))?,
        Ushr => {
            return Err(InterpError::Throw(type_error(
                "BigInts have no unsigned right shift; use '>>' instead",
            )))
        }
        Div => x
            .div_rem(y)
            .map(|(q, _)| q)
            .ok_or_else(|| InterpError::Throw(range_error("division by zero")))?,
        Mod => x
            .div_rem(y)
            .map(|(_, r)| r)
            .ok_or_else(|| InterpError::Throw(range_error("division by zero")))?,
    };
    Ok(Value::bigint(result))
}

/// `bigint == y` where `y` is an f64 Number. The Number is reduced to its
/// EXACT integer value (mantissa × 2^exponent) and compared against the BigInt,
/// so `2n**53n + 1n == 2**53` is correctly `false` (no f64 rounding). NaN /
/// ±Infinity / non-integer Numbers are never equal to a BigInt.
pub(crate) fn bigint_eq_number(bigint_value: &Value, y: f64) -> bool {
    let ValueData::BigInt(b) = bigint_value.data() else {
        return false;
    };
    if y.is_nan() || y.is_infinite() || y.fract() != 0.0 {
        return false;
    }
    if y == 0.0 {
        return b.is_zero();
    }
    **b == integer_f64_to_bigint(y)
}

/// Reduce a finite, integer-valued f64 to its EXACT BigInt value by decomposing
/// it into `mantissa * 2^exponent` (the IEEE-754 fields). The exponent shift is
/// bounded by the f64 range, so this never overflows — EXCEPT `±0`, whose
/// all-zero bit pattern has `exp_raw = -1023` (so `1 << -e` would be `1 <<
/// 1075`); reduce zero directly.
pub(crate) fn integer_f64_to_bigint(y: f64) -> JsBigInt {
    if y == 0.0 {
        return JsBigInt::zero();
    }
    let neg = y.is_sign_negative();
    let bits = y.to_bits();
    let exp_raw = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let mant = (bits & 0xffff_ffff_fffff) as i64 | (1i64 << 52); // value = mant * 2^(exp_raw - 52)
    let e = exp_raw - 52;
    let m = JsBigInt::from_i64(mant);
    let val = if e >= 0 {
        m.shl(&JsBigInt(e.to_string())).unwrap_or(m)
    } else {
        // |self| divisible by 2^-e for an integer-valued f64, so the quotient is exact.
        let divisor = JsBigInt::from_i64(1i64 << -e);
        m.div_rem(&divisor).map(|(q, _)| q).unwrap_or(m)
    };
    if neg {
        val.negated()
    } else {
        val
    }
}

/// Map a lexicographic `Ordering` to a relational boolean per `OrdDir`.
pub(crate) fn ord_apply(o: std::cmp::Ordering, dir: OrdDir) -> bool {
    use std::cmp::Ordering::*;
    match dir {
        OrdDir::Lt => o == Less,
        OrdDir::Le => o != Greater,
        OrdDir::Gt => o == Greater,
        OrdDir::Ge => o != Less,
    }
}

/// ECMAScript String ordering compares UTF-16 code units, not UTF-8 bytes or
/// Unicode scalar values.
pub(crate) fn js_string_cmp(left: &JsString, right: &JsString) -> std::cmp::Ordering {
    left.code_units().cmp(right.code_units())
}

/// Map an f64 comparison to a relational boolean per `OrdDir` (NaN makes all
/// four return false — exactly the spec's `undefined` outcome).
pub(crate) fn ord_apply_f64(x: f64, y: f64, dir: OrdDir) -> bool {
    match dir {
        OrdDir::Lt => x < y,
        OrdDir::Le => x <= y,
        OrdDir::Gt => x > y,
        OrdDir::Ge => x >= y,
    }
}

/// A post-`ToPrimitive` operand reduced to its relational-comparison value.
/// `Incomparable` is the spec's `undefined` outcome (a `StringToBigInt` parse
/// failure): it makes every direction of the comparison `false`.
pub(crate) enum CmpNum {
    Big(JsBigInt),
    Num(f64),
    Incomparable,
}

/// Coerce a (already-`ToPrimitive`) operand to its `CmpNum`. In `big_mode` a
/// String parses via `StringToBigInt` (`JsBigInt::parse`); a failed parse yields
/// `Incomparable`. Without a BigInt in play, Strings and Booleans coerce via
/// ToNumber; a Symbol throws (it is never a valid numeric operand).
pub(crate) fn cmp_num(v: &Value, big_mode: bool) -> Result<CmpNum, InterpError> {
    Ok(match v.data() {
        ValueData::BigInt(b) => CmpNum::Big(js_runtime::value::bigint_ref(b).clone()),
        ValueData::Number(n) => CmpNum::Num(*n),
        ValueData::Integer(i) => CmpNum::Num(*i as f64),
        ValueData::String(s) => {
            if big_mode {
                match JsBigInt::parse(s.as_str()) {
                    Some(b) => CmpNum::Big(b),
                    None => CmpNum::Incomparable,
                }
            } else {
                CmpNum::Num(num_f64(&parse_str_to_number(v)))
            }
        }
        ValueData::Boolean(b) => CmpNum::Num(if *b { 1.0 } else { 0.0 }),
        ValueData::Null => CmpNum::Num(0.0),
        ValueData::Undefined => CmpNum::Num(f64::NAN),
        ValueData::Symbol(_) => {
            return Err(InterpError::Throw(type_error(
                "cannot convert a Symbol to a number",
            )))
        }
        _ => CmpNum::Num(f64::NAN),
    })
}

/// Reduce a relational comparison of two `CmpNum`s to the operator's boolean.
/// `Incomparable`/`NaN` → false (the spec `undefined`) for all four directions;
/// BigInt-vs-Number compares by exact mathematical value (ℝ) via
/// `cmp_big_number`.
pub(crate) fn ord_cmp(x: &CmpNum, y: &CmpNum, dir: OrdDir) -> bool {
    match (x, y) {
        (CmpNum::Incomparable, _) | (_, CmpNum::Incomparable) => false,
        (CmpNum::Big(a), CmpNum::Big(b)) => ord_apply(a.cmp_signed(b), dir),
        (CmpNum::Num(a), CmpNum::Num(b)) => ord_apply_f64(*a, *b, dir),
        (CmpNum::Big(a), CmpNum::Num(b)) => ord_apply_opt(cmp_big_number(a, *b), dir),
        (CmpNum::Num(a), CmpNum::Big(b)) => {
            ord_apply_opt(cmp_big_number(b, *a).map(|o| o.reverse()), dir)
        }
    }
}

/// Apply an `Option<Ordering>` (None = `undefined`, → false for every dir).
pub(crate) fn ord_apply_opt(o: Option<std::cmp::Ordering>, dir: OrdDir) -> bool {
    match o {
        Some(ord) => ord_apply(ord, dir),
        None => false,
    }
}

/// Compare a BigInt against a Number by exact mathematical value (ℝ), the
/// §13.10.1 mixed-type outcome. `NaN` → None (`undefined`). A finite integer
/// Number reduces to its exact BigInt for a precise comparison (so
/// `2n**53n+1n < 2**53` is false); a non-integer Number compares as f64 (a
/// BigInt reduced to f64 — lossy only past 2^53, where a non-integer Number
/// cannot land). ±∞ compare against the BigInt's sign as expected.
pub(crate) fn cmp_big_number(b: &JsBigInt, n: f64) -> Option<std::cmp::Ordering> {
    if n.is_nan() {
        None
    } else if n.is_infinite() {
        Some(if n > 0.0 {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        })
    } else if n.fract() == 0.0 {
        Some(b.cmp_signed(&integer_f64_to_bigint(n)))
    } else {
        b.to_f64().partial_cmp(&n)
    }
}

pub(crate) fn is_truthy(v: &Value) -> bool {
    v.to_boolean()
}

pub(crate) fn is_falsy(v: &Value) -> bool {
    !v.to_boolean()
}

pub(crate) fn to_string(v: &Value) -> String {
    match v.data() {
        ValueData::Undefined => "undefined".to_string(),
        ValueData::Null => "null".to_string(),
        ValueData::Boolean(b) => b.to_string(),
        ValueData::Integer(i) => i.to_string(),
        ValueData::Number(n) => format_number(*n),
        ValueData::String(s) => s.as_str().to_string(),
        ValueData::Symbol(symbol) => format!(
            "Symbol({})",
            symbol.description_text().as_deref().unwrap_or_default().to_string()
        ),
        ValueData::BigInt(b) => b.0.clone(),
        ValueData::Generator(g) => {
            let tag = if g.borrow().is_async {
                "AsyncGenerator"
            } else {
                "Generator"
            };
            format!("[object {tag}]")
        }
        ValueData::Object(o) => {
            let b = o.borrow();
            if b.is_exotic_array() {
                // Array.prototype.toString === join(",") of elements. Dense
                // arrays read straight from the element vector; dictionary
                // arrays walk `properties` (holes/absent join as "").
                if let Some(elements) = b.elements.as_deref() {
                    let parts: Vec<String> = elements
                        .iter()
                        .map(|e| {
                            if e.is_array_hole() || e.is_null() || e.is_undefined() {
                                String::new()
                            } else {
                                to_string(e)
                            }
                        })
                        .collect();
                    drop(b);
                    return parts.join(",");
                }
                let len = b
                    .properties
                    .get("length")
                    .and_then(|d| match d {
                        js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                            match value.data() {
                                ValueData::Integer(i) => Some(*i as usize),
                                ValueData::Number(n) => Some(*n as usize),
                                _ => None,
                            }
                        }
                        _ => None,
                    })
                    .unwrap_or(0);
                let parts: Vec<String> = (0..len)
                    .map(|i| {
                        let e = b
                            .properties
                            .get(&i.to_string())
                            .and_then(|d| match d {
                                js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                                    Some(value.clone())
                                }
                                _ => None,
                            })
                            .unwrap_or_else(Value::undefined);
                        if e.is_null() || e.is_undefined() {
                            String::new()
                        } else {
                            to_string(&e)
                        }
                    })
                    .collect();
                drop(b);
                parts.join(",")
            } else {
                // Standard errors carry their type in the non-reflectable
                // class brand; `name` and the default empty `message` live on
                // their prototype. Only an explicit message is an own
                // property. Legacy/user error-like objects retain the own
                // `name` + `message` fallback below.
                if b.class.ends_with("Error") {
                    let name = b.class.to_string();
                    let message =
                        b.properties
                            .get("message")
                            .and_then(|descriptor| match descriptor {
                                js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                                    Some(to_string(value))
                                }
                                _ => None,
                            });
                    drop(b);
                    return match message {
                        Some(message) if !message.is_empty() => format!("{name}: {message}"),
                        _ => name,
                    };
                }
                let (name_v, msg_v) = {
                    let nv = b.properties.get("name").and_then(|d| match d {
                        js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                            Some(value.clone())
                        }
                        _ => None,
                    });
                    let mv = b.properties.get("message").and_then(|d| match d {
                        js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                            Some(value.clone())
                        }
                        _ => None,
                    });
                    (nv, mv)
                };
                drop(b);
                match (name_v, msg_v) {
                    (Some(nv), Some(mv)) => {
                        let n = to_string(&nv);
                        let m = to_string(&mv);
                        if n.ends_with("Error") {
                            if m.is_empty() {
                                n
                            } else {
                                format!("{}: {}", n, m)
                            }
                        } else {
                            "[object Object]".to_string()
                        }
                    }
                    _ => "[object Object]".to_string(),
                }
            }
        }
        _ => "[object Object]".to_string(),
    }
}

pub(crate) use js_runtime::value::number_to_string as format_number;

impl ToPrimitiveHint {
    fn as_str(self) -> &'static str {
        match self {
            ToPrimitiveHint::Number => "number",
            ToPrimitiveHint::String => "string",
            ToPrimitiveHint::Default => "default",
        }
    }
    /// OrdinaryToPrimitive method trial order (§7.1.1.1 Table 1).
    fn methods(self) -> [&'static str; 2] {
        match self {
            ToPrimitiveHint::String => ["toString", "valueOf"],
            ToPrimitiveHint::Number | ToPrimitiveHint::Default => ["valueOf", "toString"],
        }
    }
}

impl NumericBinOp {
    /// The pure Number/Integer leaf (caller has already ensured neither operand
    /// is a BigInt).
    fn leaf(self) -> fn(Value, Value) -> Value {
        use NumericBinOp::*;
        match self {
            Sub => numeric_sub,
            Mul => numeric_mul,
            Div => numeric_div,
            Mod => numeric_rem,
            Exp => numeric_pow,
            BitAnd => bitand,
            BitOr => bitor,
            BitXor => bitxor,
            Shl => shl,
            Shr => shr,
            Ushr => ushr,
        }
    }
}

impl UnaryOp {
    fn leaf(self) -> fn(Value) -> Value {
        use UnaryOp::*;
        match self {
            Neg => neg,
            Pos => pos,
            BitNot => bitnot,
        }
    }
}

#[cfg(test)]
#[test]
fn bitwise_conversion_matches_truncation_modulo_two_to_32() {
    // Cover both signs of every exponent with boundary and mixed mantissas.
    let mut seed = 0x34d2ca9621340567u64;
    for exponent in 0..2048u64 {
        for sign in [0, 1u64 << 63] {
            for i in 0..32 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let mantissa = match i {
                    0 => 0,
                    1 => 1,
                    2 => (1u64 << 52) - 1,
                    _ => seed >> 12,
                };
                let n = f64::from_bits(sign | (exponent << 52) | mantissa);
                let expected = if n.is_finite() {
                    n.trunc().rem_euclid(4_294_967_296.) as u32
                } else {
                    0
                };
                assert_eq!(number_word(n), expected, "input {n:?}");
            }
        }
    }
}
