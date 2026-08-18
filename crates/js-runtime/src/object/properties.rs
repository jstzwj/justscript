//! 属性存储的双形态容器(阶段 7b)。
//!
//! 普通对象的属性数通常 ≤8(Splay 节点 2-4 个、字面量对象 3-6 个),
//! 小形态用线性 `Vec<(String, PropertyDescriptor)>`:查找是 1-2 次长度
//! +memcmp(无哈希计算),GC trace 是连续内存扫描,插入零 rehash。
//! 超过 [`SMALL_CAP`] 升级 hashbrown 大形态(方法签名不变,调用点零改动)。
//! 只升不降:属性数在阈值附近抖动的对象罕见,双向迁移的复杂度不值。

use rustc_hash::FxHashMap;

use super::property::PropertyDescriptor;

/// 线性形态的容量上限;超过即升级哈希表。
pub const SMALL_CAP: usize = 8;

#[derive(Debug, Default)]
pub struct Properties {
    small: Vec<(String, PropertyDescriptor)>,
    large: Option<FxHashMap<String, PropertyDescriptor>>,
}

/// `values()` 的双形态迭代器(小形态丢弃 key)。
pub enum PropValues<'a> {
    Small(std::slice::Iter<'a, (String, PropertyDescriptor)>),
    Large(std::collections::hash_map::Values<'a, String, PropertyDescriptor>),
}

impl<'a> Iterator for PropValues<'a> {
    type Item = &'a PropertyDescriptor;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            PropValues::Small(iter) => iter.next().map(|(_, d)| d),
            PropValues::Large(iter) => iter.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            PropValues::Small(iter) => iter.size_hint(),
            PropValues::Large(iter) => iter.size_hint(),
        }
    }
}

/// `keys()` 的双形态迭代器(克隆出 String,与 HashMap::keys 的消费者
/// —— `rebuild_property_order` 的 `.cloned()` —— 兼容)。
pub enum PropKeys<'a> {
    Small(std::slice::Iter<'a, (String, PropertyDescriptor)>),
    Large(std::collections::hash_map::Keys<'a, String, PropertyDescriptor>),
}

impl<'a> Iterator for PropKeys<'a> {
    type Item = &'a String;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            PropKeys::Small(iter) => iter.next().map(|(k, _)| k),
            PropKeys::Large(iter) => iter.next(),
        }
    }
}

impl Properties {
    pub fn get(&self, key: &str) -> Option<&PropertyDescriptor> {
        match &self.large {
            Some(map) => map.get(key),
            None => self.small.iter().find(|(k, _)| k == key).map(|(_, d)| d),
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut PropertyDescriptor> {
        match &mut self.large {
            Some(map) => map.get_mut(key),
            None => self
                .small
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
        if let Some(map) = &mut self.large {
            return map.insert(key, descriptor);
        }
        if let Some(slot) = self.small.iter_mut().find(|(k, _)| *k == key) {
            return Some(std::mem::replace(&mut slot.1, descriptor));
        }
        if self.small.len() >= SMALL_CAP {
            let mut map: FxHashMap<String, PropertyDescriptor> = self.small.drain(..).collect();
            let old = map.insert(key, descriptor);
            self.large = Some(map);
            return old;
        }
        self.small.push((key, descriptor));
        None
    }

    pub fn remove(&mut self, key: &str) -> Option<PropertyDescriptor> {
        match &mut self.large {
            Some(map) => map.remove(key),
            None => {
                let index = self.small.iter().position(|(k, _)| k == key)?;
                Some(self.small.remove(index).1)
            }
        }
    }

    pub fn contains_key(&self, key: &str) -> bool {
        match &self.large {
            Some(map) => map.contains_key(key),
            None => self.small.iter().any(|(k, _)| k == key),
        }
    }

    pub fn len(&self) -> usize {
        match &self.large {
            Some(map) => map.len(),
            None => self.small.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn values(&self) -> PropValues<'_> {
        match &self.large {
            Some(map) => PropValues::Large(map.values()),
            None => PropValues::Small(self.small.iter()),
        }
    }

    pub fn keys(&self) -> PropKeys<'_> {
        match &self.large {
            Some(map) => PropKeys::Large(map.keys()),
            None => PropKeys::Small(self.small.iter()),
        }
    }
}
