use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, Ordering};

#[repr(C)]
pub struct SeqLockSlot<T> {
    seq: AtomicU64,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for SeqLockSlot<T> {}
unsafe impl<T: Send> Sync for SeqLockSlot<T> {}

impl<T> SeqLockSlot<T> {
    pub fn new(data: T) -> Self {
        Self {
            seq: AtomicU64::new(0),
            data: UnsafeCell::new(data),
        }
    }

    pub fn write(&self, f: impl FnOnce(&mut T)) {
        let mut seq = self.seq.load(Ordering::Relaxed);
        loop {
            if seq.is_multiple_of(2)
                && let Ok(actual) = self.seq.compare_exchange_weak(
                    seq,
                    seq + 1,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
            {
                seq = actual;
                break;
            }
            std::hint::spin_loop();
            seq = self.seq.load(Ordering::Acquire);
        }

        unsafe { f(&mut *self.data.get()) };

        self.seq.store(seq + 2, Ordering::Release);
    }

    pub fn read(&self, out: &mut T) -> bool
    where
        T: Copy,
    {
        let seq_before = self.seq.load(Ordering::Acquire);
        if !seq_before.is_multiple_of(2) {
            return false;
        }

        unsafe { std::ptr::copy_nonoverlapping(self.data.get(), out, 1) };

        let seq_after = self.seq.load(Ordering::Acquire);
        seq_before == seq_after
    }

    pub fn read_spin(&self, out: &mut T)
    where
        T: Copy,
    {
        while !self.read(out) {
            std::hint::spin_loop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn concurrent_writers_are_serialized() {
        let slot = Arc::new(SeqLockSlot::new(0_u64));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let slot = Arc::clone(&slot);
                scope.spawn(move || {
                    for _ in 0..5_000 {
                        slot.write(|value| *value += 1);
                    }
                });
            }
        });

        let mut value = 0;
        slot.read_spin(&mut value);
        assert_eq!(value, 20_000);
    }
}
