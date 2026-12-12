//! A single-producer, single-consumer ring of interleaved `f32` samples.
//!
//! The mixing thread writes; the audio device's render callback reads. Samples are stored as their
//! bit patterns in atomics, so neither side takes a lock or allocates, and no `unsafe` is needed.
//! Positions count samples since the last [`Ring::reset`] and only grow.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub struct Ring {
    buf: Box<[AtomicU32]>,
    /// Samples written / read since the last reset.
    write: AtomicU64,
    read: AtomicU64,
}

impl Ring {
    /// A ring holding up to `capacity` samples.
    pub fn new(capacity: usize) -> Ring {
        let capacity = capacity.max(1);
        Ring { buf: (0..capacity).map(|_| AtomicU32::new(0)).collect(), write: AtomicU64::new(0), read: AtomicU64::new(0) }
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Samples waiting to be read.
    pub fn len(&self) -> usize {
        let (w, r) = (self.write.load(Ordering::Acquire), self.read.load(Ordering::Acquire));
        usize::try_from(w.saturating_sub(r)).unwrap_or(usize::MAX)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Room for this many more samples.
    pub fn space(&self) -> usize {
        self.capacity().saturating_sub(self.len())
    }

    /// Writer side: append as many of `data` as fit; returns how many were written.
    pub fn push(&self, data: &[f32]) -> usize {
        let n = data.len().min(self.space());
        let w = self.write.load(Ordering::Relaxed);
        let cap = self.buf.len() as u64;
        for (i, v) in data.iter().take(n).enumerate() {
            let at = ((w + i as u64) % cap) as usize;
            if let Some(slot) = self.buf.get(at) {
                slot.store(v.to_bits(), Ordering::Relaxed);
            }
        }
        self.write.store(w + n as u64, Ordering::Release);
        n
    }

    /// Reader side: fill `out` from the ring; returns how many samples were read (the rest of `out`
    /// is left as it was).
    pub fn pop(&self, out: &mut [f32]) -> usize {
        let n = out.len().min(self.len());
        let r = self.read.load(Ordering::Relaxed);
        let cap = self.buf.len() as u64;
        for (i, o) in out.iter_mut().take(n).enumerate() {
            let at = ((r + i as u64) % cap) as usize;
            if let Some(slot) = self.buf.get(at) {
                *o = f32::from_bits(slot.load(Ordering::Relaxed));
            }
        }
        self.read.store(r + n as u64, Ordering::Release);
        n
    }

    /// Empty the ring. Only while neither side is running (between plays).
    pub fn reset(&self) {
        self.read.store(0, Ordering::Release);
        self.write.store(0, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::Ring;

    #[test]
    fn samples_come_out_in_order_across_the_wrap() {
        let r = Ring::new(5);
        assert_eq!(r.push(&[1.0, 2.0, 3.0]), 3);
        let mut out = [0.0; 2];
        assert_eq!(r.pop(&mut out), 2);
        assert_eq!(out, [1.0, 2.0]);
        // wraps past the end of the buffer
        assert_eq!(r.push(&[4.0, 5.0, 6.0, 7.0, 8.0]), 4, "only the free space is written");
        let mut out = [0.0; 6];
        assert_eq!(r.pop(&mut out), 5);
        assert_eq!(&out[..5], &[3.0, 4.0, 5.0, 6.0, 7.0]);
        assert!(r.is_empty());
    }
}
