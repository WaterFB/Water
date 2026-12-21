//! Adapted from larp-more-better v0.6.3 (GPL-3.0-or-later).
#![deny(unsafe_code)]

use std::sync::{
    Mutex, OnceLock,
    atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
        fence,
    },
};

pub(crate) fn env_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let enabled = !std::env::var("LARP_V2_DESC_FAST").is_ok_and(|value| {
            let value = value.trim();
            ["0", "false", "off", "no"]
                .iter()
                .any(|off| value.eq_ignore_ascii_case(off))
        });
        tracing::info!(
            enabled,
            "descriptors: v2 fast descriptor copy path (LARP_V2_DESC_FAST)"
        );
        enabled
    })
}

#[repr(align(64))]
struct CachePaddedCursor(AtomicU32);

/// Each claimed bit belongs to its allocator until that owner gives it back.
/// Bits acquired during a multiword claim stay private until the claim succeeds.
pub(crate) struct AtomicSlotPool {
    total: u32,
    bits: Box<[AtomicU64]>,
    kept_mask: Box<[AtomicU64]>,
    cursor: CachePaddedCursor,
    free: AtomicU32,
}

fn low_bits(len: u32) -> u64 {
    if len == 64 { u64::MAX } else { (1 << len) - 1 }
}

/// The mask of a nonempty interval within word `w`.
fn word_mask(w: usize, start: u32, end: u32) -> u64 {
    let base = w as u32 * 64;
    let first = start.saturating_sub(base);
    let last = (end - base).min(64);
    low_bits(last) & !low_bits(first)
}

impl AtomicSlotPool {
    pub(crate) fn new(total: u32) -> Self {
        let words = total.div_ceil(64) as usize;
        let padding = if total.is_multiple_of(64) {
            0
        } else {
            !low_bits(total % 64)
        };
        Self {
            total,
            bits: (0..words)
                .map(|w| AtomicU64::new(if w + 1 == words { padding } else { 0 }))
                .collect(),
            kept_mask: (0..words).map(|_| AtomicU64::new(0)).collect(),
            cursor: CachePaddedCursor(AtomicU32::new(0)),
            free: AtomicU32::new(total),
        }
    }

    /// Includes in-flight allocations and releases until their accounting is
    /// complete. Callers use the bitmap itself to decide slot ownership.
    #[inline]
    pub(crate) fn free(&self) -> u32 {
        let free = self.free.load(Relaxed);
        // A taker can debit a slot before its releaser credits it.
        if free <= self.total { free } else { 0 }
    }

    pub(crate) fn alloc(&self, n: u32) -> Option<u32> {
        if n == 0 || n > self.total {
            return None;
        }
        let words = self.bits.len();
        let cursor = self.cursor.0.load(Relaxed) as usize % words;
        for offset in 0..words {
            let w = (cursor + offset) % words;
            let word = &self.bits[w];
            let mut bits = word.load(Relaxed);
            match n {
                1 => {
                    while bits != u64::MAX {
                        let bit = (!bits).trailing_zeros();
                        let mask = 1 << bit;
                        let prev = word.fetch_or(mask, Acquire);
                        bits = prev | mask;
                        if prev & mask == 0 {
                            self.claimed(n, w, bits == u64::MAX);
                            return Some(w as u32 * 64 + bit);
                        }
                    }
                }
                64 => {
                    if bits == 0 && word.compare_exchange(0, u64::MAX, Acquire, Relaxed).is_ok() {
                        self.claimed(n, w, true);
                        return Some(w as u32 * 64);
                    }
                }
                _ if n < 64 => {
                    while let Some(bit) = zero_run(bits, n) {
                        let claimed = bits | (low_bits(n) << bit);
                        match word.compare_exchange_weak(bits, claimed, Acquire, Relaxed) {
                            Ok(_) => {
                                self.claimed(n, w, claimed == u64::MAX);
                                return Some(w as u32 * 64 + bit);
                            }
                            Err(current) => bits = current,
                        }
                    }
                }
                _ => break,
            }
        }
        if n == 1 {
            return None;
        }

        // Search from the physical start so a run through the cursor is seen.
        let mut from = 0;
        while let Some(start) = self.find_run(from, n) {
            let end = start + n;
            let first = (start / 64) as usize;
            let last = ((end - 1) / 64) as usize;
            let mut w = first;
            while w <= last {
                let mask = word_mask(w, start, end);
                let old = self.bits[w].load(Relaxed);
                if old & mask != 0
                    || self.bits[w]
                        .fetch_update(Acquire, Relaxed, |word| {
                            (word & mask == 0).then_some(word | mask)
                        })
                        .is_err()
                {
                    break;
                }
                w += 1;
            }
            if w > last {
                self.claimed(n, last, self.bits[last].load(Relaxed) == u64::MAX);
                return Some(start);
            }
            for claimed in first..w {
                self.bits[claimed].fetch_and(!word_mask(claimed, start, end), Release);
            }
            from = start + 1;
        }
        None
    }

    fn claimed(&self, n: u32, word: usize, full: bool) {
        self.free.fetch_sub(n, Relaxed);
        if full {
            self.cursor
                .0
                .store(((word + 1) % self.bits.len()) as u32, Relaxed);
        }
    }

    fn find_run(&self, mut at: u32, n: u32) -> Option<u32> {
        let mut len = 0;
        while at < self.total {
            let offset = at % 64;
            let bits = self.bits[(at / 64) as usize].load(Relaxed) >> offset;
            if bits & 1 != 0 {
                at += bits.trailing_ones().min(self.total - at);
                len = 0;
            } else {
                let clear = bits.trailing_zeros().min(64 - offset);
                let start = at - len;
                len += clear;
                if len >= n {
                    return Some(start);
                }
                at += clear;
            }
        }
        None
    }

    pub(crate) fn mark_kept(&self, rel_slot: u32) {
        if rel_slot < self.total {
            self.kept_mask[(rel_slot / 64) as usize].fetch_or(1 << (rel_slot % 64), Release);
        }
    }

    pub(crate) fn clear_kept(&self, rel_slot: u32) {
        if rel_slot < self.total {
            self.kept_mask[(rel_slot / 64) as usize].fetch_and(!(1 << (rel_slot % 64)), Release);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_kept(&self, rel_slot: u32) -> bool {
        rel_slot < self.total
            && self.kept_mask[(rel_slot / 64) as usize].load(Acquire) & (1 << (rel_slot % 64)) != 0
    }

    /// Gives back slots from an owned allocation. The callback runs before
    /// the slot can be claimed again, so it can take the old resource safely.
    pub(crate) fn release_with(&self, at: u32, n: u32, mut on_taken_kept: impl FnMut(u32)) -> u32 {
        let end = at.saturating_add(n).min(self.total);
        if at >= end {
            return 0;
        }
        let first = (at / 64) as usize;
        let mut freed = 0;
        for w in first..=((end - 1) / 64) as usize {
            let taken = self.bits[w].load(Acquire) & word_mask(w, at, end);
            if taken == 0 {
                continue;
            }
            let kept = self.kept_mask[w].load(Acquire) & taken;
            let mut pending = kept;
            while pending != 0 {
                let bit = pending.trailing_zeros();
                on_taken_kept(w as u32 * 64 + bit);
                pending &= pending - 1;
            }
            if kept != 0 {
                self.kept_mask[w].fetch_and(!kept, Release);
            }
            let prev = self.bits[w].fetch_and(!taken, Release);
            freed += (prev & taken).count_ones();
        }
        if freed != 0 && self.free.fetch_add(freed, Relaxed) == 0 {
            self.cursor.0.store(first as u32, Relaxed);
        }
        freed
    }
}

fn zero_run(mut bits: u64, n: u32) -> Option<u32> {
    let mut offset = 0;
    while offset <= 64 - n {
        let clear = bits.trailing_zeros().min(64 - offset);
        if clear >= n {
            return Some(offset);
        }
        bits >>= clear;
        let taken = bits.trailing_ones();
        offset += clear + taken;
        if taken == 64 {
            break;
        }
        bits >>= taken;
    }
    None
}

#[cfg(test)]
const CHANGE_RING_CAP: usize = 4096;

#[derive(Default)]
struct ChangeSlot {
    seq_before: AtomicU64,
    start: AtomicU64,
    end: AtomicU64,
    seq_after: AtomicU64,
}

// The writer lock changes twice per event. Keep it and both independently
// polled sequences on separate lines, away from the immutable slot pointers.
#[repr(align(64))]
struct Apart<T>(T);

pub(super) struct AtomicChangeRing {
    slots: OnceLock<Box<[ChangeSlot]>>,
    mask: usize,
    head_seq: Apart<AtomicU64>,
}

/// A buffer change belongs to both histories. One writer orders the pair,
/// with the buffer sequence visible first. Readers never take this lock.
pub(super) struct ChangeRings {
    writer: Apart<Mutex<()>>,
    pub(super) all: AtomicChangeRing,
    pub(super) buffers: AtomicChangeRing,
}

impl ChangeRings {
    pub(super) const fn new(cap: usize) -> Self {
        Self {
            writer: Apart(Mutex::new(())),
            all: AtomicChangeRing::new(cap),
            buffers: AtomicChangeRing::new(cap),
        }
    }

    pub(super) fn push(&self, start: u64, end: u64, buffer: bool) -> u64 {
        // Allocate before taking the lock, and only on the first write.
        // With v2 off, makers consult the shared log but buffer caches
        // still need their independent count.
        let all = self.all.storage();
        let buffers = (buffer && env_enabled()).then(|| self.buffers.storage());
        let _writer = self.writer.0.lock().unwrap_or_else(|e| e.into_inner());
        if buffer {
            if let Some(slots) = buffers {
                self.buffers.publish(slots, start, end);
            } else {
                self.buffers.head_seq.0.fetch_add(1, SeqCst);
            }
        }
        self.all.publish(all, start, end)
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> (u64, u64) {
        let _writer = self.writer.0.lock().unwrap_or_else(|e| e.into_inner());
        (self.all.seq(), self.buffers.seq())
    }
}

impl AtomicChangeRing {
    const fn new(cap: usize) -> Self {
        assert!(cap.is_power_of_two());
        Self { slots: OnceLock::new(), mask: cap - 1, head_seq: Apart(AtomicU64::new(0)) }
    }

    fn storage(&self) -> &[ChangeSlot] {
        self.slots.get_or_init(|| (0..=self.mask).map(|_| ChangeSlot::default()).collect())
    }

    /// Only under ChangeRings::writer. This head is also the stage cursor.
    /// SeqCst pairs with the framed range checks in stage::invalidate.
    fn publish(&self, slots: &[ChangeSlot], start: u64, end: u64) -> u64 {
        let seq = self.head_seq.0.load(Relaxed) + 1;
        let slot = &slots[seq as usize & self.mask];
        slot.seq_before.store(seq, Relaxed);
        fence(Release);
        slot.start.store(start, Relaxed);
        slot.end.store(end, Relaxed);
        slot.seq_after.store(seq, Release);
        self.head_seq.0.store(seq, SeqCst);
        seq
    }

    #[inline]
    pub(super) fn seq(&self) -> u64 {
        self.head_seq.0.load(SeqCst)
    }

    #[inline]
    fn read(&self, slots: &[ChangeSlot], seq: u64) -> Option<(u64, u64)> {
        let slot = &slots[seq as usize & self.mask];
        if slot.seq_after.load(Acquire) != seq {
            return None;
        }
        let start = slot.start.load(Relaxed);
        let end = slot.end.load(Relaxed);
        // If either payload load saw a newer write, these fences synchronize
        // through that atomic and make the newer seq_before visible here.
        fence(Acquire);
        (slot.seq_before.load(Relaxed) == seq).then_some((start, end))
    }

    pub(super) fn met_since(&self, stamp: u64, range: (u64, u64), limit: u64) -> bool {
        let head = self.seq();
        if head <= stamp {
            return false;
        }
        let Some(slots) = self.slots.get() else { return true };
        head - stamp > limit.min(slots.len() as u64)
            || (stamp + 1..=head).rev().any(|seq| {
                self.read(slots, seq)
                    .is_none_or(|(start, end)| start < range.1 && range.0 < end)
            })
    }

    pub(super) fn changes_in(&self, after: u64, upto: u64) -> Option<Vec<(u64, u64)>> {
        if upto <= after {
            return Some(Vec::new());
        }
        let head = self.head_seq.0.load(Acquire);
        if upto > head || head - after > self.mask as u64 + 1 {
            return None;
        }
        let slots = self.slots.get()?;
        let mut changes = Vec::with_capacity((upto - after) as usize);
        for seq in (after + 1..=upto).rev() {
            changes.push(self.read(slots, seq)?);
        }
        Some(changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, Ordering::AcqRel},
    };

    #[test]
    fn atomic_slot_pool_8thread_no_duplicates_and_exact_reclaim() {
        let total = 2048 + 13;
        let pool = AtomicSlotPool::new(total);
        let live: Vec<_> = (0..total).map(|_| AtomicBool::new(false)).collect();
        let barrier = Barrier::new(8);
        std::thread::scope(|scope| {
            for worker in 0..8 {
                let (pool, live, barrier) = (&pool, &live, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for turn in 0..512 {
                        let n = [1, 16, 64, 128][(turn + worker) % 4];
                        let at = (0..1000)
                            .find_map(|_| {
                                let found = pool.alloc(n);
                                if found.is_none() {
                                    std::thread::yield_now();
                                }
                                found
                            })
                            .expect("room for all eight owners");
                        assert!(at + n <= total);
                        let mark = |slot: u32| (slot as usize + worker + turn).is_multiple_of(3);
                        for slot in at..at + n {
                            assert!(!live[slot as usize].swap(true, AcqRel), "overlap at {slot}");
                            assert!(!pool.is_kept(slot));
                            if mark(slot) {
                                pool.mark_kept(slot);
                            }
                        }

                        let mut next = (at..at + n).filter(|&slot| mark(slot));
                        for slot in at..at + n {
                            assert!(live[slot as usize].swap(false, AcqRel));
                        }
                        let freed = pool.release_with(at, n, |slot| {
                            assert_eq!(next.next(), Some(slot));
                            assert!(pool.is_kept(slot));
                            assert_ne!(
                                pool.bits[(slot / 64) as usize].load(Acquire) & (1 << (slot % 64)),
                                0
                            );
                        });
                        assert_eq!(freed, n);
                        assert_eq!(next.next(), None);
                    }
                });
            }
        });
        assert!(live.iter().all(|slot| !slot.load(Relaxed)));
        assert_eq!(pool.free(), total);
        assert_eq!(pool.alloc(total), Some(0));
        assert_eq!(pool.alloc(1), None);
        assert_eq!(
            pool.release_with(0, u32::MAX, |_| panic!("stale kept bit")),
            total
        );
        assert_eq!(pool.release_with(0, total, |_| panic!("already free")), 0);
        assert_eq!(pool.free(), total);

        let short = AtomicSlotPool::new(70);
        assert_eq!(short.alloc(1), Some(0));
        assert_eq!(
            short.alloc(64),
            Some(1),
            "64 slots across the word boundary"
        );
        assert_eq!(short.alloc(16), None, "the last word is padded");
        short.mark_kept(2);
        short.clear_kept(2);
        assert_eq!(
            short.release_with(1, 64, |_| panic!("cleared kept bit")),
            64
        );
    }

    #[test]
    fn change_readers_keep_a_full_window_while_the_writer_is_locked() {
        let rings = ChangeRings::new(4);
        assert_eq!(rings.all.changes_in(0, 0), Some(vec![]));
        assert!(!rings.all.met_since(0, (0, 1), 0));
        assert!(rings.all.slots.get().is_none());
        for i in 0..4 {
            rings.push(i, i + 1, i % 2 == 0);
        }
        {
            let _writer = rings.writer.0.lock().unwrap();
            assert_eq!(rings.all.seq(), 4);
            assert_eq!(rings.buffers.seq(), 2);
            assert_eq!(rings.all.changes_in(0, 4), Some(vec![(3, 4), (2, 3), (1, 2), (0, 1)]));
            assert_eq!(rings.all.changes_in(3, 5), None);
            assert!(!rings.all.met_since(0, (4, 5), 4));
            assert!(rings.all.met_since(0, (0, 1), 4));
            if env_enabled() {
                assert_eq!(rings.buffers.changes_in(0, 2), Some(vec![(2, 3), (0, 1)]));
            } else {
                assert!(rings.buffers.slots.get().is_none());
            }
        }
        rings.push(4, 5, false);
        assert_eq!(rings.all.changes_in(0, 1), None);
        assert_eq!(rings.all.changes_in(1, 3), Some(vec![(2, 3), (1, 2)]));
        assert!(rings.all.met_since(0, (5, 6), u64::MAX));
    }

    #[test]
    fn atomic_change_ring_8thread_no_missed_overlap_and_wrap_conservative() {
        let rings = ChangeRings::new(CHANGE_RING_CAP);
        let ring = &rings.all;
        let stamp = ring.seq();
        assert!(!ring.met_since(stamp, (0, 8), u64::MAX));
        assert_eq!(rings.push(0, 8, false), stamp + 1);
        assert_eq!(rings.push(16, 24, false), stamp + 2);
        assert!(!ring.met_since(stamp, (8, 16), u64::MAX));
        assert_eq!(
            ring.changes_in(stamp, stamp + 2),
            Some(vec![(16, 24), (0, 8)])
        );

        let barrier = Barrier::new(10);
        std::thread::scope(|scope| {
            for writer in 0..2 {
                let (rings, barrier) = (&rings, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for i in 0..CHANGE_RING_CAP as u64 {
                        let start = (i * 2 + writer + 2) * 16;
                        rings.push(start, start + 8, true);
                    }
                });
            }
            for _ in 0..8 {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..2048 {
                        assert!(ring.met_since(stamp, (1, 2), u64::MAX));
                        let head = ring.seq();
                        if let Some(changes) = ring.changes_in(head - 1, head) {
                            let [(start, end)] = changes[..] else {
                                panic!("one change per sequence")
                            };
                            assert_eq!(start % 16, 0);
                            assert_eq!(end, start + 8);
                            assert!(ring.met_since(head - 1, (start, end), u64::MAX));
                        }
                    }
                });
            }
        });
        assert_eq!(rings.counts(), (2 + 2 * CHANGE_RING_CAP as u64, 2 * CHANGE_RING_CAP as u64));
        if env_enabled() {
            let head = ring.seq();
            let after = head - CHANGE_RING_CAP as u64;
            let shared = ring.changes_in(after, head).unwrap();
            assert_eq!(rings.buffers.changes_in(after - 2, head - 2), Some(shared));
        }
        assert!(ring.met_since(stamp, (u64::MAX - 1, u64::MAX), u64::MAX));
        assert_eq!(ring.changes_in(stamp, ring.seq()), None);
        assert_eq!(ring.changes_in(stamp, stamp + 1), None);
    }

    #[test]
    fn atomic_change_ring_with_capacity_retains_streaming_bursts() {
        let rings = ChangeRings::new(1 << 14);
        let ring = &rings.all;
        let before = ring.seq();
        for i in 0..8192u64 {
            let start = (i + 1) * 64;
            rings.push(start, start + 32, false);
        }
        let after = ring.seq();
        let changes = ring
            .changes_in(before, after)
            .expect("burst within configured capacity must not overflow");
        assert_eq!(changes.len(), 8192);
        assert!(!ring.met_since(before, (0, 64), u64::MAX));
        assert!(ring.met_since(before, (64 * 4000, 64 * 4000 + 4), u64::MAX));
    }
}
