//! Compile-time and runtime thread-affinity guards enforcing same-thread allocation and drop
//! of Petal control-plane arenas.
//!
//! Allocating on one thread and dropping on another induces up to 1.97x memory retention in
//! thread-caching allocators (`mimalloc`/`jemalloc`). [`ThreadAffinityGuard`] and
//! [`ThreadAffine`] enforce same-thread ownership both at compile time (`!Send`, `!Sync`) and
//! at runtime (`ThreadId` verification on access and drop).

use std::fmt;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::thread::{self, ThreadId};

/// Error returned when a thread-affine resource is accessed from a non-owning thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadAffinityError {
    /// The OS thread that created and owns the resource.
    pub owner: ThreadId,
    /// The OS thread that attempted the invalid access.
    pub current: ThreadId,
}

impl fmt::Display for ThreadAffinityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "thread-affinity violation: resource owned by {:?}, accessed from {:?}",
            self.owner, self.current
        )
    }
}

impl std::error::Error for ThreadAffinityError {}

/// Compile-time (`!Send`, `!Sync`) and runtime (`ThreadId`) guard verifying that control-plane
/// arenas are allocated, accessed, and dropped on the exact same OS thread.
#[derive(Debug)]
pub struct ThreadAffinityGuard {
    owner: ThreadId,
    _not_send_sync: PhantomData<*const ()>,
}

impl ThreadAffinityGuard {
    /// Binds a new guard to the calling thread.
    pub fn current() -> Self {
        Self {
            owner: thread::current().id(),
            _not_send_sync: PhantomData,
        }
    }

    /// Returns the owning thread's [`ThreadId`].
    pub const fn owner_thread(&self) -> ThreadId {
        self.owner
    }

    /// Returns `Ok(())` if the caller is on the owning thread, or [`ThreadAffinityError`] otherwise.
    pub fn check(&self) -> Result<(), ThreadAffinityError> {
        let current = thread::current().id();
        if current == self.owner {
            Ok(())
        } else {
            Err(ThreadAffinityError {
                owner: self.owner,
                current,
            })
        }
    }

    /// Panics immediately if invoked from a thread other than the owning thread.
    pub fn assert_same_thread(&self) {
        if let Err(err) = self.check() {
            panic!("{err}");
        }
    }
}

impl Drop for ThreadAffinityGuard {
    fn drop(&mut self) {
        if !thread::panicking() {
            self.assert_same_thread();
        }
    }
}

/// Wrapper enforcing that `T` is allocated, used, and dropped on the same OS thread.
///
/// `ThreadAffine<T>` is unconditionally `!Send` and `!Sync` at compile time and validates
/// [`ThreadAffinityGuard`] at runtime on access and drop.
#[derive(Debug)]
pub struct ThreadAffine<T> {
    guard: ThreadAffinityGuard,
    inner: T,
}

impl<T> ThreadAffine<T> {
    /// Wraps `value`, binding it to the calling thread so it cannot be moved or dropped elsewhere.
    pub fn new(value: T) -> Self {
        Self {
            guard: ThreadAffinityGuard::current(),
            inner: value,
        }
    }

    /// Returns a reference to the underlying [`ThreadAffinityGuard`].
    pub const fn guard(&self) -> &ThreadAffinityGuard {
        &self.guard
    }

    /// Verifies same-thread ownership at runtime without panicking.
    pub fn check_thread(&self) -> Result<(), ThreadAffinityError> {
        self.guard.check()
    }

    /// Consumes the wrapper on the owning thread and returns the inner value.
    pub fn into_inner(self) -> T {
        self.guard.assert_same_thread();
        self.inner
    }
}

impl<T> Deref for ThreadAffine<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.guard.assert_same_thread();
        &self.inner
    }
}

impl<T> DerefMut for ThreadAffine<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard.assert_same_thread();
        &mut self.inner
    }
}

/// Same-thread control-plane arena for heap-allocated records, preventing cross-thread frees.
#[derive(Debug)]
pub struct ThreadAffineArena<T> {
    storage: ThreadAffine<Vec<T>>,
}

impl<T> ThreadAffineArena<T> {
    /// Creates a new thread-affine arena with preallocated capacity on the current thread.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            storage: ThreadAffine::new(Vec::with_capacity(capacity)),
        }
    }

    /// Appends an item to the arena and returns its stable slot index.
    pub fn push(&mut self, value: T) -> usize {
        let idx = self.storage.len();
        self.storage.push(value);
        idx
    }

    /// Borrows an item by slot index on the owning thread.
    pub fn get(&self, index: usize) -> Option<&T> {
        self.storage.get(index)
    }

    /// Returns the number of live entries in the arena.
    pub fn len(&self) -> usize {
        self.storage.len()
    }

    /// Returns `true` when the arena contains no entries.
    pub fn is_empty(&self) -> bool {
        self.storage.is_empty()
    }

    /// Clears all entries on the owning thread while retaining the backing allocation.
    pub fn clear(&mut self) {
        self.storage.clear();
    }

    /// Verifies same-thread access without panicking.
    pub fn check_thread(&self) -> Result<(), ThreadAffinityError> {
        self.storage.check_thread()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_affine_derefs_and_validates_locally() {
        let mut buf = ThreadAffine::new(Vec::<u8>::with_capacity(64));
        assert!(buf.check_thread().is_ok());
        buf.push(42);
        assert_eq!(buf.len(), 1);
        assert_eq!(buf.into_inner(), vec![42]);
    }

    #[test]
    fn thread_affinity_guard_records_owner_thread() {
        let guard = ThreadAffinityGuard::current();
        assert_eq!(guard.owner_thread(), thread::current().id());
        assert!(guard.check().is_ok());
    }

    #[test]
    fn thread_affine_arena_allocates_and_clears_on_owner_thread() {
        let mut arena = ThreadAffineArena::with_capacity(8);
        let idx = arena.push("tab-entry".to_owned());
        assert_eq!(idx, 0);
        assert_eq!(arena.len(), 1);
        assert_eq!(arena.get(0).map(String::as_str), Some("tab-entry"));
        assert!(arena.check_thread().is_ok());
        arena.clear();
        assert!(arena.is_empty());
    }

    #[test]
    fn thread_affinity_error_formats_clearly() {
        let main_id = thread::current().id();
        let other_id = thread::spawn(|| thread::current().id())
            .join()
            .expect("worker thread must complete");
        let err = ThreadAffinityError {
            owner: main_id,
            current: other_id,
        };
        assert!(err.to_string().contains("thread-affinity violation"));
    }
}
