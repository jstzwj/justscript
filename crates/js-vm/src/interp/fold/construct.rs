//! Scalar replacement of a fresh ordinary receiver. Every operation on that
//! receiver must be provably local. Recheck the entire live prototype chain
//! for each store, including descriptors installed since the previous call.
use super::*;

use crate::interp::fields::plain_store;

impl Path<'_> {
    pub(super) fn construct(
        &mut self,
        target: &Symbol,
        args: &[Symbol],
        pc: usize,
    ) -> Option<Symbol> {
        use Opcode::*;
        if !self.fields.is_empty() || self.vm.frames.len() >= MAX_FRAMES || self.calls.len() >= 4 {
            return None;
        }
        let Symbol::Reference(value) = target else {
            return None;
        };
        let f = value.as_function()?;
        if !ordinary_target(self.frame, &f, self.vm.realm_id)
            || !f.is_constructor
            || f.superclass.is_some()
            || f.instance_initializer.is_some()
            || f.this_cell.is_some()
            || !f.with_environments.is_empty()
        {
            return None;
        }
        let callee = f.id as usize;
        let body = self.module.functions.get(callee.checked_sub(1)?)?;
        if !body.is_simple_params
            || body.is_class_constructor
            || body.is_async
            || body.is_arrow
            || body.is_generator
            || body.param_count as usize != args.len()
            || body.arguments_object_slot.is_some()
            || !body.eval_environments.is_empty()
            || !body.handlers.is_empty()
        {
            return None;
        }
        let prototype = {
            let object = f.object.borrow();
            let PropertyDescriptor::Data { value, .. } = object.properties.get("prototype")? else {
                return None;
            };
            value.clone()
        };
        // Only consecutive this.key = parameter / constant assignments
        // and an implicit undefined return. No escape, conversion or call.
        let (stores, exit) = body.code.split_last_chunk::<2>()?;
        if stores.is_empty()
            || stores.len() > 16
            || stores.len() % 4 != 0
            || exit[0].op != LdaUndefined
            || exit[1].op != Return
            || exit[0].a != exit[1].a
        {
            return None;
        }
        for store in stores.chunks_exact(4) {
            let [this, key, rhs, set] = store else {
                return None;
            };
            if this.op != LdaThis
                || key.op != LdaConst
                || set.op != SetProp
                || (set.a, set.b, set.c) != (this.a, key.a, rhs.a)
                || this.a == key.a
                || this.a == rhs.a
                || key.a == rhs.a
            {
                return None;
            }
            let ValueData::String(name) = self.module.constants.get(key.b).data() else {
                return None;
            };
            plain_store(&prototype, name.as_str())?;
            let value = match rhs.op {
                LdaLocal
                    if body.locals.kinds().get(rhs.b as usize) == Some(&BindingKind::Parameter) =>
                {
                    args.get(rhs.b as usize)?.numeric()?
                }
                LdaConst => Symbol::value(self.module.constants.get(rhs.b).clone())?.numeric()?,
                _ => return None,
            };
            self.fields.push((name.as_str(), value));
        }
        self.steps += body.code.len() as u64;
        self.calls.push(super::Call {
            caller: self.frame.func_index,
            pc: pc as u32,
            callee,
            construct: true,
            reads_object: false,
        });
        Some(Symbol::Fresh)
    }

    pub(super) fn field(&self, key: &Value) -> Option<Symbol> {
        let ValueData::String(name) = key.data() else {
            return None;
        };
        let (_, value) = self
            .fields
            .iter()
            .rev()
            .find(|(k, _)| *k == name.as_str())?;
        Some(Symbol::Defined(*value))
    }
}
