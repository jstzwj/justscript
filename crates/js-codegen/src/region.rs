//! Immutable guards for a JIT loop. Plans contain only indices into the
//! verified module. No closure, object, binding or frame address is retained.

pub const MAX_INPUTS: usize = 16;

#[derive(Clone, Copy, Debug)]
pub enum Destination {
    Local(u16),
    Field { receiver: u16, key: u16 },
}

#[derive(Clone, Copy, Debug)]
pub enum Input {
    Local(u16),
    Field {
        receiver: u16,
        key: u16,
    },
    /// The caller loads a method and invokes it with its original receiver.
    /// The VM proves the live method is a pure read of a data property.
    Method {
        receiver: u16,
        key: u16,
    },
    Dense {
        receiver: u16,
        mask: u8,
    },
}

impl Input {
    /// Each source owns a disjoint range in the numeric snapshot. The VM
    /// and the generated loads must advance by exactly the same width.
    pub fn width(self) -> usize {
        match self {
            Self::Dense { mask, .. } => usize::from(mask) + 1,
            _ => 1,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Callee {
    Global { key: u16, index: u32, steps: u8 },
    Method,
}

#[derive(Debug)]
pub struct Region {
    pub head: usize,
    pub back: usize,
    pub destination: Destination,
    pub inputs: Box<[Input]>,
    pub call: Option<(u32, Callee)>,
}
