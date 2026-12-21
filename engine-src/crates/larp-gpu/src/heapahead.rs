//! Ahead-of-frame view-heap buffer refreshes, adapted from larp-more-better
//! v0.6.3 (GPL-3.0-or-later). Off by default since Tequila 0.4.3 (it showed
//! skinned characters in bind pose for a frame); `LARP_HEAP_AHEAD=1` / `on`
//! pre-records at Present on a dedicated worker; an RTX
//! 4080 drive measured 1% lows 28.0 -> 30.7 FPS and stutters 1.50% -> 0.89%.
//! `0` / `off` or unset keeps it off; `order` records synchronously into a separate
//! list.
//!
//! Each recording retains its exact pass across Present and list cuts.
//! Detachment takes that closed list once, after any waits and immediately
//! before the first dependent host list. Unsubmitted work expires with its
//! last recording. Compute and direct lists have separate pools and passes.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::time::Instant;

use crate::host::HostList;
use crate::list::Detached;
use crate::object::This;

pub(crate) const ASKED: usize = usize::MAX - 0x5e;

static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const PASSES: usize = 0;
const PASS_US: usize = 1;
const SENT: usize = 2;
const DROPPED: usize = 3;
const STOOD: usize = 4;
const STOOD_US: usize = 5;
const STOOD_MOST: usize = 6;
const SERVED: usize = 7;
const INSIDE: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    Ahead,
    Order,
}

/// The mode `LARP_HEAP_AHEAD`'s value asks for: [`Mode::Off`] when unset
/// or empty (default off since 0.4.3: one-frame-late title writes left
/// skeletons in bind pose), [`Mode::Ahead`] for `1` / `on` / `true` / `yes`,
/// [`Mode::Order`] for `order`.
fn parse_mode(raw: Option<&str>) -> Mode {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Mode::Ahead,
        None | Some("" | "0" | "off" | "false" | "no") => Mode::Off,
        Some("order") => Mode::Order,
        Some(other) => {
            tracing::warn!("heap ahead: unknown LARP_HEAP_AHEAD={other}; using the default (off)");
            Mode::Off
        }
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let asked = parse_mode(std::env::var("LARP_HEAP_AHEAD").ok().as_deref());
        match asked {
            Mode::Off => Mode::Off,
            Mode::Order => {
                if !crate::host::late() {
                    tracing::warn!("LARP_HEAP_AHEAD=order needs late submissions; disabled");
                    return Mode::Off;
                }
                tracing::info!(
                    "view-heap buffer pass: separate ordered list (LARP_HEAP_AHEAD=order)"
                );
                Mode::Order
            }
            Mode::Ahead => {
                if worker().is_some() {
                    Mode::Ahead
                } else {
                    Mode::Off
                }
            }
        }
    })
}

/// Hold the title heap independently of the recorder. Replacing the registered
/// heap cannot free it under an earlier worker.
struct HeapRef(usize);

impl HeapRef {
    fn acquire(heap: usize) -> Option<Self> {
        // SAFETY: the calling recorder has the live title heap bound.
        // Never revive a heap whose last title reference is gone.
        unsafe { crate::object::add_ref_alive(heap as This) }.then(|| Self(heap))
    }
}

impl Drop for HeapRef {
    fn drop(&mut self) {
        crate::descriptor::release(self.0 as This);
    }
}

// SAFETY: only a closed, layer-owned list with no title state crosses
// threads. Ownership transfers from the recorder to one submitter.
struct Closed(Option<Detached>);
unsafe impl Send for Closed {}

enum Status<T> {
    Recording,
    Ready(T),
    Sent,
}

struct Pass<T> {
    status: Mutex<Status<T>>,
    made: Condvar,
}

impl<T> Pass<T> {
    fn new() -> Self {
        Self {
            status: Mutex::new(Status::Recording),
            made: Condvar::new(),
        }
    }

    fn finish(&self, value: T) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Status::Ready(value);
        self.made.notify_all();
    }

    fn take(&self) -> Option<T> {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*status, Status::Recording) {
            let began = Instant::now();
            while matches!(*status, Status::Recording) {
                status = self.made.wait(status).unwrap_or_else(|e| e.into_inner());
            }
            let us = began.elapsed().as_micros() as u64;
            STATS[STOOD].fetch_add(1, Relaxed);
            STATS[STOOD_US].fetch_add(us, Relaxed);
            STATS[STOOD_MOST].fetch_max(us, Relaxed);
        }
        match std::mem::replace(&mut *status, Status::Sent) {
            Status::Ready(list) => Some(list),
            _ => None,
        }
    }
}

impl Drop for Closed {
    fn drop(&mut self) {
        // The final owner dropped an unused pass. The list was never run.
        if let Some(list) = self.0.take() {
            STATS[DROPPED].fetch_add(1, Relaxed);
            crate::list::recycle(vec![list], &[]);
        }
    }
}

#[derive(Default)]
struct Stream {
    heap: Option<Arc<HeapRef>>,
    pass: Option<Arc<Pass<Closed>>>,
    used: bool,
}

static STREAMS: [Mutex<Stream>; 2] = [const {
    Mutex::new(Stream {
        heap: None,
        pass: None,
        used: false,
    })
}; 2];

struct Work {
    heap: Arc<HeapRef>,
    pass: Arc<Pass<Closed>>,
    list: HostList,
}

// SAFETY: the spare is closed, exclusively owned, and opened only on the worker.
unsafe impl Send for Work {}

impl Work {
    fn record(self) {
        let began = Instant::now();
        let heap = crate::descriptor::heap(self.heap.0 as This);
        let host = heap.host().expect("registered heap has a permanent host");
        self.list.reset();
        self.list.first_use(ASKED);
        if let Some(buffer) = host.strides_buffer() {
            self.list.keep(buffer);
        }
        crate::draw::State::heap_buffers_pass(&self.list, heap, host);
        self.list.close();
        STATS[PASSES].fetch_add(1, Relaxed);
        STATS[PASS_US].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        self.pass.finish(Closed(Some(Detached::own(self.list))));
    }
}

fn worker() -> Option<&'static mpsc::SyncSender<Work>> {
    static WORKER: OnceLock<Option<mpsc::SyncSender<Work>>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            if !crate::host::late() {
                tracing::warn!("LARP_HEAP_AHEAD (on) needs late submissions; pass stays inline");
                return None;
            }
            let (tx, rx) = mpsc::sync_channel::<Work>(2);
            let run = move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::host::frame_thread();
                    // SAFETY: the pseudo handle is always this worker's thread.
                    #[cfg(windows)]
                    unsafe {
                        use windows_sys::Win32::System::Threading::{
                            GetCurrentThread, SetThreadPriority,
                        };
                        SetThreadPriority(GetCurrentThread(), 1);
                    }
                    for work in rx {
                        work.record();
                    }
                }));
                if result.is_err() {
                    crate::host::fail(format_args!("larp-heap-ahead thread panicked"));
                }
            };
            if let Err(error) = std::thread::Builder::new()
                .name("larp-heap-ahead".into())
                .spawn(run)
            {
                tracing::warn!(%error, "heap ahead: worker unavailable, keeping inline refresh");
                return None;
            }
            tracing::info!("view-heap buffer pass: dedicated worker (LARP_HEAP_AHEAD on; 0 turns it off)");
            Some(tx)
        })
        .as_ref()
}

/// A recording may be split at a wait. Track the owning part by host list ID.
pub(crate) struct Dependency {
    list: u64,
    pass: Arc<Pass<Closed>>,
}

impl Dependency {
    pub(crate) fn before(&self, id: u64) -> Option<Detached> {
        if self.list != id {
            return None;
        }
        let list = self.pass.take()?.0.take()?;
        STATS[SENT].fetch_add(1, Relaxed);
        Some(list)
    }
}

/// On the first frame or after a heap switch, the ahead mode keeps the
/// ordinary inline path. Never promise work without a reserved host list.
pub(crate) fn request(heap: usize, list: &HostList) -> Option<Dependency> {
    let mode = mode();
    if mode == Mode::Off {
        return None;
    }
    let mut st = STREAMS[usize::from(list.compute)]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    st.used = true;
    if st.heap.as_ref().is_none_or(|h| h.0 != heap) {
        st.heap = Some(Arc::new(HeapRef::acquire(heap)?));
        st.pass = None;
    }
    let id = list.id();
    if let Some(pass) = &st.pass {
        STATS[SERVED].fetch_add(1, Relaxed);
        return Some(Dependency {
            list: id,
            pass: pass.clone(),
        });
    }
    STATS[INSIDE].fetch_add(1, Relaxed);
    if mode != Mode::Order {
        return None;
    }
    let pass = Arc::new(Pass::new());
    let work = Work {
        heap: st.heap.as_ref()?.clone(),
        pass: pass.clone(),
        list: crate::list::spare_list(list.compute)?,
    };
    st.pass = Some(pass.clone());
    drop(st);
    work.record();
    Some(Dependency { list: id, pass })
}

/// Present rotates the pass. A delayed submit still owns its old dependency.
/// A busy worker or exhausted pool leaves the next frame on the inline path.
pub(crate) fn kick() {
    let mode = mode();
    if mode == Mode::Off {
        return;
    }
    for (i, stream) in STREAMS.iter().enumerate() {
        let mut st = stream.lock().unwrap_or_else(|e| e.into_inner());
        st.pass = None;
        if !std::mem::take(&mut st.used) || mode == Mode::Order {
            st.heap = None;
            continue;
        }
        if let Some(heap) = st.heap.clone()
            && let Some(list) = crate::list::spare_list(i == 1)
        {
            let pass = Arc::new(Pass::new());
            let work = Work {
                heap,
                pass: pass.clone(),
                list,
            };
            if worker().is_some_and(|tx| tx.try_send(work).is_ok()) {
                st.pass = Some(pass);
            }
        }
    }
}

/// Logs per-frame heap-ahead stats at debug level.
pub(crate) fn report(frames: f64) {
    if mode() == Mode::Off || frames <= 0.0 || !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let v: Vec<f64> = STATS.iter().map(|a| a.swap(0, Relaxed) as f64).collect();
    tracing::debug!(
        "heap ahead (LARP_HEAP_AHEAD) per frame: {:.2} passes ({:.2} ms each), {:.2} sent ahead, {:.2} dropped; \
         submit stood {:.2}x ({:.2} ms avg, {:.1} ms max); served={:.1} inline={:.1}",
        v[PASSES] / frames,
        if v[PASSES] > 0.0 {
            v[PASS_US] / 1000.0 / v[PASSES]
        } else {
            0.0
        },
        v[SENT] / frames,
        v[DROPPED] / frames,
        v[STOOD] / frames,
        v[STOOD_US] / 1000.0 / frames,
        v[STOOD_MOST] / 1000.0,
        v[SERVED] / frames,
        v[INSIDE] / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_exe_defaults_heap_ahead_to_off() {
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(parse_mode(Some("")), Mode::Off);
        assert_eq!(parse_mode(Some("   ")), Mode::Off);
        assert_eq!(parse_mode(Some("1")), Mode::Ahead);
        assert_eq!(parse_mode(Some("on")), Mode::Ahead);
        assert_eq!(parse_mode(Some(" ON ")), Mode::Ahead);
        assert_eq!(parse_mode(Some("bogus")), Mode::Off);
    }

    #[test]
    fn heap_ahead_keeps_its_opt_out_and_ordered_opt_in() {
        for off in ["0", "off", "OFF", " 0 ", "false", "no"] {
            assert_eq!(parse_mode(Some(off)), Mode::Off, "{off:?}");
        }
        assert_eq!(parse_mode(Some("order")), Mode::Order);
        assert_eq!(parse_mode(Some(" Order ")), Mode::Order);
    }

    #[test]
    fn worker_holds_heap_until_the_last_consumer_releases_it() {
        let heap = Box::into_raw(crate::descriptor::test_view_heap()).cast();
        assert_eq!(crate::object::add_ref(heap), 1);
        let registered = Arc::new(HeapRef::acquire(heap as usize).unwrap());
        let worker = registered.clone();
        drop(registered);
        assert_eq!(crate::descriptor::release(heap), 1);
        assert_eq!(worker.0, heap as usize);
        drop(worker);
    }

    #[test]
    #[ignore = "isolated D3D12 device with LARP_HEAP_AHEAD=on or order"]
    fn real_heap_refresh_precedes_only_its_dependent_list() {
        let gpu = crate::host::host().expect("D3D12 device");
        let heap = Box::into_raw(crate::descriptor::test_view_heap()).cast();
        crate::object::add_ref(heap);
        let host = crate::descriptor::heap(heap).host().unwrap();
        let list = gpu.new_list().unwrap();
        let other = gpu.new_list().unwrap();
        assert_ne!(mode(), Mode::Off);
        let first = request(heap as usize, &list);
        let dependency = if mode() == Mode::Ahead {
            assert!(first.is_none());
            kick();
            request(heap as usize, &list).unwrap()
        } else {
            first.unwrap()
        };
        let second = request(heap as usize, &other).unwrap();
        assert!(dependency.before(other.id()).is_none());
        let refresh = dependency.before(list.id()).expect("closed pass");
        assert_ne!(refresh.host().id(), list.id());
        assert!(refresh.host().kept_for_test(host.strides_buffer().unwrap()));
        assert!(second.before(other.id()).is_none());
        crate::list::recycle(vec![refresh], &[]);
        list.close();
        list.release();
        other.close();
        other.release();
        // Drain a speculative next pass before releasing the test device.
        kick();
        let retired = std::mem::take(&mut *STREAMS[0].lock().unwrap());
        if let Some(pass) = retired.pass {
            drop(pass.take());
        }
        drop(retired.heap);
        crate::descriptor::release(heap);
    }

    #[test]
    fn one_consumer_takes_a_pass_even_if_recording_finishes_late() {
        let pass = Pass::new();
        {
            let gates = std::sync::Barrier::new(9);
            std::thread::scope(|s| {
                let consumers: Vec<_> = (0..8)
                    .map(|_| {
                        s.spawn(|| {
                            gates.wait();
                            pass.take()
                        })
                    })
                    .collect();
                gates.wait();
                pass.finish(42);
                let sent: Vec<_> = consumers
                    .into_iter()
                    .filter_map(|c| c.join().unwrap())
                    .collect();
                assert_eq!(sent, [42]);
            });
        }
        assert_eq!(pass.take(), None);
    }

    #[test]
    fn rotation_keeps_late_submissions_bound_to_their_own_pass() {
        let mut current = Arc::new(Pass::new());
        let previous = current.clone();
        current = Arc::new(Pass::new());
        current.finish(2);
        previous.finish(1);
        assert_eq!(previous.take(), Some(1));
        assert_eq!(previous.take(), None);
        assert_eq!(current.take(), Some(2));
    }
}
