//! JS 字符串的运行期表示(阶段 4:Gc 共享 + 单缓冲 + 全局驻留)。
//!
//! 设计决策(2026-08-17 perf profile:字符串双缓冲急切构造是全负载第一
//! 热点,malloc 家族占 Richards ~17% / string-dense ~45%):
//!
//! 1. **Gc 共享指针**:`JsString(Gc<JsStr>)` —— clone 是 8B 指针拷贝,
//!    Drop 零成本(存活由 GC 可达性决定)。此前 `ValueData::String` 的
//!    clone 是两次堆深拷贝(Vec<u16> + String)。
//! 2. **单缓冲**:UTF-16 code units 为唯一权威,lossy UTF-8 视图经
//!    `OnceCell` 懒建 —— 属性名等大量字符串从不需要 UTF-8。此前
//!    `Utf16String::new` 无条件急切构造两份堆缓冲。
//! 3. **全局驻留**(`intern`):常量池字符串与高频属性键共享同一实例,
//!    相等性可先比指针;驻留表作为 GC 根保活,`BytecodeModule`(GC 图
//!    外的 `Rc`)持有常量字符串因此安全。跨模块同名常量自动合并。
//!
//! `js-syntax::Utf16String`(词法/AST 的编译期表示)保持独立:parser
//! 一次性产出,经 `From<&Utf16String>` 在 codegen 边界转换。

use crate::gc::{Gc, GcObject, Trace, Visitor};
use js_syntax::Utf16String;
use rustc_hash::{FxHasher, FxHashMap};
use std::cell::{OnceCell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};

// ===== GC 载荷 =====

/// GC 堆上的字符串载荷。逻辑不可变:初始化后 `code_units` 永不修改,
/// `utf8` 只发生幂等的首次填充 —— 这是 [`Gc::as_immutable`] 逃逸引用
/// 安全性契约的依据。
pub struct JsStr {
    code_units: Box<[u16]>,
    utf8: OnceCell<Box<str>>,
}

impl Trace for JsStr {
    fn trace(&self, _visitor: &mut dyn Visitor) {
        // 纯数据载荷,无 GC 子引用。
    }
}

impl GcObject for JsStr {}

impl JsStr {
    fn lossy_utf8(code_units: &[u16]) -> Box<str> {
        String::from_utf16_lossy(code_units).into_boxed_str()
    }

    pub fn as_str(&self) -> &str {
        self.utf8.get_or_init(|| Self::lossy_utf8(&self.code_units))
    }

    pub fn code_units(&self) -> &[u16] {
        &self.code_units
    }
}

// ===== 句柄 =====

/// 一个 JS 字符串值。clone 为指针拷贝;相等性按 code units 内容(驻留
/// 实例先走指针短路)。
#[derive(Clone)]
pub struct JsString(Gc<JsStr>);

impl JsString {
    /// 从 UTF-8 文本构造(编码为 UTF-16)。丢失源 String 的所有权但仍需
    /// 一次 encode;热路径常量请走 [`JsString::intern`]。
    pub fn new(value: impl Into<String>) -> JsString {
        let utf8 = value.into();
        let code_units: Box<[u16]> = utf8.encode_utf16().collect();
        JsString(Gc::new(JsStr {
            code_units,
            utf8: OnceCell::from(utf8.into_boxed_str()),
        }))
    }

    /// 从 UTF-16 code units 构造(spread/字符串内建的主要产物形态)。
    pub fn from_code_units(code_units: Vec<u16>) -> JsString {
        JsString(Gc::new(JsStr {
            code_units: code_units.into_boxed_slice(),
            utf8: OnceCell::new(),
        }))
    }

    pub fn from_boxed_units(code_units: Box<[u16]>) -> JsString {
        JsString(Gc::new(JsStr {
            code_units,
            utf8: OnceCell::new(),
        }))
    }

    /// 内部 `&JsStr` 视图。生命周期经 [`Gc::as_immutable`] 逃逸到
    /// `&self` —— 安全性依赖 JsStr 的逻辑不可变契约(见 [`JsStr`])。
    #[inline]
    fn r(&self) -> &JsStr {
        // SAFETY: JsStr 初始化后内容不变(见类型文档);本句柄存活期间
        // 对象可达。
        unsafe { self.0.as_immutable() }
    }

    /// 该字符串的 GC 堆地址(non-moving:地址即身份)。Interpreter 的
    /// global-lexical 缓存以驻留常量名的指针为键。
    pub fn gc_addr(&self) -> usize {
        self.0.addr()
    }

    pub(crate) fn gc_handle(&self) -> &Gc<JsStr> {
        &self.0
    }

    /// Lossy UTF-8 视图(host API / 诊断 / 标识符解析用)。运行期字符串
    /// 语义必须用 [`JsString::code_units`]。
    pub fn as_str(&self) -> &str {
        self.r().as_str()
    }

    pub fn code_units(&self) -> &[u16] {
        self.r().code_units()
    }

    pub fn len(&self) -> usize {
        self.code_units().len()
    }

    pub fn is_empty(&self) -> bool {
        self.code_units().is_empty()
    }

    /// 指针同一性(驻留实例的快路径;非驻留字符串相等仍按内容)。
    pub fn same_ptr(&self, other: &JsString) -> bool {
        Gc::ptr_eq(&self.0, &other.0)
    }

    /// Lossless scalar text for the RegExp grammar parsers. Valid surrogate
    /// pairs become their Unicode scalar; lone surrogates become `\uXXXX`,
    /// which the RegExp parser maps back to its internal code-unit symbol.
    pub fn regexp_pattern_text(&self) -> String {
        let mut result = String::new();
        let units = self.code_units();
        let mut index = 0;
        while index < units.len() {
            let unit = units[index];
            if (0xd800..=0xdbff).contains(&unit)
                && units
                    .get(index + 1)
                    .is_some_and(|trail| (0xdc00..=0xdfff).contains(trail))
            {
                let trail = units[index + 1];
                let scalar =
                    0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(trail) - 0xdc00);
                result.push(char::from_u32(scalar).expect("valid surrogate pair"));
                index += 2;
            } else if (0xd800..=0xdfff).contains(&unit) {
                use std::fmt::Write;
                write!(result, "\\u{unit:04x}").expect("writing to String cannot fail");
                index += 1;
            } else {
                result.push(char::from_u32(u32::from(unit)).expect("BMP scalar"));
                index += 1;
            }
        }
        result
    }
}

// ===== 全局驻留表 =====

thread_local! {
    /// 键为 `(len, content_hash)`:命中路径零分配(只算哈希查表);哈希
    /// 碰撞用内容比对兜底 —— 碰撞时宁可退化为新分配,绝不错误共享。
    /// 查表哈希用 FxHash:std SipHash 曾占全套件 ~2%(RandomState
    /// ::hash_one + SipHash::write,2026-08-22 profile)。
    static INTERN: RefCell<FxHashMap<(usize, u64), JsString>> =
        RefCell::new(FxHashMap::default());
}

thread_local! {
    /// 注册标志必须**每线程独立**(与 EXTRA_ROOT_TRACERS/INTERN 的
    /// thread_local 生命周期对齐):全局 once(如 AtomicBool swap)会让
    /// 第二个起线程的 INTERN 表永远没有 root —— 该线程 GC 回收常量
    /// 字符串,`LdaConst`/`GetGlobalLexical` 读到悬垂指针(实测
    /// js-engine 测试 harness 每个测试一个线程,线程 3+ 全部裸奔)。
    static INTERN_ROOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn ensure_intern_root() {
    if INTERN_ROOTED.replace(true) {
        return;
    }
    {
        // 驻留表本身是 GC 外的 thread-local 结构,必须作为额外根保活其中
        // 的字符串 —— `BytecodeModule`(Rc,GC 图外)持有的常量字符串正
        // 是靠这条路径存活的。
        crate::gc::heap::add_extra_root_tracer(|visitor| {
            INTERN.with(|table| {
                for s in table.borrow().values() {
                    visitor.visit_gc(s.gc_handle().header_ptr());
                }
            })
        });
    }
}

/// 驻留一个 UTF-16 字符串:命中返回共享实例(零分配),未命中分配并入
/// 表。常量池字符串与高频属性键的构造点应走这里(跨模块合并 + 相等性
/// 指针短路 + 常量保活)。运行期临时字符串(split 元素等)勿驻留,避免
/// 表膨胀。
pub fn intern_units(code_units: &[u16]) -> JsString {
    ensure_intern_root();
    let mut hasher = FxHasher::default();
    code_units.hash(&mut hasher);
    let key = (code_units.len(), hasher.finish());
    INTERN.with(|table| {
        let mut table = table.borrow_mut();
        if let Some(hit) = table.get(&key) {
            if hit.code_units() == code_units {
                return hit.clone();
            }
            // (len, hash) 碰撞:退化为新分配,不用该槽位。
        }
        let fresh = JsString::from_code_units(code_units.to_vec());
        table.insert(key, fresh.clone());
        fresh
    })
}

/// 驻留一个 UTF-8 字符串(`Value::string` 的常量/属性键路径)。
pub fn intern_str(text: &str) -> JsString {
    intern_units(&text.encode_utf16().collect::<Vec<u16>>())
}

// ===== 短字符串驻留(阶段7c) =====

/// `From<&str>` 的驻留长度上限(UTF-8 字节)。内建属性 key 与常见
/// 标识符都 ≤24;动态拼接的临时串大多更长(走原路径不驻留)。
const SMALL_INTERN_MAX_LEN: usize = 24;
/// 表容量上限:满后新串不再入表(已驻留的继续命中)。内建 key +
/// 常见符号名 ≈ 数百,2048 留足余量且封顶 ~200KB 保活内存。
const SMALL_INTERN_CAP: usize = 2048;

thread_local! {
    static SMALL_INTERN: RefCell<FxHashMap<(usize, u64), JsString>> =
        RefCell::new(FxHashMap::default());
    static SMALL_INTERN_ROOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn small_intern(value: &str) -> JsString {
    use std::hash::{Hash, Hasher};
    if SMALL_INTERN_ROOTED.replace(true) {
        // 已注册(常见情形):一次标志读后直查。
    } else {
        // 驻留表是 GC 图外的 thread-local 结构,其字符串必须作为额外
        // 根保活(与常量池 INTERN 同款;每线程独立注册,理由见
        // INTERN_ROOTED 的注释)。
        crate::gc::heap::add_extra_root_tracer(|visitor| {
            SMALL_INTERN.with(|table| {
                for s in table.borrow().values() {
                    visitor.visit_gc(s.gc_handle().header_ptr());
                }
            })
        });
    }
    let mut hasher = rustc_hash::FxHasher::default();
    value.hash(&mut hasher);
    let key = (value.len(), hasher.finish());
    SMALL_INTERN.with(|table| {
        let mut table = table.borrow_mut();
        if let Some(hit) = table.get(&key) {
            if hit.as_str() == value {
                return hit.clone();
            }
            // (len, hash) 碰撞:退化为新分配,不用该槽位。
            return JsString::new(value);
        }
        let fresh = JsString::new(value);
        if table.len() < SMALL_INTERN_CAP {
            table.insert(key, fresh.clone());
        }
        fresh
    })
}

// ===== trait =====

impl Default for JsString {
    fn default() -> Self {
        intern_str("")
    }
}

impl fmt::Debug for JsString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("JsString").field(&self.as_str()).finish()
    }
}

impl fmt::Display for JsString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl PartialEq for JsString {
    fn eq(&self, other: &Self) -> bool {
        // 驻留共享的实例先走指针短路。
        self.same_ptr(other) || self.code_units() == other.code_units()
    }
}

impl Eq for JsString {}

impl Hash for JsString {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // 只按 code units —— 与 PartialEq 一致(指针相等 ⇒ 内容相等)。
        self.code_units().hash(state);
    }
}

impl PartialEq<str> for JsString {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for JsString {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl From<String> for JsString {
    fn from(value: String) -> Self {
        JsString::new(value)
    }
}

impl From<&str> for JsString {
    fn from(value: &str) -> Self {
        // 阶段7c:短字符串驻留 —— `From<&str>` 的最热调用方是引擎内建
        // 属性 key(`Value::string("length")`/`"valueOf"`/原型方法名等),
        // 此前每次属性查找都新分配 JsStr + UTF-16 units Vec(EarleyBoyer
        // 画像 malloc 主源)。命中零分配且省一次 GC 对象;表满后新串走
        // 原分配路径。驻留只是指针短路优化(`PartialEq` 有内容兜底),
        // 上限驱逐/未驻留都不影响语义。
        if value.len() <= SMALL_INTERN_MAX_LEN {
            return small_intern(value);
        }
        JsString::new(value)
    }
}

impl From<&String> for JsString {
    fn from(value: &String) -> Self {
        JsString::new(value.clone())
    }
}

/// 词法/AST 边界转换(codegen 把 parser 产出的 `Utf16String` 片段装进
/// 常量池)。一次拷贝,仅发生在编译期。
impl From<&Utf16String> for JsString {
    fn from(value: &Utf16String) -> Self {
        JsString::from_code_units(value.code_units().to_vec())
    }
}

impl From<Utf16String> for JsString {
    fn from(value: Utf16String) -> Self {
        JsString::from_code_units(value.into_code_units())
    }
}

impl std::ops::Deref for JsString {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for JsString {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_size_after_string_gc() {
        // 阶段 4:64B→24B(String/Symbol 指针化)。阶段 6:24B→16B
        // (Function/Generator 去冗余句柄、Symbol 描述移表、BigInt Gc 化,
        // 全部变体单指针化)。
        assert_eq!(std::mem::size_of::<crate::value::Value>(), 16);
    }

    #[test]
    fn intern_shares_and_survives() {
        let a = intern_str("shared-key");
        let b = intern_str("shared-key");
        assert!(a.same_ptr(&b));
        assert_eq!(a, b);
        // 内容相等但未驻留的两个实例仍按内容相等。
        let c = JsString::from_code_units("shared-key".encode_utf16().collect());
        assert!(!a.same_ptr(&c));
        assert_eq!(a, c);
        // hash 一致性(HashMap 键契约)。
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h1 = DefaultHasher::new();
        a.hash(&mut h1);
        let mut h2 = DefaultHasher::new();
        c.hash(&mut h2);
        assert_eq!(h1.finish(), h2.finish());
    }

    #[test]
    fn lone_surrogate_and_lazy_utf8() {
        // lone surrogate:code units 保留原样,utf8 视图 lossy。
        let s = JsString::from_code_units(vec![0xd800]);
        assert_eq!(s.code_units(), &[0xd800]);
        assert_eq!(s.as_str(), "\u{fffd}");
        let joined = JsString::from_code_units(vec![0xd83d, 0xde00]);
        assert_eq!(joined.as_str(), "\u{1f600}");
    }

    #[test]
    fn default_is_shared_empty() {
        assert!(JsString::default().is_empty());
        assert!(JsString::default().same_ptr(&JsString::default()));
    }
}

#[cfg(test)]
mod gc_tests {
    use super::*;

    #[test]
    fn interned_survives_forced_gc() {
        let s = intern_str("gc-survivor-probe");
        crate::gc::heap::gc();
        assert_eq!(s.as_str(), "gc-survivor-probe");
        // 大量分配再强制 GC,验证表内实例不被复用。
        for i in 0..20000 {
            let _ = JsString::from_code_units(format!("churn-{i}").encode_utf16().collect());
        }
        crate::gc::heap::gc();
        assert_eq!(s.as_str(), "gc-survivor-probe");
        assert_eq!(intern_str("gc-survivor-probe").as_str(), "gc-survivor-probe");
    }
}

pub(super) fn clear_intern_tables() {
    INTERN.with(|values| values.borrow_mut().clear());
    SMALL_INTERN.with(|values| values.borrow_mut().clear());
}
