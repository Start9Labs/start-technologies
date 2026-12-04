use std::alloc::Layout;
use std::fmt;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};

use imbl::shared_ptr::SharedPointerKind;

/// An atomically counted shared pointer whose allocation lives in the value arena.
pub struct ArenaK {
    inner: NonNull<()>,
}

unsafe impl Send for ArenaK {}
unsafe impl Sync for ArenaK {}

#[repr(C)]
struct Inner<T> {
    count: AtomicUsize,
    value: T,
}

struct Allocation<T>(NonNull<Inner<T>>);

impl<T> Drop for Allocation<T> {
    fn drop(&mut self) {
        unsafe { super::dealloc(self.0.cast(), Layout::new::<Inner<T>>()) }
    }
}

impl ArenaK {
    fn alloc<T>(value: T) -> Self {
        let ptr = super::alloc(Layout::new::<Inner<T>>()).cast::<Inner<T>>();
        unsafe {
            ptr.as_ptr().write(Inner {
                count: AtomicUsize::new(1),
                value,
            })
        };
        Self { inner: ptr.cast() }
    }

    unsafe fn count<T>(&self) -> &AtomicUsize {
        unsafe { &(*self.inner.cast::<Inner<T>>().as_ptr()).count }
    }

    unsafe fn value<T>(&self) -> *mut T {
        unsafe { &raw mut (*self.inner.cast::<Inner<T>>().as_ptr()).value }
    }
}

unsafe impl SharedPointerKind for ArenaK {
    fn new<T>(v: T) -> Self {
        Self::alloc(v)
    }

    fn from_box<T>(v: Box<T>) -> Self {
        Self::alloc(*v)
    }

    unsafe fn as_ptr<T>(&self) -> *const T {
        unsafe { self.value::<T>() }
    }

    unsafe fn deref<T>(&self) -> &T {
        unsafe { &*self.value::<T>() }
    }

    unsafe fn try_unwrap<T>(self) -> Result<T, Self> {
        if unsafe { self.count::<T>() }
            .compare_exchange(1, 0, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(self);
        }
        let _allocation = Allocation(self.inner.cast::<Inner<T>>());
        Ok(unsafe { self.value::<T>().read() })
    }

    unsafe fn get_mut<T>(&mut self) -> Option<&mut T> {
        if unsafe { self.strong_count::<T>() } == 1 {
            Some(unsafe { &mut *self.value::<T>() })
        } else {
            None
        }
    }

    unsafe fn make_mut<T: Clone>(&mut self) -> &mut T {
        if unsafe { self.strong_count::<T>() } != 1 {
            let copy = Self::alloc(unsafe { self.deref::<T>() }.clone());
            // The handle remains valid if the previous destructor panics.
            let mut previous = std::mem::replace(self, copy);
            unsafe { previous.drop::<T>() };
        }
        unsafe { &mut *self.value::<T>() }
    }

    unsafe fn strong_count<T>(&self) -> usize {
        unsafe { self.count::<T>() }.load(Ordering::Acquire)
    }

    unsafe fn clone<T>(&self) -> Self {
        super::retain(unsafe { self.count::<T>() });
        Self { inner: self.inner }
    }

    unsafe fn drop<T>(&mut self) {
        if super::release(unsafe { self.count::<T>() }) {
            let _allocation = Allocation(self.inner.cast::<Inner<T>>());
            unsafe { self.value::<T>().drop_in_place() };
        }
    }
}

impl fmt::Debug for ArenaK {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("ArenaK")
    }
}
