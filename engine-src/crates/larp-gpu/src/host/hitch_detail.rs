//! Breakdown of long frames (on unless `LARP_LOG_HITCH_DETAIL=0`). Like
//! HITCH_US, sample all submissions between presents. Different workers can
//! contribute to the same interval.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The steps `prep_send_ms` is made of. [`SendLaps`] charges all of its
/// time to one of them, so they add up to it.
#[derive(Clone, Copy)]
pub(super) enum SendPart {
    /// Tile mappings of reserved resources.
    Tiles,
    /// Streamed textures' mip handles.
    Mips,
    /// Textures of the title's events, and the slots that show them.
    Textures,
    /// Buffer objects used under an open write lock.
    Objects,
    /// Geometry pieces, with the slab clears and mappings they need.
    Pieces,
    /// Taken buffers and the fed heap.
    Buffers,
    /// Publishing the copy queue's work and its signal.
    CopyQueue,
    /// Copies in the card's memory brought up to date.
    Card,
    /// The uploads' signal and closing the submission's command lists.
    Close,
}

const SEND_PARTS: usize = SendPart::Close as usize + 1;

/// One submission's way through the steps of `prep_send_ms`.
pub(super) struct SendLaps {
    at: Instant,
    parts: [Duration; SEND_PARTS],
}

impl SendLaps {
    pub(super) fn new(at: Instant) -> Self {
        Self {
            at,
            parts: [Duration::ZERO; SEND_PARTS],
        }
    }

    /// Charges the time since the last mark to `part`.
    pub(super) fn mark(&mut self, part: SendPart) {
        self.mark_at(part, Instant::now());
    }

    /// The parts, with what is left up to `ready` charged to the closes.
    pub(super) fn finish(mut self, ready: Instant) -> [Duration; SEND_PARTS] {
        self.mark_at(SendPart::Close, ready);
        self.parts
    }

    fn mark_at(&mut self, part: SendPart, now: Instant) {
        self.parts[part as usize] += now - self.at;
        self.at = now;
    }
}

#[derive(Default)]
pub(super) struct Totals {
    phases: [AtomicU64; 5],
    /// Of the setup, refresh and send phases, the time their thread ran on
    /// a processor: the rest it waited or was not scheduled.
    ran: [AtomicU64; 3],
    /// Of the setup, the uploads ahead of the write-watch asking.
    early: AtomicU64,
    /// Of the refresh phase, the snapshots of ranges shaders may write.
    snapshots: AtomicU64,
    /// Lists sent to the copy queue, and the time their calls took.
    copy_calls: [AtomicU64; 2],
    /// Of the mip handles' part, bringing up textures the views need, and
    /// of that the wait for workers.
    land: [AtomicU64; 2],
    send_parts: [AtomicU64; SEND_PARTS],
    synchronous_us: AtomicU64,
    relay_us: [AtomicU64; 11],
}

pub(super) struct Sample {
    pub phases: [f64; 5],
    pub ran: [f64; 3],
    pub early: f64,
    pub snapshots: f64,
    pub copy_calls: u64,
    pub copy_calls_ms: f64,
    pub land_ms: f64,
    pub land_waited_ms: f64,
    /// By [`SendPart`].
    pub send_parts: [f64; SEND_PARTS],
    pub synchronous_ms: f64,
    pub relay_ms: f64,
    pub largest_reason: &'static str,
    pub largest_ms: f64,
}

pub(super) fn enabled() -> Option<&'static Totals> {
    static DETAIL: OnceLock<Option<Totals>> = OnceLock::new();
    DETAIL.get_or_init(|| {
        (super::hitch_threshold_us() != 0
            && std::env::var("LARP_LOG_HITCH_DETAIL").as_deref() != Ok("0"))
            .then(Totals::default)
    }).as_ref()
}

impl Totals {
    pub(super) fn locked(&self, elapsed: Duration) {
        self.add(0, elapsed);
    }

    // Both checkpoints carry the cumulative time spent settling earlier
    // flights. Only asynchronous submissions subtract it from prep_ms.
    pub(super) fn preparation(
        &self,
        start: Instant,
        (setup, first): (Instant, Duration),
        (refresh, total): (Instant, Duration),
        ready: Instant,
        late: bool,
    ) {
        let (first, total) = if late { (first, total) } else { (Duration::ZERO, Duration::ZERO) };
        self.add(1, (setup - start).saturating_sub(first));
        self.add(2, (refresh - setup).saturating_sub(total.saturating_sub(first)));
        self.add(3, ready - refresh);
    }

    /// The time on a processor between the marks around the three phases.
    pub(super) fn ran(&self, marks: [(Instant, Work); 4]) {
        for (total, pair) in self.ran.iter().zip(marks.windows(2)) {
            let ran = pair[1].1.share(pair[0].1) * (pair[1].0 - pair[0].0).as_nanos() as f64;
            total.fetch_add(ran as u64, Ordering::Relaxed);
        }
    }

    pub(super) fn early(&self, elapsed: Duration) {
        self.early.fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
    }

    pub(super) fn copy_call(&self, elapsed: Duration) {
        self.copy_calls[0].fetch_add(1, Ordering::Relaxed);
        self.copy_calls[1].fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
    }

    pub(super) fn landed(&self, all: Duration, waited: Duration) {
        self.land[0].fetch_add(all.as_nanos() as u64, Ordering::Relaxed);
        self.land[1].fetch_add(waited.as_nanos() as u64, Ordering::Relaxed);
    }

    pub(super) fn snapshots(&self, elapsed: Duration) {
        self.snapshots.fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
    }

    pub(super) fn send_parts(&self, parts: [Duration; SEND_PARTS]) {
        for (total, part) in self.send_parts.iter().zip(parts) {
            total.fetch_add(part.as_nanos() as u64, Ordering::Relaxed);
        }
    }

    // Time on the CPU from preparation through the asynchronous queue call.
    pub(super) fn sent(&self, elapsed: Duration) {
        self.add(4, elapsed);
    }

    fn add(&self, slot: usize, elapsed: Duration) {
        self.phases[slot].fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
    }

    // gpu_wait_ms includes both the synchronous submission path and CPU
    // waits for outstanding flights. Reuse those timers, not GPU timestamps.
    pub(super) fn synchronous(&self, us: u64) {
        self.synchronous_us.fetch_add(us, Ordering::Relaxed);
    }

    pub(super) fn relay(&self, why: usize, us: u64) {
        self.relay_us.get(why).unwrap_or(&self.relay_us[0]).fetch_add(us, Ordering::Relaxed);
    }

    pub(super) fn take(&self) -> Sample {
        let waits = self.relay_us.each_ref().map(|v| v.swap(0, Ordering::Relaxed));
        let (why, &largest) = waits.iter().enumerate().max_by_key(|(_, us)| **us).unwrap();
        let reason = match why {
            _ if largest == 0 => "none",
            super::WHY_SYNC => "sync",
            super::WHY_VALUE => "memory_value",
            super::WHY_STALE => "stale",
            super::WHY_READ => "read",
            super::WHY_RUN => "step",
            super::WHY_MOST => "list_limit",
            super::WHY_FENCE => "fence",
            _ => "other",
        };
        Sample {
            ran: self.ran.each_ref().map(|v| v.swap(0, Ordering::Relaxed) as f64 / 1e6),
            early: self.early.swap(0, Ordering::Relaxed) as f64 / 1e6,
            snapshots: self.snapshots.swap(0, Ordering::Relaxed) as f64 / 1e6,
            copy_calls: self.copy_calls[0].swap(0, Ordering::Relaxed),
            copy_calls_ms: self.copy_calls[1].swap(0, Ordering::Relaxed) as f64 / 1e6,
            land_ms: self.land[0].swap(0, Ordering::Relaxed) as f64 / 1e6,
            land_waited_ms: self.land[1].swap(0, Ordering::Relaxed) as f64 / 1e6,
            phases: self.phases.each_ref().map(|v| v.swap(0, Ordering::Relaxed) as f64 / 1e6),
            send_parts: self.send_parts.each_ref().map(|v| v.swap(0, Ordering::Relaxed) as f64 / 1e6),
            synchronous_ms: self.synchronous_us.swap(0, Ordering::Relaxed) as f64 / 1e3,
            relay_ms: waits.iter().map(|&v| v as f64).sum::<f64>() / 1e3,
            largest_reason: reason,
            largest_ms: largest as f64 / 1e3,
        }
    }
}

/// The calling thread's processor time so far, against the clock both are
/// counted in.
#[derive(Clone, Copy)]
pub(super) struct Work {
    cycles: u64,
    clock: u64,
}

impl Work {
    pub(super) fn now() -> Self {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
        }
        let mut cycles = 0;
        // SAFETY: the calling thread's pseudo handle and a live result; the
        // time stamp counter is there on every x86-64 processor.
        unsafe {
            QueryThreadCycleTime(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut cycles);
            Self { cycles, clock: std::arch::x86_64::_rdtsc() }
        }
    }

    /// The share of the time since `before` that the thread ran, 0 to 1.
    fn share(self, before: Self) -> f64 {
        let clock = self.clock.saturating_sub(before.clock);
        if clock == 0 {
            return 0.;
        }
        (self.cycles.saturating_sub(before.cycles) as f64 / clock as f64).min(1.)
    }
}

/// Page faults of the process, and pages the system read back in (from the
/// page file, compressed memory or files), both running counts that wrap.
#[derive(Clone, Copy, Default)]
pub(super) struct Paging {
    pub faults: u32,
    pub read: u32,
}

impl Paging {
    pub(super) fn now() -> Self {
        use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtQuerySystemInformation(class: u32, out: *mut std::ffi::c_void, len: u32, used: *mut u32) -> i32;
        }
        /// `SystemPerformanceInformation`, and `PageReadCount` in it, by
        /// 32-bit words.
        const PERFORMANCE: u32 = 2;
        const PAGE_READ_COUNT: usize = 20;
        let mut process = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        let mut system = [0u64; 128];
        let mut used = 0;
        // SAFETY: our own process and sized structures.
        let status = unsafe {
            K32GetProcessMemoryInfo(
                windows_sys::Win32::System::Threading::GetCurrentProcess(), &mut process, process.cb,
            );
            NtQuerySystemInformation(PERFORMANCE, system.as_mut_ptr().cast(), size_of_val(&system) as u32, &mut used)
        };
        let word = |i: usize| (system[i / 2] >> (32 * (i % 2))) as u32;
        Self {
            faults: process.PageFaultCount,
            read: if status >= 0 && used as usize >= 4 * (PAGE_READ_COUNT + 1) { word(PAGE_READ_COUNT) } else { 0 },
        }
    }

    pub(super) fn since(self, before: Self) -> Self {
        Self {
            faults: self.faults.wrapping_sub(before.faults),
            read: self.read.wrapping_sub(before.read),
        }
    }
}

/// Processor time so far of the whole process and of the idle processors,
/// against the clock both are counted in: whether a long frame waited or had
/// no processor left to run on.
#[derive(Clone, Copy, Default)]
pub(super) struct Load {
    process: u64,
    idle: u64,
    clock: u64,
}

impl Load {
    pub(super) fn now() -> Self {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryProcessCycleTime(process: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
            fn QueryIdleProcessorCycleTime(bytes: *mut u32, cycles: *mut u64) -> i32;
        }
        let mut process = 0;
        let mut each = [0u64; 64];
        let mut bytes = size_of_val(&each) as u32;
        // SAFETY: our own process, live results and a buffer of the size
        // named; the second call writes at most that many bytes.
        unsafe {
            QueryProcessCycleTime(windows_sys::Win32::System::Threading::GetCurrentProcess(), &mut process);
            if QueryIdleProcessorCycleTime(&mut bytes, each.as_mut_ptr()) == 0 {
                each = [0; 64];
            }
            Self { process, idle: each.iter().sum(), clock: std::arch::x86_64::_rdtsc() }
        }
    }

    /// Processors' worth of work since `before`: the process', and idle.
    pub(super) fn since(self, before: Self) -> [f64; 2] {
        let clock = self.clock.saturating_sub(before.clock).max(1) as f64;
        [(self.process, before.process), (self.idle, before.idle)]
            .map(|(now, then)| now.saturating_sub(then) as f64 / clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_calls_and_landings_are_summed_per_interval() {
        let t = Totals::default();
        let ms = Duration::from_millis;
        t.copy_call(ms(20));
        t.copy_call(ms(4));
        t.landed(ms(50), ms(45));
        let s = t.take();
        assert_eq!((s.copy_calls, s.copy_calls_ms, s.land_ms, s.land_waited_ms), (2, 24., 50., 45.));
        let s = t.take();
        assert_eq!((s.copy_calls, s.copy_calls_ms, s.land_ms, s.land_waited_ms), (0, 0., 0., 0.));
    }

    #[test]
    fn a_waiting_thread_shows_less_work_than_a_busy_one() {
        let at = Work::now();
        std::thread::sleep(Duration::from_millis(60));
        let slept = Work::now();
        let (begin, mut n) = (Instant::now(), 0u64);
        while begin.elapsed() < Duration::from_millis(60) {
            n = std::hint::black_box(n + 1);
        }
        let (idle, busy) = (slept.share(at), Work::now().share(slept));
        assert!(idle < 0.2, "{idle}");
        assert!(busy > idle && busy <= 1., "{busy}");
    }

    #[test]
    fn a_busy_process_is_told_from_idle_processors() {
        let before = Load::now();
        let (begin, mut n) = (Instant::now(), 0u64);
        while begin.elapsed() < Duration::from_millis(80) {
            n = std::hint::black_box(n + 1);
        }
        let [game, idle] = Load::now().since(before);
        let all = std::thread::available_parallelism().unwrap().get() as f64;
        assert!(game > 0.3 && game <= all * 1.2, "{game} of {all}");
        assert!((0. ..=all * 1.2).contains(&idle), "{idle} of {all}");
    }

    #[test]
    fn touching_new_memory_counts_page_faults() {
        let before = Paging::now();
        let pages = 4096;
        let mut memory = vec![0u8; pages * 4096];
        for page in memory.chunks_mut(4096) {
            page[0] = 1;
        }
        std::hint::black_box(&memory);
        let seen = Paging::now().since(before);
        // (Large allocations may come in larger steps than a page.)
        assert!(seen.faults > 0);
        assert!(Paging::now().read != 0, "the system's count is read at its place");
        let wrapped = Paging { faults: 2, read: 1 }.since(Paging { faults: u32::MAX, read: 0 });
        assert_eq!((wrapped.faults, wrapped.read), (3, 1));
    }

    #[test]
    fn report_wait_sources_per_interval_and_rank_accumulated_reasons() {
        let totals = Totals::default();
        totals.synchronous(1_250);
        totals.relay(super::super::WHY_READ, 700);
        totals.relay(super::super::WHY_MOST, 1_000);
        totals.relay(super::super::WHY_READ, 800);
        let sample = totals.take();
        assert_eq!((sample.synchronous_ms, sample.relay_ms), (1.25, 2.5));
        assert_eq!((sample.largest_reason, sample.largest_ms), ("read", 1.5));
        let empty = totals.take();
        assert_eq!((empty.synchronous_ms, empty.relay_ms, empty.largest_reason), (0., 0., "none"));
        totals.relay(usize::MAX, 1_000);
        assert_eq!(totals.take().largest_reason, "other");
    }

    #[test]
    fn separate_lock_and_queue_and_exclude_each_async_wait_once() {
        let sample = Totals::default();
        let start = Instant::now();
        let ms = Duration::from_millis;
        let setup = (start + ms(10), ms(3));
        let refresh = (start + ms(30), ms(8));
        let ready = start + ms(34);
        sample.locked(ms(5));
        sample.preparation(start, setup, refresh, ready, true);
        sample.sent(ms(6));
        assert_eq!(sample.take().phases, [5., 7., 15., 4., 6.]);
        assert_eq!(sample.take().phases, [0.; 5]);
        sample.preparation(start, setup, refresh, ready, false);
        sample.preparation(start, setup, refresh, ready, true);
        assert_eq!(sample.take().phases, [0., 17., 35., 8., 0.]);
    }

    #[test]
    fn send_parts_add_up_to_prep_send_and_a_repeated_part_accumulates() {
        let totals = Totals::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut laps = SendLaps::new(at(10));
        for (part, ms) in [
            (SendPart::Tiles, 11),
            (SendPart::Mips, 13),
            (SendPart::Textures, 16),
            (SendPart::Objects, 20),
            (SendPart::Pieces, 25),
            (SendPart::Buffers, 31),
            (SendPart::CopyQueue, 38),
            (SendPart::Tiles, 46),
            (SendPart::Card, 55),
        ] {
            laps.mark_at(part, at(ms));
        }
        totals.preparation(start, (start, Duration::ZERO), (at(10), Duration::ZERO), at(65), true);
        totals.send_parts(laps.finish(at(65)));
        let sample = totals.take();
        assert_eq!(sample.send_parts, [9., 2., 3., 4., 5., 6., 7., 9., 10.]);
        assert_eq!(sample.send_parts.iter().sum::<f64>(), sample.phases[3]);
        assert_eq!(totals.take().send_parts, [0.; SEND_PARTS]);
    }
}
