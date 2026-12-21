// Adapted from larp-more-better v0.6.3 and VODKA v0.8.0 (GPL-3.0-or-later).
//! Sub-allocator for small CPU-visible VRAM (`GPU_UPLOAD`) buffers.
//!
//! D3D12 committed buffers are rounded up to 64 KiB by the runtime. In dense
//! scenes, the title holds 6,000+ small buffer objects (`Shadow::uploaded_copy`)
//! and write-combined taken buffers (`Shadow::owned_copy`) averaging ~2–8 KiB
//! each, wasting >350 MiB of 64 KiB alignment padding zeroes inside
//! `Pool::Copies`.
//!
//! This module packs eligible buffers (`<= MAX_SLICE`, non-readback, not in
//! the alias pool) into shared `4 MiB` `GPU_UPLOAD` (`ALLOW_UNORDERED_ACCESS`,
//! `COMMON`) slabs aligned to `ALIGN = 1536` bytes:
//!
//! - `1536 = LCM(512, 256, 16, 12, 8, 4, 2, 1)`, so every slice base offset
//!   and rounded slice length simultaneously satisfies CBV 256-byte alignment,
//!   `CopyTextureRegion` 512-byte placed footprint alignment, 12-byte
//!   `R32G32B32` typed views, and 16-byte/4-byte structured/raw views.
//! - Uploaded buffer objects (`PoolKind::Uploaded`) and taken WC buffers
//!   (`PoolKind::Taken`) use separate slab pools so different lifetimes do not
//!   interleave and pin each other's `4 MiB` slabs.
//! - Freed slices are held in a fence-gated retire queue until
//!   `host::finished() >= retired_at` before returning to their slab's free
//!   list. Reused slices are zero-initialized on the CPU (followed by
//!   `_mm_sfence()` for write-combined memory) before handover so D3D12's
//!   zero-initialized buffer invariant holds identically.
//! - Completely empty `4 MiB` slabs (`live == 0 && retiring == 0`) are dropped
//!   immediately outside the pool lock, returning VRAM to WDDM.
//! - A slice is leased by handles ([`DirectLease`]): the copy's own, and one
//!   per host descriptor that views it ([`pin_view`], VODKA v0.8.0). The
//!   slice retires only when the last handle goes, so a descriptor slot the
//!   title has not rewritten never reads a slice handed to another buffer.
//!   Every handle is paired with a COM reference to the slab its owner holds
//!   longer than the handle; a slab whose references exceed its pool's and
//!   its handles' has an unpinned viewer, and its retirements wait.
//! - Each slice reserves [`crate::descriptor::host::VIEW_SLACK`] bytes past
//!   the payload (VODKA v0.8.0 #5522), so a typed view's tail stays inside
//!   its own slice and is never clamped short.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

/// Alignment of every slice base offset and length:
/// `LCM(512, 256, 16, 12, 8, 4, 2, 1) = 1536` bytes.
pub(crate) const ALIGN: u64 = 1536;

/// Size of each backing `GPU_UPLOAD` committed buffer (`4 MiB`, multiple of 64 KiB).
const SLAB_SIZE: u64 = 4 << 20;

/// Largest usable extent inside a slab that is an exact multiple of [`ALIGN`].
const USABLE: u64 = (SLAB_SIZE / ALIGN) * ALIGN;

/// Largest slice, typed view slack included (`48 KiB = 32 * 1536`).
/// Larger buffers already achieve >= 75% efficiency in their own 64 KiB committed
/// allocation and would fragment `4 MiB` slabs.
pub(crate) const MAX_SLICE: u64 = 48 << 10;

/// Largest title buffer eligible for sub-allocation: the typed view tail
/// (VODKA v0.8.0 #5522) must stay inside the slice, even at the cap.
const MAX_PAYLOAD: u64 = MAX_SLICE - crate::descriptor::host::VIEW_SLACK;

// memory.rs builds page-wide views with resource and copy bases both at zero.
const _: () = assert!(MAX_SLICE < crate::pager::PAGE as u64);

/// Lifetime-separated pool tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PoolKind {
    Uploaded,
    Taken,
}

/// Statistics for diagnostics / logging: `[live_slabs, slab_bytes, live_slices, slice_bytes]`.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Returns `[live_slabs, slab_bytes, live_slices, slice_bytes]`.
#[allow(dead_code)]
pub(crate) fn stats() -> [u64; 4] {
    std::array::from_fn(|i| STATS[i].load(Ordering::Relaxed))
}

/// Pure free-span tracker for a single slab (coalesces adjacent spans).
#[derive(Default)]
struct FreeRuns {
    /// Offset -> length, strictly disjoint and non-adjacent.
    spans: BTreeMap<u64, u64>,
    bytes: u64,
}

impl FreeRuns {
    fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &span_len) = self.spans.iter().find(|&(_, &n)| n >= len)?;
        self.spans.remove(&at);
        if span_len > len {
            self.spans.insert(at + len, span_len - len);
        }
        self.bytes -= len;
        Some(at)
    }

    fn give(&mut self, mut at: u64, mut len: u64) {
        let added = len;
        if let Some((&prev_at, &prev_len)) = self.spans.range(..at).next_back()
            && prev_at + prev_len == at
        {
            self.spans.remove(&prev_at);
            at = prev_at;
            len += prev_len;
        }
        if let Some(&next_len) = self.spans.get(&(at + len)) {
            self.spans.remove(&(at + len));
            len += next_len;
        }
        self.spans.insert(at, len);
        self.bytes += added;
    }
}

struct Slab {
    buffer: ID3D12Resource,
    data: *mut u8,
    gpu: u64,
    ranges: SlabRanges,
    /// Live slices by offset: their length and their lease, for
    /// [`pin_view`]. An entry leaves when its lease retires.
    leases: BTreeMap<u64, (u64, Weak<LeaseCore>)>,
    /// Live [`DirectLease`] handles of this slab's slices. Each one's owner
    /// holds a COM reference to `buffer` for longer than the handle.
    handles: Arc<AtomicU32>,
}

impl Slab {
    /// Whether a COM reference to `buffer` is held by something that leases
    /// no slice: a view of the slab without a pin. Every reference beyond
    /// the pool's is paired with a handle taken after it and let go before
    /// it, so the count of handles never exceeds those references.
    fn unpinned_viewers(&self) -> bool {
        crate::host::references(&self.buffer) != 1 + self.handles.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct SlabRanges {
    /// Bytes past this offset have never been used.
    bump: u64,
    free: FreeRuns,
    live: u32,
    retiring: u32,
}

impl SlabRanges {
    fn take(&mut self, len: u64) -> Option<(u64, bool)> {
        let slice = if let Some(at) = self.free.take(len) {
            (at, true)
        } else if self.bump + len <= USABLE {
            let at = self.bump;
            self.bump += len;
            (at, false)
        } else {
            return None;
        };
        self.live += 1;
        Some(slice)
    }

    /// Whether [`SlabRanges::take`] of `len` succeeds. A slab whose free
    /// bytes in all are short of `len` is passed over without walking its
    /// spans: in a burst of small buffers most older slabs are packed full.
    fn fits(&self, len: u64) -> bool {
        self.bump + len <= USABLE || (self.free.bytes >= len && self.free.spans.values().any(|&n| n >= len))
    }

    /// Bytes of live or retiring slices.
    fn used(&self) -> u64 {
        self.bump - self.free.bytes
    }

    fn retire(&mut self) {
        self.live -= 1;
        self.retiring += 1;
    }

    /// Returns whether the slab is empty, once this retirement is complete.
    fn reclaim(&mut self, offset: u64, len: u64) -> bool {
        self.retiring -= 1;
        self.free.give(offset, len);
        self.live == 0 && self.retiring == 0
    }
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent write-combined
// mapping where each live slice owns an exclusively disjoint `[offset..offset+len)`.
unsafe impl Send for Slab {}

struct Retired {
    slab_id: u64,
    offset: u64,
    len: u64,
    retired_at: u64,
}

impl Retired {
    fn ready(&self, finished: u64) -> bool {
        self.retired_at <= finished
    }
}

struct SlabPool {
    next_id: u64,
    slabs: BTreeMap<u64, Slab>,
    retired: VecDeque<Retired>,
    last_drained: u64,
}

impl SlabPool {
    const fn new() -> Self {
        Self {
            next_id: 1,
            slabs: BTreeMap::new(),
            retired: VecDeque::new(),
            last_drained: 0,
        }
    }

    /// Drains all fence-completed retired slices back into their slabs and
    /// extracts any completely empty slabs to be dropped outside the lock.
    fn drain_retired(&mut self, finished: u64, dropped: &mut Vec<Slab>) {
        // Every new retirement targets started() + 1. Rechecking the same
        // fence on each allocation would rescan the entire pending queue.
        if finished <= self.last_drained || self.retired.is_empty() {
            return;
        }
        self.last_drained = finished;
        for _ in 0..self.retired.len() {
            let mut item = self.retired.pop_front().expect("queued direct slab slice");
            if !item.ready(finished) {
                self.retired.push_back(item);
                continue;
            }
            let empty = if let Some(slab) = self.slabs.get_mut(&item.slab_id) {
                // Host descriptors pin the slice they view (`pin_view`), so a
                // live view keeps its own slice and no other. A COM reference
                // without a handle (a view made with no pin) may still
                // address this retired slice: wait for it to go.
                if slab.unpinned_viewers() {
                    item.retired_at = crate::host::started().saturating_add(1);
                    self.retired.push_back(item);
                    continue;
                }
                slab.ranges.reclaim(item.offset, item.len)
            } else {
                false
            };
            if empty && let Some(slab) = self.slabs.remove(&item.slab_id) {
                STATS[0].fetch_sub(1, Ordering::Relaxed);
                STATS[1].fetch_sub(SLAB_SIZE, Ordering::Relaxed);
                dropped.push(slab);
            }
        }
    }

    /// Tries to allocate `alloc_len` from an existing slab ([`pick`]).
    /// Returns `(slab_id, offset, buffer, data, gpu, needs_zero)`.
    fn try_take(&mut self, alloc_len: u64, fullest: bool) -> Option<(u64, u64, ID3D12Resource, *mut u8, u64, bool)> {
        let slab_id = pick(self.slabs.iter().map(|(&id, slab)| (id, &slab.ranges)), alloc_len, fullest)?;
        let slab = self.slabs.get_mut(&slab_id)?;
        let (offset, needs_zero) = slab.ranges.take(alloc_len)?;
        Some((slab_id, offset, slab.buffer.clone(), slab.data, slab.gpu + offset, needs_zero))
    }
}

/// The slab a slice of `len` is cut from, of `slabs` in id order: the
/// oldest that fits, so the newest slabs empty and are let go first; or,
/// with `fullest` (the card's memory under pressure,
/// `crate::cardmem::pressure_level() >= 1`), the one that fits with the
/// most bytes in use (the oldest of equals), so slices pack into few slabs
/// and the sparse ones empty and return their 4 MiB sooner. Without
/// pressure the choice, and so the steady state, is as before.
fn pick<'a>(slabs: impl Iterator<Item = (u64, &'a SlabRanges)>, len: u64, fullest: bool) -> Option<u64> {
    let mut fitting = slabs.filter(|(_, ranges)| ranges.fits(len));
    if fullest {
        fitting
            .max_by_key(|&(id, ranges)| (ranges.used(), std::cmp::Reverse(id)))
            .map(|(id, _)| id)
    } else {
        fitting.next().map(|(id, _)| id)
    }
}

static UPLOADED: Mutex<SlabPool> = Mutex::new(SlabPool::new());
static TAKEN: Mutex<SlabPool> = Mutex::new(SlabPool::new());

fn pool_for(kind: PoolKind) -> &'static Mutex<SlabPool> {
    match kind {
        PoolKind::Uploaded => &UPLOADED,
        PoolKind::Taken => &TAKEN,
    }
}

/// A slice inside a `DirectSlab`, shared by every [`DirectLease`] handle of
/// it. When the last handle goes, retires the slice behind the next
/// submission so no in-flight GPU work can alias the memory before reuse.
struct LeaseCore {
    kind: PoolKind,
    slab_id: u64,
    offset: u64,
    alloc_len: u64,
}

impl LeaseCore {
    fn retire(&self, retired_at: u64) {
        STATS[2].fetch_sub(1, Ordering::Relaxed);
        STATS[3].fetch_sub(self.alloc_len, Ordering::Relaxed);
        let mut pool = pool_for(self.kind).lock().unwrap_or_else(|e| e.into_inner());
        let slab = pool.slabs.get_mut(&self.slab_id).expect("live direct slab");
        slab.ranges.retire();
        slab.leases.remove(&self.offset);
        pool.retired.push_back(Retired {
            slab_id: self.slab_id,
            offset: self.offset,
            len: self.alloc_len,
            retired_at,
        });
    }
}

impl Drop for LeaseCore {
    fn drop(&mut self) {
        // Always retire behind the NEXT submission (`started() + 1`): a lease
        // dropped while a command list is still being recorded (before
        // `Host::submit` increments `started()`) would otherwise see
        // `retired_at <= finished` and immediately free memory still referenced
        // by an unsubmitted command list.
        self.retire(crate::host::started().saturating_add(1));
    }
}

/// A handle on a slice inside a `DirectSlab`: the copy's own, or a host
/// descriptor's ([`pin_view`]). The slice retires when its last handle goes.
/// Its owner holds a COM reference to the slab for longer than the handle
/// (taken before it, let go after it: [`Slab::unpinned_viewers`]).
/// Adapted from VODKA v0.8.0 (`Arc<DirectLease>` view pinning),
/// GPL-3.0-or-later.
pub(crate) struct DirectLease {
    pub(crate) offset: u64,
    pub(crate) alloc_len: u64,
    core: Arc<LeaseCore>,
    handles: Arc<AtomicU32>,
}

impl DirectLease {
    fn of(core: Arc<LeaseCore>, handles: Arc<AtomicU32>) -> Self {
        handles.fetch_add(1, Ordering::AcqRel);
        Self { offset: core.offset, alloc_len: core.alloc_len, core, handles }
    }

    /// Another handle on the same slice. The caller must already hold its
    /// own COM reference to the slab and keep it past this handle.
    pub(crate) fn pin(&self) -> Self {
        Self::of(self.core.clone(), self.handles.clone())
    }

    /// The slice this leases, as one word: the same for every handle of
    /// it, and no other live slice's (or object's) while a handle lives.
    pub(crate) fn key(&self) -> usize {
        Arc::as_ptr(&self.core) as usize
    }
}

impl Drop for DirectLease {
    fn drop(&mut self) {
        // Count the handle out before the core: its retirement (the last
        // handle's) runs as `core` drops, after this.
        self.handles.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A new handle on the live slice of slab `resource` that byte `offset`
/// lies in, for a host descriptor about to view it; `None` if `resource` is
/// no direct slab or no live slice holds `offset` (the view is then guarded
/// only by [`Slab::unpinned_viewers`]). The caller must already hold its own
/// COM reference to `resource` and keep it past the handle.
pub(crate) fn pin_view(resource: &ID3D12Resource, offset: u64) -> Option<DirectLease> {
    if STATS[0].load(Ordering::Relaxed) == 0 {
        return None;
    }
    // SAFETY: a live resource; its description is immutable.
    if unsafe { resource.GetDesc() }.Width != SLAB_SIZE {
        return None;
    }
    use windows::core::Interface;
    let raw = resource.as_raw();
    for kind in [PoolKind::Uploaded, PoolKind::Taken] {
        let pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
        let Some(slab) = pool.slabs.values().find(|slab| slab.buffer.as_raw() == raw) else { continue };
        let (&at, (len, lease)) = slab.leases.range(..=offset).next_back()?;
        if offset >= at + len {
            return None;
        }
        // A core whose last handle is going cannot be upgraded: its slice
        // retires and the unpinned view waits on the reference count.
        let core = lease.upgrade()?;
        return Some(DirectLease::of(core, slab.handles.clone()));
    }
    None
}

/// Result of a successful sub-allocation from [`alloc`].
pub(crate) struct DirectAlloc {
    // Drop before the resource. See Slab::unpinned_viewers.
    pub(crate) lease: DirectLease,
    pub(crate) buffer: ID3D12Resource,
    pub(crate) gpu: u64,
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::renderopt::enabled_by_default("LARP_DIRECT_SLAB"))
}

/// Rounded slice length for a title buffer of `len` bytes, typed view slack
/// ([`crate::descriptor::host::VIEW_SLACK`]) included, or `None` if it
/// exceeds [`MAX_PAYLOAD`] and should use a standalone buffer.
#[inline]
fn slice_len(len: u64) -> Option<u64> {
    if len > MAX_PAYLOAD {
        return None;
    }
    Some((len + crate::descriptor::host::VIEW_SLACK).next_multiple_of(ALIGN))
}

/// Sub-allocates a zero-initialized CPU-visible VRAM slice for a small title
/// buffer (`len <= MAX_PAYLOAD`). Returns `None` if the padded size exceeds
/// the cap or if the host does not expose CPU-visible VRAM (`GPU_UPLOAD`).
pub(crate) fn alloc(kind: PoolKind, len: u64, readback: bool) -> Option<DirectAlloc> {
    let alloc_len = eligible_slice(len, readback)?;
    if !enabled() || !crate::cardmem::share_pool() {
        return None;
    }
    let host = crate::host::host()?;
    if !host.card_mapped_supported() {
        return None;
    }
    alloc_slice(host, kind, alloc_len)
}

fn eligible_slice(len: u64, readback: bool) -> Option<u64> {
    (!readback).then(|| slice_len(len)).flatten()
}

fn alloc_slice(host: &crate::host::Host, kind: PoolKind, alloc_len: u64) -> Option<DirectAlloc> {
    let finished = crate::host::finished();
    let fullest = crate::cardmem::pressure_level() >= 1;
    let mut dropped = Vec::new();
    let hit = {
        let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
        pool.drain_retired(finished, &mut dropped);
        pool.try_take(alloc_len, fullest)
    };
    drop(dropped);

    let (slab_id, offset, buffer, slab_data, gpu, needs_zero) = match hit {
        Some(h) => h,
        None => {
            // Allocate a fresh 4 MiB GPU_UPLOAD buffer outside the pool lock.
            let (buf, data) = host
                .card_mapped_buffer_as(crate::hostmem::Pool::Copies, SLAB_SIZE, true)
                .filter(|(_, data)| !data.is_null())?;
            crate::host::name(&buf, || match kind {
                PoolKind::Uploaded => "direct slab: uploaded buffer objects (4 MiB)".into(),
                PoolKind::Taken => "direct slab: taken WC buffers (4 MiB)".into(),
            });
            // SAFETY: a live buffer.
            let base_gpu = unsafe { buf.GetGPUVirtualAddress() };
            let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
            // Another recording thread may have made a slab while the device
            // call ran. Pack into it and let ours go after unlocking rather
            // than pin 4 MiB with a single live slice (VODKA v0.8.0).
            if let Some(hit) = pool.try_take(alloc_len, fullest) {
                drop(pool);
                drop(buf);
                hit
            } else {
                let slab_id = pool.next_id;
                pool.next_id += 1;
                let ret_buf = buf.clone();
                pool.slabs.insert(
                    slab_id,
                    Slab {
                        buffer: buf,
                        data,
                        gpu: base_gpu,
                        ranges: SlabRanges {
                            bump: alloc_len,
                            live: 1,
                            ..SlabRanges::default()
                        },
                        leases: BTreeMap::new(),
                        handles: Arc::default(),
                    },
                );
                STATS[0].fetch_add(1, Ordering::Relaxed);
                STATS[1].fetch_add(SLAB_SIZE, Ordering::Relaxed);
                (slab_id, 0, ret_buf, data, base_gpu, false)
            }
        }
    };

    // SAFETY: `offset + alloc_len <= USABLE <= SLAB_SIZE`; the slice is
    // exclusively owned by this `DirectAlloc` (either fresh from bump or
    // reclaimed only after `finished >= retired_at`).
    if needs_zero {
        let slice_ptr = unsafe { slab_data.add(offset as usize) };
        // SAFETY: exclusively owned write-combined slice; flush WC buffers so
        // the GPU observes zeroes before any shader reads tail padding or
        // untouched bytes.
        unsafe { zero_slice(slice_ptr, alloc_len as usize) };
    }

    STATS[2].fetch_add(1, Ordering::Relaxed);
    STATS[3].fetch_add(alloc_len, Ordering::Relaxed);

    // The slice's first handle, taken after `buffer`'s reference (see
    // Slab::unpinned_viewers), and published for `pin_view`.
    let core = Arc::new(LeaseCore { kind, slab_id, offset, alloc_len });
    let lease = {
        let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
        let slab = pool.slabs.get_mut(&slab_id).expect("live direct slab");
        slab.leases.insert(offset, (alloc_len, Arc::downgrade(&core)));
        DirectLease::of(core, slab.handles.clone())
    };
    Some(DirectAlloc { lease, buffer, gpu })
}

/// SAFETY: the caller owns `len` writable bytes at `data`, with no pending GPU access.
unsafe fn zero_slice(data: *mut u8, len: usize) {
    // SAFETY: by the contract. The fence flushes the write-combined mapping.
    unsafe {
        std::ptr::write_bytes(data, 0, len);
        #[cfg(target_arch = "x86_64")]
        std::arch::x86_64::_mm_sfence();
    }
}

/// Reclaims fence-completed retired slices and drops completely empty `4 MiB`
/// slabs across both pools (called periodically from submission trim).
pub(crate) fn reclaim() {
    let finished = crate::host::finished();
    let mut dropped = Vec::new();
    for kind in [PoolKind::Uploaded, PoolKind::Taken] {
        if let Ok(mut pool) = pool_for(kind).try_lock() {
            pool.drain_retired(finished, &mut dropped);
        }
    }
    drop(dropped);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_satisfies_all_d3d12_view_and_footprint_requirements() {
        for req in [512u64, 256, 16, 12, 8, 4, 2, 1] {
            assert_eq!(ALIGN % req, 0, "ALIGN={ALIGN} must divide {req}");
        }
        assert_eq!(MAX_SLICE % ALIGN, 0);
        assert_eq!(USABLE % ALIGN, 0);
        assert!(USABLE <= SLAB_SIZE);
        assert!(SLAB_SIZE - USABLE < ALIGN);
    }

    #[test]
    fn slice_len_reserves_view_slack_and_rejects_oversized_buffers() {
        let slack = crate::descriptor::host::VIEW_SLACK;
        for len in 0..=MAX_PAYLOAD {
            let width = slice_len(len).unwrap();
            assert_eq!(width % ALIGN, 0);
            assert!(width <= MAX_SLICE);
            assert!((slack..slack + ALIGN).contains(&(width - len)));
        }
        assert_eq!(slice_len(MAX_PAYLOAD), Some(MAX_SLICE));
        assert_eq!(slice_len(MAX_PAYLOAD + 1), None);
        assert_eq!(slice_len(u64::MAX), None);
    }

    #[test]
    fn packing_stops_before_the_unaligned_tail() {
        let mut ranges = SlabRanges::default();
        for at in (0..USABLE).step_by(ALIGN as usize) {
            assert_eq!(ranges.take(ALIGN), Some((at, false)));
        }
        assert_eq!(ranges.take(ALIGN), None);
        assert_eq!(ranges.bump, USABLE);
        ranges.retire();
        assert!(!ranges.reclaim(ALIGN, ALIGN));
        assert_eq!(ranges.take(ALIGN), Some((ALIGN, true)));
    }

    #[test]
    fn free_runs_coalesce_left_right_and_both_neighbors() {
        let mut f = FreeRuns::default();
        // Give three adjacent spans out of order: left, right, middle.
        f.give(0, ALIGN);
        f.give(2 * ALIGN, ALIGN);
        assert_eq!(f.spans.len(), 2);
        assert_eq!(f.bytes, 2 * ALIGN);

        f.give(ALIGN, ALIGN);
        assert_eq!(f.spans.len(), 1);
        assert_eq!(f.spans.get(&0), Some(&(3 * ALIGN)));
        assert_eq!(f.bytes, 3 * ALIGN);

        // Take a 2-unit slice and verify remainder.
        assert_eq!(f.take(2 * ALIGN), Some(0));
        assert_eq!(f.spans.len(), 1);
        assert_eq!(f.spans.get(&(2 * ALIGN)), Some(&ALIGN));
        assert_eq!(f.bytes, ALIGN);

        // Take the final unit.
        assert_eq!(f.take(ALIGN), Some(2 * ALIGN));
        assert!(f.spans.is_empty());
        assert_eq!(f.bytes, 0);
        assert_eq!(f.take(ALIGN), None);
    }
    #[test]
    fn fits_matches_take_and_skips_packed_slabs() {
        let mut ranges = SlabRanges::default();
        // Packed to the end of the bump, with two separate one-unit holes.
        while ranges.take(ALIGN).is_some() {}
        for at in [ALIGN, 4 * ALIGN] {
            ranges.retire();
            assert!(!ranges.reclaim(at, ALIGN));
        }
        assert_eq!(ranges.free.bytes, 2 * ALIGN);
        assert!(ranges.fits(ALIGN));
        // Enough free bytes in all, but no span of two units: no take.
        assert!(!ranges.fits(2 * ALIGN));
        assert_eq!(ranges.take(2 * ALIGN), None);
        // Short in all: rejected before walking spans.
        assert!(!ranges.fits(3 * ALIGN));
        assert_eq!(ranges.take(3 * ALIGN), None);
        assert_eq!(ranges.used(), USABLE - 2 * ALIGN);
        for len in [ALIGN, ALIGN] {
            assert!(ranges.fits(len));
            assert!(ranges.take(len).is_some());
        }
        assert!(!ranges.fits(ALIGN));
        assert_eq!(ranges.take(ALIGN), None);
        assert_eq!(ranges.used(), USABLE);
    }

    #[test]
    fn pressure_packs_into_the_fullest_slab_and_steady_state_keeps_oldest_first() {
        let mut sparse = SlabRanges::default();
        sparse.take(ALIGN).unwrap();
        let mut dense = SlabRanges::default();
        for _ in 0..8 {
            dense.take(ALIGN).unwrap();
        }
        let mut equal = SlabRanges::default();
        for _ in 0..8 {
            equal.take(ALIGN).unwrap();
        }
        let mut full = SlabRanges::default();
        while full.take(ALIGN).is_some() {}
        let slabs = [(1, &full), (2, &sparse), (3, &dense), (4, &equal)];
        // Steady state: the oldest that fits, as before.
        assert_eq!(pick(slabs.into_iter(), ALIGN, false), Some(2));
        // Under pressure: the fullest that fits (the oldest of equals), so
        // the sparse slab drains and is let go.
        assert_eq!(pick(slabs.into_iter(), ALIGN, true), Some(3));
        assert_eq!(pick([(1, &full)].into_iter(), ALIGN, true), None);
        assert_eq!(pick([(1, &full)].into_iter(), ALIGN, false), None);
        assert_eq!(pick(std::iter::empty(), ALIGN, true), None);
    }

    #[test]
    fn readback_and_large_copies_do_not_take_a_slice() {
        assert_eq!(eligible_slice(MAX_PAYLOAD, false), Some(MAX_SLICE));
        assert_eq!(eligible_slice(MAX_PAYLOAD, true), None);
        assert_eq!(eligible_slice(MAX_PAYLOAD + 1, false), None);
    }

    #[test]
    fn slab_ranges_reuse_only_fence_retired_slices_and_detect_empty() {
        let mut ranges = SlabRanges::default();
        assert_eq!(ranges.take(ALIGN), Some((0, false)));
        assert_eq!(ranges.take(ALIGN), Some((ALIGN, false)));
        ranges.retire();
        let entry = Retired {
            slab_id: 1,
            offset: 0,
            len: ALIGN,
            retired_at: 4,
        };
        assert!(!entry.ready(3));
        assert_eq!(ranges.take(ALIGN), Some((2 * ALIGN, false)));
        assert!(entry.ready(4));
        assert!(!ranges.reclaim(entry.offset, entry.len));
        assert_eq!(ranges.take(ALIGN), Some((0, true)));

        for _ in 0..3 {
            ranges.retire();
        }
        assert!(!ranges.reclaim(2 * ALIGN, ALIGN));
        assert!(!ranges.reclaim(ALIGN, ALIGN));
        assert!(ranges.reclaim(0, ALIGN));
    }

    #[test]
    fn zeroing_a_reused_slice_preserves_its_neighbors() {
        let mut bytes = [0xA5u8; 3 * ALIGN as usize];
        let start = ALIGN as usize;
        // SAFETY: this slice is private to the test.
        unsafe { zero_slice(bytes[start..].as_mut_ptr(), start) };
        assert!(bytes[..start].iter().all(|&value| value == 0xA5));
        assert!(bytes[start..2 * start].iter().all(|&value| value == 0));
        assert!(bytes[2 * start..].iter().all(|&value| value == 0xA5));
    }

    fn gpu_reads_pattern(host: &crate::host::Host, slice: &DirectAlloc, byte: u8) {
        let out = host
            .read_back_buffer(crate::hostmem::Pool::ReadBack, ALIGN)
            .expect("readback buffer");
        let list = host.new_list().expect("copy list");
        list.note_gpu_work();
        // SAFETY: an open list; the source and destination ranges are live.
        unsafe {
            list.list
                .CopyBufferRegion(&out, 0, &slice.buffer, slice.lease.offset, ALIGN)
        };
        list.close();
        host.execute(&[&list]);
        let mut data = std::ptr::null_mut();
        // SAFETY: the synchronous submission finished, and the mapped
        // readback buffer is at least ALIGN bytes.
        unsafe {
            out.Map(0, None, Some(&mut data)).expect("map readback");
            assert!(
                std::slice::from_raw_parts(data.cast::<u8>(), ALIGN as usize)
                    .iter()
                    .all(|&actual| actual == byte)
            );
            out.Unmap(0, None);
        }
    }

    fn finish_submission(host: &crate::host::Host) {
        let list = host.new_list().expect("advance retirement fence");
        list.close();
        host.execute(&[&list]);
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn d3d12_directslab_gpu_upload_zero_and_reclaim() {
        let host = crate::host::host().expect("D3D12 host");
        assert!(host.card_mapped_supported());
        let anchor = alloc(PoolKind::Taken, ALIGN, false).expect("anchor slice");
        let first = alloc(PoolKind::Taken, ALIGN, false).expect("slice to recycle");
        let mut properties = D3D12_HEAP_PROPERTIES::default();
        unsafe { first.buffer.GetHeapProperties(Some(&mut properties), None) }.expect("slab heap type");
        assert_eq!(properties.Type, D3D12_HEAP_TYPE_GPU_UPLOAD);
        let stride = anchor.lease.alloc_len;
        assert_eq!(first.lease.offset, anchor.lease.offset + stride);
        assert_eq!(
            first.gpu - unsafe { first.buffer.GetGPUVirtualAddress() },
            first.lease.offset
        );
        let mut data = std::ptr::null_mut();
        // SAFETY: this test owns the disjoint slice, and the slab
        // resource is CPU-visible for writes.
        unsafe {
            first.buffer.Map(0, None, Some(&mut data)).expect("GPU_UPLOAD mapping");
            std::ptr::write_bytes(data.cast::<u8>().add(first.lease.offset as usize), 0xAF, ALIGN as usize);
            #[cfg(target_arch = "x86_64")]
            std::arch::x86_64::_mm_sfence();
            first.buffer.Unmap(0, None);
        }
        gpu_reads_pattern(host, &first, 0xAF);
        let first_at = first.lease.offset;
        // A pinned view (a host descriptor's) keeps its own slice live.
        let pinned_view = first.buffer.clone();
        let pin = pin_view(&pinned_view, first_at + 1).expect("the view pins its slice");
        assert_eq!(pin.key(), first.lease.key());
        assert!(pin_view(&pinned_view, USABLE).is_none());
        drop(first);
        finish_submission(host);
        let other = alloc(PoolKind::Taken, ALIGN, false).expect("slice while first is pinned by a view");
        assert_eq!(other.lease.offset, first_at + stride);
        drop(pin);
        drop(pinned_view);
        // An unpinned view (a bare reference) holds every retirement back.
        let held_view = other.buffer.clone();
        finish_submission(host);
        let held = alloc(PoolKind::Taken, ALIGN, false).expect("slice while a view is unpinned");
        assert_eq!(held.lease.offset, first_at + 2 * stride);
        drop(held_view);
        let before_fence = alloc(PoolKind::Taken, ALIGN, false).expect("slice before fence");
        assert_eq!(before_fence.lease.offset, first_at + 3 * stride);
        finish_submission(host);
        let reused = alloc(PoolKind::Taken, ALIGN, false).expect("reused slice");
        assert_eq!(reused.lease.offset, first_at);
        gpu_reads_pattern(host, &reused, 0);
        drop((anchor, other, held, before_fence, reused));
        finish_submission(host);
        reclaim();
        assert_eq!(stats(), [0; 4], "the empty slab is released");
    }
}
