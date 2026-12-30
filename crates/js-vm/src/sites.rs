//! Per-function feedback indexed by verified bytecode PC. Only instructions
//! that install feedback allocate a payload. A sparse tail prevents a lone
//! high PC in a generated script from reserving an unbounded dense table.
use rustc_hash::FxHashMap;
const LIMIT: usize = 4096;

#[derive(Default)]
pub(crate) struct Sites<T> {
    indices: Vec<u16>,
    entries: Vec<T>,
    sparse: Option<Box<FxHashMap<u32, T>>>,
}

impl<T: Default> Sites<T> {
    #[inline]
    pub fn get(&self, pc: u32) -> Option<&T> {
        if let Some(&slot) = self.indices.get(pc as usize) {
            // Zero encodes an empty site.
            return self.entries.get(slot.wrapping_sub(1) as usize);
        }
        self.sparse.as_ref()?.get(&pc)
    }

    #[inline]
    pub fn get_mut(&mut self, pc: u32) -> Option<&mut T> {
        if let Some(&slot) = self.indices.get(pc as usize) {
            return self.entries.get_mut(slot.wrapping_sub(1) as usize);
        }
        self.sparse.as_mut()?.get_mut(&pc)
    }

    pub fn install(&mut self, pc: u32) -> &mut T {
        if pc as usize >= LIMIT {
            return self
                .sparse
                .get_or_insert_with(Default::default)
                .entry(pc)
                .or_default();
        }
        let pc = pc as usize;
        if pc >= self.indices.len() {
            self.indices.resize(pc + 1, 0);
        }
        let slot = &mut self.indices[pc];
        if *slot == 0 {
            self.entries.push(T::default());
            *slot = self.entries.len() as u16;
        }
        &mut self.entries[*slot as usize - 1]
    }

    #[cfg(any(feature = "jit", test))]
    pub fn clear(&mut self) {
        self.indices.clear();
        self.entries.clear();
        self.sparse = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn high_pcs_sparse_misses_and_invalidation() {
        let mut sites = Sites::<u32>::default();
        for i in [u32::MAX, 0, 4096, 5, 4095, 43, 8, 15, 16, 17, 5000] {
            assert_eq!(sites.get(i), None);
            *sites.install(i) = i;
        }
        assert_eq!(sites.indices.len(), LIMIT);
        assert_eq!(sites.get(3), None);
        for i in [0, u32::MAX, 4095, 4096, 16, 5] {
            assert_eq!(*sites.install(i), i);
            *sites.get_mut(i).unwrap() = 32;
            assert_eq!(sites.get(i), Some(&32));
        }
        sites.clear();
        for i in [0, u32::MAX, 4095, 4096, 16, 5] {
            assert_eq!(sites.get(i), None);
            assert_eq!(*sites.install(i), 0);
        }
    }
}
