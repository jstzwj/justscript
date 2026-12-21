//! The constant pool of a [`crate::BytecodeModule`]: deduplicated literals
//! (numbers, strings) referenced by `LdaConst`/`GetGlobal`/etc.

use js_runtime::value::{JsBigInt, JsString, Value};
use std::collections::HashMap;

/// A deduplicated table of compile-time constants, addressed by 16-bit index.
#[derive(Debug, Default)]
pub struct ConstantPool {
    items: Vec<Value>,
    /// String → index, to dedupe string constants.
    by_str: HashMap<JsString, u16>,
    /// Number bits → index.
    by_num: HashMap<u64, u16>,
    /// Canonical decimal BigInt value -> index.
    by_bigint: HashMap<String, u16>,
}

impl ConstantPool {
    pub fn new() -> ConstantPool {
        ConstantPool::default()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Intern a string constant; returns its index.
    ///
    /// 阶段 4:常量字符串经全局驻留表分配 —— 驻留表作为 GC 根保活,
    /// `BytecodeModule`(GC 图外的 `Rc`)持有常量字符串因此安全(否则
    /// minor GC 会回收复用常量,`LdaConst` 读到内容错乱的字符串);跨模块
    /// 同名常量合并为同一实例,`==` 可指针短路。`Into<JsString>` 的临时
    /// 实例(非驻留)在此被丢弃,GC 稍后回收,仅一次性编译期成本。
    pub fn intern_str(&mut self, s: impl Into<JsString>) -> u16 {
        let fresh = s.into();
        let s = js_runtime::value::intern_units(fresh.code_units());
        if let Some(&i) = self.by_str.get(&s) {
            return i;
        }
        let idx = self.push(Value::string(s.clone()));
        self.by_str.insert(s, idx);
        idx
    }

    /// Intern a number constant.
    pub fn intern_num(&mut self, n: f64) -> u16 {
        let key = n.to_bits();
        if let Some(&i) = self.by_num.get(&key) {
            return i;
        }
        let idx = self.push(Value::number(n));
        self.by_num.insert(key, idx);
        idx
    }

    /// Intern a small integer constant (kept as `Integer` so the VM uses the
    /// integer fast path). Callers should only use this for integral values
    /// that comfortably fit in an `i32`.
    pub fn intern_int(&mut self, i: i32) -> u16 {
        // Dedupe against the f64 bit pattern of the same value so that `1` and
        // `1.0` (if both appear) collapse to one entry.
        let key = (i as f64).to_bits();
        if let Some(&idx) = self.by_num.get(&key) {
            return idx;
        }
        let idx = self.push(Value::integer(i));
        self.by_num.insert(key, idx);
        idx
    }

    pub fn intern_bigint(&mut self, raw: &str) -> u16 {
        let bigint = JsBigInt::from_literal(raw);
        if let Some(&index) = self.by_bigint.get(&bigint.0) {
            return index;
        }
        let key = bigint.0.clone();
        // 阶段 6:BigInt 常量是 GC 堆对象,常量池(图外 Rc)必须经全局
        // 保活表持根 —— 否则首个 minor 就会回收字面量(UAF)。
        let handle = js_runtime::value::intern_bigint_const(key.clone(), bigint);
        let index = self.push(Value::bigint_handle(handle));
        self.by_bigint.insert(key, index);
        index
    }

    fn push(&mut self, v: Value) -> u16 {
        let idx = self.items.len() as u16;
        self.items.push(v);
        idx
    }

    /// Fetch a constant by index (panics on out-of-bounds in debug).
    pub fn get(&self, idx: u16) -> &Value {
        &self.items[idx as usize]
    }

    /// 快解释器热路径用(`LdaConst` 每指令一次):索引由字节码发射器
    /// 保证在界(`verify_module` 校验),免 per-access bounds check。
    ///
    /// # Safety
    /// 调用方必须保证 `idx` 在常量池界内(全部字节码必经
    /// `verify_module`,编译器发射的常量索引满足此契约)。
    pub unsafe fn get_unchecked(&self, idx: u16) -> &Value {
        unsafe { self.items.get_unchecked(idx as usize) }
    }

    /// Length-prefixed UTF-16. Pattern text may contain colons or lone surrogates.
    pub fn regexp_parts(&self, index: u16) -> Option<(&[u16], &[u16])> {
        let js_runtime::value::ValueData::String(value) = self.items.get(index as usize)?.data()
        else {
            return None;
        };
        let units = value.code_units();
        let colon = units.iter().position(|&u| u == b':' as u16)?;
        if colon == 0 {
            return None;
        }
        let len = units[..colon].iter().try_fold(0usize, |len, &u| {
            let digit = u.checked_sub(b'0' as u16)?;
            if digit > 9 {
                return None;
            }
            len.checked_mul(10)?.checked_add(usize::from(digit))
        })?;
        units[colon + 1..].split_at_checked(len)
    }

    /// Private names encode a class identity followed by NUL and the name.
    /// A direct eval may refer to an enclosing script's class identity.
    pub fn private_name(&self, index: u16) -> Option<(u32, &str)> {
        let js_runtime::value::ValueData::String(value) = self.items.get(index as usize)?.data()
        else {
            return None;
        };
        let (class, name) = value.as_str().split_once('\0')?;
        let id = class.parse().ok()?;
        (!name.is_empty() && !name.contains('\0')).then_some((id, name))
    }

    /// Read-only access to all constants.
    pub fn items(&self) -> &[Value] {
        &self.items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interns_and_dedupes() {
        let mut pool = ConstantPool::new();
        let a = pool.intern_str("hi");
        let b = pool.intern_str("hi");
        let c = pool.intern_num(3.0);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn bigint_literals_are_exact_and_deduped_across_radices() {
        let mut pool = ConstantPool::new();
        let decimal = pool.intern_bigint("18446744073709551616n");
        let hexadecimal = pool.intern_bigint("0x1_0000_0000_0000_0000n");
        assert_eq!(decimal, hexadecimal);
        assert!(matches!(
            pool.get(decimal).data(),
            js_runtime::value::ValueData::BigInt(value)
                if value.0 == "18446744073709551616"
        ));
    }
}
