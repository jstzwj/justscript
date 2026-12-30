//! Shared bytes may cross an agent boundary. Object handles and GC roots
//! always stay in the owning realm.
use super::ArrayBufferData;
use std::cell::{Ref, RefCell, RefMut};
use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub enum ArrayBufferStore {
    Local(Rc<RefCell<ArrayBufferData>>),
    Shared(Arc<SharedBuffer>),
}

#[derive(Debug)]
pub struct SharedBuffer {
    bytes: Mutex<ArrayBufferData>,
    waiters: Mutex<VecDeque<(usize, Weak<Waiter>)>>,
}

pub enum BufferRead<'a> {
    Local(Ref<'a, ArrayBufferData>),
    Shared(MutexGuard<'a, ArrayBufferData>),
}

pub enum BufferWrite<'a> {
    Local(RefMut<'a, ArrayBufferData>),
    Shared(MutexGuard<'a, ArrayBufferData>),
}

impl Deref for BufferRead<'_> {
    type Target = ArrayBufferData;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Local(data) => data,
            Self::Shared(data) => data,
        }
    }
}

impl Deref for BufferWrite<'_> {
    type Target = ArrayBufferData;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Local(data) => data,
            Self::Shared(data) => data,
        }
    }
}

impl DerefMut for BufferWrite<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Local(data) => data,
            Self::Shared(data) => data,
        }
    }
}

impl ArrayBufferStore {
    pub fn new(data: ArrayBufferData) -> Self {
        if data.shared {
            Self::Shared(Arc::new(SharedBuffer {
                bytes: Mutex::new(data),
                waiters: Mutex::default(),
            }))
        } else {
            Self::Local(Rc::new(RefCell::new(data)))
        }
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => Rc::ptr_eq(a, b),
            (Self::Shared(a), Self::Shared(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    #[inline]
    pub fn borrow(&self) -> BufferRead<'_> {
        match self {
            Self::Local(b) => BufferRead::Local(b.borrow()),
            Self::Shared(b) => BufferRead::Shared(b.bytes.lock().unwrap()),
        }
    }

    #[inline]
    pub fn borrow_mut(&self) -> BufferWrite<'_> {
        match self {
            Self::Local(b) => BufferWrite::Local(b.borrow_mut()),
            Self::Shared(b) => BufferWrite::Shared(b.bytes.lock().unwrap()),
        }
    }

    pub fn shared(&self) -> Option<&Arc<SharedBuffer>> {
        match self {
            Self::Shared(storage) => Some(storage),
            Self::Local(_) => None,
        }
    }
}

/// A waiter belongs to its requesting agent. Another agent only publishes a
/// completion, never a GC-managed promise or a callback.
#[derive(Debug)]
pub struct Waiter {
    owner: Thread,
    result: Mutex<Option<&'static str>>,
    deadline: Option<Instant>,
}

impl Waiter {
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn poll(&self) -> Option<&'static str> {
        let mut result = self.result.lock().unwrap();
        if result.is_none() && self.deadline.is_some_and(|t| t <= Instant::now()) {
            *result = Some("timed-out");
        }
        *result
    }

    pub fn wait(&self, cancelled: impl Fn() -> bool) -> &'static str {
        loop {
            if cancelled() {
                return "timed-out";
            }
            if let Some(result) = self.poll() {
                return result;
            }
            match self.deadline {
                Some(t) => thread::park_timeout(t.saturating_duration_since(Instant::now())),
                None => thread::park(),
            }
        }
    }

    fn notify(&self) -> bool {
        let mut result = self.result.lock().unwrap();
        if result.is_some() {
            return false;
        }
        let timely = self.deadline.is_none_or(|t| Instant::now() < t);
        *result = Some(if timely { "ok" } else { "timed-out" });
        self.owner.unpark();
        timely
    }
}

impl SharedBuffer {
    /// Comparison and insertion are one operation with respect to notify.
    /// The JS conversions have all completed before either lock is taken.
    pub fn enqueue(
        &self,
        offset: usize,
        width: usize,
        expected: u64,
        timeout_ms: f64,
    ) -> Result<Arc<Waiter>, &'static str> {
        let mut queue = self.waiters.lock().unwrap();
        {
            let data = self.bytes.lock().unwrap();
            if data.bytes.get(offset..offset + width) != expected.to_le_bytes().get(..width) {
                return Err("not-equal");
            }
        }
        if timeout_ms <= 0.0 {
            return Err("timed-out");
        }
        let deadline = Duration::try_from_secs_f64(timeout_ms / 1000.0)
            .ok()
            .and_then(|delay| Instant::now().checked_add(delay));
        let waiter = Arc::new(Waiter {
            owner: thread::current(),
            result: Mutex::default(),
            deadline,
        });
        queue.retain(|(_, w)| w.strong_count() > 0);
        queue.push_back((offset, Arc::downgrade(&waiter)));
        Ok(waiter)
    }

    pub fn notify(&self, offset: usize, count: usize) -> usize {
        if count == 0 {
            return 0;
        }
        let mut woken = 0;
        self.waiters.lock().unwrap().retain(|(index, weak)| {
            let Some(waiter) = weak.upgrade() else {
                return false;
            };
            if *index != offset || woken >= count {
                return true;
            }
            if waiter.notify() {
                woken += 1;
            }
            false
        });
        woken
    }
}
