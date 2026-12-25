//! The threads that look at the heap pass's slots together
//! (`crate::draw`, `State::run_heap_pass`). The pass runs once a frame and
//! every closing list waits for it, so a frame in which much changed (a busy
//! street, a gunfight) stood still for one thread's look at thousands of slots.
//!
//! Adapted from Tequila v0.5.1 (recompdev, 6edf4e94 and 29c67672,
//! GPL-3.0-or-later).

use std::sync::atomic::Ordering;

/// Slots named at a pass from which on the pool takes part.
pub(crate) const MIN_PARALLEL: usize = 192;
/// Slots each thread claims at a time.
pub(crate) const CHUNK: usize = 32;

fn parse(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// `LARP_PARALLEL_HEAP_PASS` (on; `0`, `off`, `false` or `no`: one thread).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse(std::env::var("LARP_PARALLEL_HEAP_PASS").ok().as_deref()))
}

fn heap_pass_worker_count() -> usize {
    let cpus = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
    (cpus / 3).clamp(3, 6)
}

#[derive(Clone, Copy)]
struct PoolJob {
    call: unsafe fn(*const ()),
    data: *const (),
    workers: usize,
}

// SAFETY: `HeapPassPool::map_chunks` builds `PoolJob` only from `F: Fn() + Sync`
// and waits until every active worker exits `call` (even on unwind) before
// returning and letting `data` go out of scope.
unsafe impl Send for PoolJob {}
unsafe impl Sync for PoolJob {}

struct DisjointMut<T>(*mut T);

impl<T> DisjointMut<T> {
    #[inline]
    fn ptr(&self) -> *mut T {
        self.0
    }
}

// SAFETY: `HeapPassPool::map_chunks` assigns disjoint `[start, end)` sub-ranges
// via `AtomicUsize::fetch_add` and joins all workers before releasing `&mut [T]`.
unsafe impl<T: Send> Send for DisjointMut<T> {}
unsafe impl<T: Send> Sync for DisjointMut<T> {}

struct PoolState {
    epoch: u64,
    job: Option<PoolJob>,
    active_workers: usize,
    panicked: Option<Box<dyn std::any::Any + Send + 'static>>,
    #[cfg(test)]
    stop: bool,
}

/// Persistent work-stealing thread pool used by the heap pass.
pub(crate) struct HeapPassPool {
    /// Serializes concurrent callers so at most one job occupies `state`.
    /// Lock order: `HEAP_PASS.running` -> `HEAP_PICKS` -> `dispatch` -> `state`.
    dispatch: std::sync::Mutex<()>,
    state: std::sync::Mutex<PoolState>,
    work_cv: std::sync::Condvar,
    done_cv: std::sync::Condvar,
    workers: std::sync::atomic::AtomicUsize,
}

impl HeapPassPool {
    fn new(requested: usize) -> std::sync::Arc<Self> {
        let pool = std::sync::Arc::new(Self {
            dispatch: std::sync::Mutex::new(()),
            state: std::sync::Mutex::new(PoolState {
                epoch: 0,
                job: None,
                active_workers: 0,
                panicked: None,
                #[cfg(test)]
                stop: false,
            }),
            work_cv: std::sync::Condvar::new(),
            done_cv: std::sync::Condvar::new(),
            workers: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut spawned = 0usize;
        for id in 0..requested {
            let shared = std::sync::Arc::clone(&pool);
            let built = std::thread::Builder::new()
                .name(format!("larp-heap-pass-{spawned}"))
                .spawn(move || shared.worker_loop(spawned));
            if built.is_ok() {
                spawned += 1;
            } else {
                tracing::warn!(worker = id, "heap_pass: failed to spawn worker thread");
            }
        }
        pool.workers.store(spawned, Ordering::Release);
        pool
    }

    fn worker_loop(&self, worker_id: usize) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadInformation, SetThreadPriority, ThreadPowerThrottling,
                THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_ABOVE_NORMAL,
            };
            // Keep parallel heap-pass workers off EcoQoS and above normal so a
            // preempted worker never stalls the owner and every closing list.
            unsafe {
                let thread = GetCurrentThread();
                let _ = SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL);
                let mut throttle = THREAD_POWER_THROTTLING_STATE {
                    Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                    StateMask: 0,
                };
                let _ = SetThreadInformation(
                    thread,
                    ThreadPowerThrottling,
                    std::ptr::addr_of_mut!(throttle).cast(),
                    std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
                );
            }
        }
        let mut seen_epoch = 0u64;
        loop {
            let (epoch, job) = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    #[cfg(test)]
                    if state.stop {
                        return;
                    }
                    if state.epoch != seen_epoch && state.job.is_some() {
                        break;
                    }
                    state = self.work_cv.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                let job = state.job.expect("checked Some above");
                (state.epoch, job)
            };
            seen_epoch = epoch;
            if worker_id >= job.workers {
                continue;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `job.data` remains valid until `active_workers` reaches 0
                // and `WaitGuard::drop` clears `state.job`.
                unsafe { (job.call)(job.data) };
            }));
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(payload) = result
                && state.panicked.is_none()
            {
                state.panicked = Some(payload);
            }
            state.active_workers -= 1;
            if state.active_workers == 0 {
                self.done_cv.notify_one();
            }
        }
    }

    /// Runs `work(idx, &mut ctx)` for every `idx` in `0..len` across the owner
    /// thread and up to `self.workers` pool workers, stealing chunks of
    /// `chunk_size` via `AtomicUsize::fetch_add` and writing each result into
    /// its disjoint slot `out[idx]`. Returns `true` when at least one worker
    /// participated.
    pub(crate) fn map_chunks<T: Send, G>(
        &self,
        len: usize,
        chunk_size: usize,
        out: &mut [T],
        init: impl Fn() -> G + Sync,
        work: impl Fn(usize, &mut G) -> T + Sync,
    ) -> bool {
        assert!(len <= out.len());
        assert!(chunk_size > 0);
        if len == 0 {
            return false;
        }
        let workers = self.workers.load(Ordering::Acquire);
        let chunks = len.div_ceil(chunk_size);
        let use_workers = workers.min(chunks.saturating_sub(1));
        if use_workers == 0 {
            let mut ctx = init();
            for (i, dst) in out[..len].iter_mut().enumerate() {
                *dst = work(i, &mut ctx);
            }
            return false;
        }
        let _dispatch = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let base = DisjointMut(out.as_mut_ptr());
        let run_thread = || {
            let mut ctx = init();
            loop {
                let start = next.fetch_add(chunk_size, Ordering::Relaxed);
                if start >= len {
                    break;
                }
                let end = (start + chunk_size).min(len);
                // SAFETY: `fetch_add` assigns strictly disjoint `[start, end)`
                // ranges inside `0..len <= out.len()`, and `out` is not touched
                // again directly until `WaitGuard` observes `active_workers == 0`.
                let slice = unsafe { std::slice::from_raw_parts_mut(base.ptr().add(start), end - start) };
                for (offset, dst) in slice.iter_mut().enumerate() {
                    *dst = work(start + offset, &mut ctx);
                }
            }
        };
        fn make_job<F: Fn() + Sync>(f: &F, workers: usize) -> PoolJob {
            unsafe fn call<F: Fn() + Sync>(data: *const ()) {
                // SAFETY: `WaitGuard` guarantees `data` stays alive until every
                // active worker finishes executing `call`.
                unsafe { (&*data.cast::<F>())() };
            }
            PoolJob { call: call::<F>, data: std::ptr::from_ref(f).cast::<()>(), workers }
        }
        struct WaitGuard<'a>(&'a HeapPassPool);
        impl Drop for WaitGuard<'_> {
            fn drop(&mut self) {
                let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                while state.active_workers > 0 {
                    state = self.0.done_cv.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                state.job = None;
            }
        }
        let run_ref = &run_thread;
        let guard = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.panicked = None;
            state.active_workers = use_workers;
            state.job = Some(make_job(run_ref, use_workers));
            state.epoch = state.epoch.wrapping_add(1);
            self.work_cv.notify_all();
            WaitGuard(self)
        };
        let owner_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_ref));
        drop(guard);
        let worker_panic = self.state.lock().unwrap_or_else(|e| e.into_inner()).panicked.take();
        if let Err(payload) = owner_result {
            std::panic::resume_unwind(payload);
        }
        if let Some(payload) = worker_panic {
            std::panic::resume_unwind(payload);
        }
        true
    }

    #[cfg(test)]
    fn shutdown(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.stop = true;
        self.work_cv.notify_all();
    }
}

pub(crate) fn pool() -> &'static HeapPassPool {
    static POOL: std::sync::OnceLock<std::sync::Arc<HeapPassPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| HeapPassPool::new(heap_pass_worker_count())).as_ref()
}

#[cfg(test)]
mod tests {
    use super::{CHUNK, HeapPassPool, parse};

    #[test]
    fn the_switch_only_turns_the_pool_off() {
        for on in [None, Some(""), Some("1"), Some("on")] {
            assert!(parse(on));
        }
        for off in ["0", "off", " FALSE ", "no"] {
            assert!(!parse(Some(off)));
        }
    }

    #[test]
    fn heap_pass_pool_matches_serial_across_sizes_epochs_and_concurrency() {
        let pool = HeapPassPool::new(4);
        let compute = |epoch: usize, i: usize| -> u64 {
            ((epoch as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                ^ ((i as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9))
        };
        for &len in &[0usize, 1, 63, 64, 192, 5_000] {
            let mut out = vec![u64::MAX; len];
            for epoch in 0..5 {
                let worked = pool.map_chunks(
                    len,
                    CHUNK,
                    &mut out,
                    || epoch,
                    |idx, ep| compute(*ep, idx),
                );
                let expected: Vec<u64> = (0..len).map(|i| compute(epoch, i)).collect();
                assert_eq!(out, expected, "len={len} epoch={epoch}");
                if len > CHUNK {
                    assert!(worked, "expected worker participation for len={len}");
                } else {
                    assert!(!worked, "expected inline run for len={len}");
                }
            }
        }
        // Concurrent callers serialize cleanly on `dispatch` without losing or mixing results.
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let handles: Vec<_> = (0..6usize)
                .map(|caller| {
                    scope.spawn(move || {
                        for round in 0..8usize {
                            let len = 192 + caller * 73 + round * 17;
                            let mut out = vec![0u64; len];
                            let tag = caller * 100 + round;
                            let worked = pool_ref.map_chunks(
                                len,
                                CHUNK,
                                &mut out,
                                || tag,
                                |idx, t| compute(*t, idx),
                            );
                            assert!(worked);
                            for (idx, &val) in out.iter().enumerate() {
                                assert_eq!(val, compute(tag, idx), "caller={caller} round={round} idx={idx}");
                            }
                        }
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
        });
        pool.shutdown();
    }

    #[test]
    fn heap_pass_pool_recovers_cleanly_after_worker_panic() {
        let pool = HeapPassPool::new(4);
        let mut out = vec![0usize; 512];
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.map_chunks(
                out.len(),
                CHUNK,
                &mut out,
                || (),
                |idx, ()| {
                    if idx == 300 {
                        panic!("intentional chunk panic");
                    }
                    idx + 1
                },
            );
        }));
        assert!(panicked.is_err());
        let mut after = vec![0usize; 256];
        let worked = pool.map_chunks(after.len(), CHUNK, &mut after, || (), |idx, ()| idx * 3);
        assert!(worked);
        assert_eq!(after, (0..256).map(|i| i * 3).collect::<Vec<_>>());
        pool.shutdown();
    }
}
