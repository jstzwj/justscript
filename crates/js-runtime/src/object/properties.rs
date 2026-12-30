//! 属性存储容器（阶段 7b 双形态字典 + 阶段 9a hidden-class 快形态）。
//!
//! 三种内部形态，公开方法签名全部稳定（调用点零改动）：
//!
//! - [`PropInner::Shape`]（快形态，阶段 9a）：对象的全部 own string
//!   属性均为默认 data 属性（T,T,T），属性名表共享于 [`ShapeRef`]
//!   （同插入序列的对象共享一条 shape 链），本对象只存值槽。属性
//!   查找 = entries 下标 → 槽位下标；IC（阶段 9b）以 shape 指针为键
//!   把它退化成"指针比较 + 直读"。`property_order` 在此形态下不维护
//!   （懒派生，见 `ObjectData::own_property_keys_ordered`）。
//! - [`PropInner::Small`]：≤[`SMALL_CAP`] 项线性表（字典形态）。
//! - [`PropInner::Large`]：大属性数哈希表（字典形态）。
//!
//! 只升不降（字典形态间）；快形态在 remove / 非默认属性 / 冻结时降级
//! 为字典（`to_dict`，物化保留插入序）。

use rustc_hash::FxHashMap;

use super::property::{Attribute, PropertyDescriptor};
use super::shape::{root_shape, transition, transition_child, SHAPE_MAX, ShapeRef};
use crate::gc::Gc;
use crate::value::Value;

/// 线性形态的容量上限;超过即升级哈希表。
pub const SMALL_CAP: usize = 8;

pub struct Properties {
    inner: PropInner,
}

enum PropInner {
    /// 快形态（hidden class）。`slots[i]` 与 `shape.entries[i]` 一一
    /// 对应；descriptor 的 attr 字段是 shape 约定（T,T,T）的冗余镜像。
    Shape {
        shape: Gc<ShapeRef>,
        slots: Vec<PropertyDescriptor>,
    },
    Small(Vec<(String, PropertyDescriptor)>),
    Large(FxHashMap<String, PropertyDescriptor>),
}

impl Default for Properties {
    fn default() -> Self {
        // 空对象起步于空 Small：首个默认属性插入时提升为 Shape(root)。
        Properties {
            inner: PropInner::Small(Vec::new()),
        }
    }
}

impl std::fmt::Debug for Properties {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 诊断视图：属性数 + 形态标签（不展开共享 shape，避免大树倾倒）。
        let form = if self.is_shape() { "shape" } else { "dict" };
        write!(f, "Properties({form}, {} props)", self.len())
    }
}

/// `values()` 的三形态迭代器。
pub enum PropValues<'a> {
    Shape(std::slice::Iter<'a, PropertyDescriptor>),
    Small(std::slice::Iter<'a, (String, PropertyDescriptor)>),
    Large(std::collections::hash_map::Values<'a, String, PropertyDescriptor>),
}

impl<'a> Iterator for PropValues<'a> {
    type Item = &'a PropertyDescriptor;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            PropValues::Shape(iter) => iter.next(),
            PropValues::Small(iter) => iter.next().map(|(_, d)| d),
            PropValues::Large(iter) => iter.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            PropValues::Shape(iter) => iter.size_hint(),
            PropValues::Small(iter) => iter.size_hint(),
            PropValues::Large(iter) => iter.size_hint(),
        }
    }
}

/// `keys()` 的三形态迭代器。Item 为 owned `String`：快形态的 key 存于
/// 共享 shape 的裸 `String`（迭代器无法持有 `Ref` 守卫的自引用），
/// 只能物化；字典形态为统一签名一并 clone。`keys()` 仅枚举路径使用。
pub enum PropKeys<'a> {
    Shape(std::vec::IntoIter<String>),
    Small(std::iter::Map<std::slice::Iter<'a, (String, PropertyDescriptor)>, fn(&'a (String, PropertyDescriptor)) -> String>),
    Large(std::iter::Map<std::collections::hash_map::Keys<'a, String, PropertyDescriptor>, fn(&'a String) -> String>),
}

impl<'a> Iterator for PropKeys<'a> {
    type Item = String;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            PropKeys::Shape(iter) => iter.next(),
            PropKeys::Small(iter) => iter.next(),
            PropKeys::Large(iter) => iter.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            PropKeys::Shape(iter) => iter.size_hint(),
            PropKeys::Small(iter) => iter.size_hint(),
            PropKeys::Large(iter) => iter.size_hint(),
        }
    }
}

/// descriptor 是否为"默认数据属性"（writable/enumerable/configurable
/// 全真）——快形态的唯一准入属性形态。
fn is_default_data(descriptor: &PropertyDescriptor) -> bool {
    matches!(
        descriptor,
        PropertyDescriptor::Data { attr, .. } if *attr == Attribute::writable()
    )
}

impl Properties {
    pub fn get(&self, key: &str) -> Option<&PropertyDescriptor> {
        match &self.inner {
            PropInner::Shape { shape, slots } => {
                shape.borrow().position(key).and_then(|slot| slots.get(slot))
            }
            PropInner::Large(map) => map.get(key),
            PropInner::Small(list) => list.iter().find(|(k, _)| k == key).map(|(_, d)| d),
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut PropertyDescriptor> {
        match &mut self.inner {
            PropInner::Shape { shape, slots } => {
                let slot = shape.borrow().position(key)?;
                slots.get_mut(slot)
            }
            PropInner::Large(map) => map.get_mut(key),
            PropInner::Small(list) => list
                .iter_mut()
                .find(|(k, _)| k == key)
                .map(|(_, d)| d),
        }
    }

    pub fn insert(
        &mut self,
        key: String,
        descriptor: PropertyDescriptor,
    ) -> Option<PropertyDescriptor> {
        self.insert_ordered(key, descriptor, None)
    }

    pub(super) fn insert_ordered(
        &mut self,
        key: String,
        descriptor: PropertyDescriptor,
        order: Option<&mut Vec<String>>,
    ) -> Option<PropertyDescriptor> {
        let default_data = is_default_data(&descriptor);
        // 快形态：已有键的默认覆写原地换值；新键走转移；其余（非默认
        // 属性 / 树满 / 链长到顶）降级字典。分支内的提前 return 都在
        // `&mut self.inner` 借用结束点之后，NLL 允许。
        let handled = match &mut self.inner {
            PropInner::Shape { shape, slots } => {
                let existing = shape.borrow().position(key.as_str());
                match existing {
                    Some(slot) if default_data => {
                        return Some(std::mem::replace(&mut slots[slot], descriptor));
                    }
                    None if default_data && slots.len() < SHAPE_MAX => {
                        match transition(shape, &key) {
                            Some(child) => {
                                *shape = child;
                                slots.push(descriptor);
                                return None;
                            }
                            // shape 树满：降级字典后按字典规则插入。
                            None => false,
                        }
                    }
                    // 非默认属性进入 shape 对象：降级。
                    _ => false,
                }
            }
            _ => true,
        };
        if !handled {
            // The shape still records insertion order here. Iterating the
            // hash table after the conversion would lose that information.
            if let Some(order) = order {
                *order = self.keys().collect();
                if !self.contains_key(&key) {
                    order.push(key.clone());
                }
            }
            self.to_dict();
        }
        match &mut self.inner {
            PropInner::Large(map) => map.insert(key, descriptor),
            PropInner::Small(list) => {
                // 空 Small 的首个默认属性：提升为 Shape(root) + 转移。
                // （非默认属性或树满时保持字典。）
                if list.is_empty() && default_data {
                    if let Some(shape) = transition(&root_shape(), &key) {
                        self.inner = PropInner::Shape {
                            shape,
                            slots: vec![descriptor],
                        };
                        return None;
                    }
                }
                if let Some(slot) = list.iter_mut().find(|(k, _)| *k == key) {
                    return Some(std::mem::replace(&mut slot.1, descriptor));
                }
                if list.len() >= SMALL_CAP {
                    let mut map: FxHashMap<String, PropertyDescriptor> =
                        list.drain(..).collect();
                    let old = map.insert(key, descriptor);
                    self.inner = PropInner::Large(map);
                    return old;
                }
                list.push((key, descriptor));
                None
            }
            PropInner::Shape { .. } => unreachable!("shape degrade leaves dictionary form"),
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<PropertyDescriptor> {
        // shape 的 append-only 转移表无法表达删除：命中则降级字典再删
        // （miss 不降级，保持快形态）。
        if let PropInner::Shape { shape, .. } = &self.inner {
            if shape.borrow().position(key).is_none() {
                return None;
            }
            self.to_dict();
        }
        match &mut self.inner {
            PropInner::Large(map) => map.remove(key),
            PropInner::Small(list) => {
                let index = list.iter().position(|(k, _)| k == key)?;
                Some(list.remove(index).1)
            }
            PropInner::Shape { .. } => unreachable!(),
        }
    }

    pub fn contains_key(&self, key: &str) -> bool {
        match &self.inner {
            PropInner::Shape { shape, .. } => shape.borrow().position(key).is_some(),
            PropInner::Large(map) => map.contains_key(key),
            PropInner::Small(list) => list.iter().any(|(k, _)| k == key),
        }
    }

    pub fn len(&self) -> usize {
        match &self.inner {
            PropInner::Shape { slots, .. } => slots.len(),
            PropInner::Large(map) => map.len(),
            PropInner::Small(list) => list.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn values(&self) -> PropValues<'_> {
        match &self.inner {
            PropInner::Shape { slots, .. } => PropValues::Shape(slots.iter()),
            PropInner::Large(map) => PropValues::Large(map.values()),
            PropInner::Small(list) => PropValues::Small(list.iter()),
        }
    }

    /// Check a range of dictionary indices without allocating key strings.
    /// Dense elements live on ObjectData and are checked by the caller.
    pub fn has_index_in(&self, range: &std::ops::Range<usize>) -> bool {
        let indexed = |key: &String| {
            super::canonical_array_index(key).is_some_and(|i| range.contains(&i))
        };
        match &self.inner {
            PropInner::Shape { shape, .. } => shape.borrow().entries.iter().any(indexed),
            PropInner::Large(map) => map.keys().any(indexed),
            PropInner::Small(list) => list.iter().any(|(key, _)| indexed(key)),
        }
    }

    pub fn keys(&self) -> PropKeys<'_> {
        match &self.inner {
            PropInner::Shape { shape, .. } => {
                PropKeys::Shape(shape.borrow().entries.clone().into_iter())
            }
            PropInner::Large(map) => PropKeys::Large(map.keys().map(String::clone)),
            PropInner::Small(list) => PropKeys::Small(list.iter().map(|(k, _)| k.clone())),
        }
    }

    // ---- 快形态专属接口 ----

    /// 当前是否处于 hidden-class 快形态（IC 判定/`property_order` 维护
    /// 决策用）。
    pub fn is_shape(&self) -> bool {
        matches!(self.inner, PropInner::Shape { .. })
    }

    /// shape 的稳定堆地址（non-moving：地址即身份）。IC（阶段 9b）
    /// 以此为键；字典形态返回 `None`。
    pub fn shape_addr(&self) -> Option<usize> {
        match &self.inner {
            PropInner::Shape { shape, .. } => Some(shape.addr()),
            _ => None,
        }
    }

    // ---- 属性 IC（阶段 9b）专用 ----

    /// IC 命中读取：快形态下按槽位下标直取描述符（越界/字典形态
    /// 返回 `None`，调用方回退慢路径）。
    pub fn shape_slot(&self, slot: usize) -> Option<&PropertyDescriptor> {
        match &self.inner {
            PropInner::Shape { slots, .. } => slots.get(slot),
            _ => None,
        }
    }

    /// IC fill：快形态下 key 的 own 槽位下标（own miss / 字典形态
    /// 返回 `None`——继承属性与 getter 场景一律不缓存）。
    pub fn shape_key_slot(&self, key: &str) -> Option<usize> {
        match &self.inner {
            PropInner::Shape { shape, .. } => shape.borrow().position(key),
            _ => None,
        }
    }

    /// IC 命中写入：快形态槽位原地换值（shape 约定恒为可写 Data）。
    /// 返回 `false` = 形态/槽位不符（调用方走慢路径）。
    pub fn shape_slot_store(&mut self, slot: usize, value: Value) -> bool {
        match &mut self.inner {
            PropInner::Shape { slots, .. } => match slots.get_mut(slot) {
                Some(PropertyDescriptor::Data { value: slot_value, .. }) => {
                    *slot_value = value;
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// StoreIC transition 命中（一）：当前 shape 沿 key 的既有转移边
    ///（只查不建，见 `shape::transition_child`）。
    pub fn shape_transition_child(&self, key: &str) -> Option<Gc<ShapeRef>> {
        match &self.inner {
            PropInner::Shape { shape, .. } => transition_child(shape, key),
            PropInner::Small(list) if list.is_empty() => transition_child(&root_shape(), key),
            _ => None,
        }
    }

    /// Install a sequence of default fields on an empty receiver. Validate
    /// the entire existing shape path before exposing any part of the write.
    /// Callers must check extensibility and inherited descriptors first.
    pub fn install_initial_fields(&mut self, fields: &[(&str, &Value)]) -> bool {
        if fields.is_empty() || !matches!(&self.inner, PropInner::Small(list) if list.is_empty()) {
            return false;
        }
        let mut shape = root_shape();
        for &(key, _) in fields {
            let Some(next) = transition_child(&shape, key) else { return false };
            shape = next;
        }
        if shape.borrow().entries.len() != fields.len() {
            return false;
        }
        let slots = fields.iter().map(|(_, v)| PropertyDescriptor::data((*v).clone())).collect();
        self.inner = PropInner::Shape { shape, slots };
        true
    }

    /// StoreIC transition 命中（二）：换 shape + 追加槽位。槽位数与
    /// 子 shape 的 entries 数一致性是防错位写的关键校验。
    pub fn shape_transition_store(
        &mut self,
        child: Gc<ShapeRef>,
        value: Value,
    ) -> bool {
        match &mut self.inner {
            PropInner::Shape { shape, slots } => {
                let expected = slots.len() + 1;
                if child.borrow().entries.len() != expected {
                    return false;
                }
                *shape = child;
                slots.push(PropertyDescriptor::Data {
                    value,
                    attr: Attribute::writable(),
                });
                true
            }
            PropInner::Small(list) if list.is_empty() && child.borrow().entries.len() == 1 => {
                self.inner = PropInner::Shape {
                    shape: child,
                    slots: vec![PropertyDescriptor::data(value)],
                };
                true
            }
            _ => false,
        }
    }

    /// 快形态降级为字典（`< SMALL_CAP` 物化回 Small，保留插入序；
    /// 否则 Large）。`property_order` 的同步由 `ObjectData` 层负责。
    pub fn to_dict(&mut self) {
        if let PropInner::Shape { shape, slots } = &mut self.inner {
            let entries: Vec<String> = shape.borrow().entries.clone();
            let pairs: Vec<(String, PropertyDescriptor)> = entries
                .into_iter()
                .zip(slots.drain(..))
                .collect();
            self.inner = if pairs.len() < SMALL_CAP {
                PropInner::Small(pairs)
            } else {
                PropInner::Large(pairs.into_iter().collect())
            };
        }
    }
}
