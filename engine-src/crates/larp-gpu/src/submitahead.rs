//! `LARP_SUBMIT_AHEAD` (off by default; `1`, `on`, `true` or `yes` turns it
//! on): offloads the title's queue submissions and
//! subsequent queue `Signal`/`Wait` calls onto a dedicated layer thread
//! (`larp-submit-ahead`), preserving strict call order while letting the
//! title's `ExecuteCommandLists` return as soon as host-side command lists are
//! detached.
//!
//! Ported from LarpCity PR #5706 (`LARP_SUBMIT_AHEAD`, GPL-3.0-or-later) and
//! adapted to VODKA's queue (`VecDeque<Held>`, `WAITING_LEN` mirror,
//! `Releaser::Queue` pass accounting).
//!
//! What runs where:
//! - On the title's thread, at `ExecuteCommandLists`: what touches the title's
//!   lists (`crate::list::detach`, `detach_parts` from the first list cut at a
//!   memory-value wait, and frame-generation's note of an upscaler dispatch).
//!   The title may reset its lists immediately once the call returns: the
//!   detached host sides (`crate::list::Detached`: its `HostList`, upload
//!   memory and draw state) are owned by the queued call, exactly as with a
//!   submission a waiting queue holds (`Held::Run`, "the title may reset the
//!   list meanwhile").
//! - On `larp-submit-ahead`, in the order of the title's calls across all
//!   queues: submission preparation and host `ExecuteCommandLists`
//!   (`crate::queue::Ahead::run`), plus any queue `Signal` or `Wait` made while
//!   queued calls are still pending.
//!
//! Drain points ([`drain`]) where the title thread waits until every call
//! queued so far has executed: `PresentX`, final queue `Release`, blocking
//! `SetEventOnCompletion` with no event handle, and a null-queue
//! `ExecuteCommandLists`. (Upstream also drains on queue `Suspend`; this tree
//! has no queue suspend method, so there is no such drain point here.)
//! Fences still signal when their flights land after the worker submits them,
//! so title fence waits remain ordered.
//!
//! Lease lifetimes are thread-independent: [`keep_small`](crate::host)'s
//! `(lease, list)` holds and `Deferred::copies_held` travel with the
//! detached lists and are kept until the flight the worker's `execute_late`
//! starts lands, whichever thread started it. `cardzones::frame()` runs on
//! the title's present after the present drain, so no detached list can race
//! it.
//!
//! Disabled automatically when `LARP_GPU_TIMING` is enabled (no late flights).
//! Logs a periodic summary line alongside the frame line ([`line`]).
//!
//! Coalesced calls (`LARP_WDDM_BATCH`, default on): the run of calls queued
//! back to back at the front of the line (queue `Signal` / `Wait` calls and
//! title submissions alike, at most [`CALL_GROUP_MOST`]) is taken from the
//! line at once ([`take_group`]) and run back to back, one lock round trip
//! and one drain broadcast for the run instead of one each, so the
//! submission behind a call (or behind another submission) goes to the host
//! queue with no trip through the line's lock between their
//! `ExecuteCommandLists` (the card's "a submission sent and not begun"
//! gaps). Each submission still goes to the host as its own submission, in
//! order: nothing is reordered, merged across a host fence signal, or held
//! back. A drain registered before the take whose target lies inside the run
//! is woken as soon as its last call has run ([`finish_early`]); one
//! registered later waits for everything pushed before it, the whole run
//! included, as before. Adapted from larp-more-better v0.6.3's
//! `LARP_WDDM_BATCH` (GPL-3.0-or-later).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

/// Maximum queued calls before the title thread waits for room (counted).
const MOST_QUEUED: usize = 64;
/// Drain the available burst in one lock acquisition. Never wait to fill it.
const CALL_GROUP_MOST: usize = MOST_QUEUED;

/// Whether a switch value turns a default-on feature off (`0`, `off`,
/// `false`, `no`; any case, surrounding blanks ignored).
fn opted_out(v: &str) -> bool {
    let v = v.trim();
    v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no")
}

/// A default-on switch's state for its value (`None`: unset): on unless
/// [`opted_out`].
fn default_on(value: Option<&str>) -> bool {
    !value.is_some_and(opted_out)
}

/// A default-off switch's state (`None`: unset): on only for an explicit opt-in.
fn default_off(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

/// Whether `LARP_SUBMIT_AHEAD` is active: off by default;
/// `LARP_SUBMIT_AHEAD=1|on|true|yes` turns it on. Read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LARP_SUBMIT_AHEAD").ok();
        if !default_off(asked.as_deref()) {
            tracing::info!("submit ahead (LARP_SUBMIT_AHEAD, default off): title queue calls run on the title's threads");
            return false;
        }
        if !crate::host::late() {
            // A warning only when it was asked for by name.
            if asked.is_some() {
                tracing::warn!("submit ahead (LARP_SUBMIT_AHEAD): requires late submission, and LARP_GPU_TIMING is set; off");
            } else {
                tracing::info!("submit ahead (LARP_SUBMIT_AHEAD): off while LARP_GPU_TIMING is set (no late submission)");
            }
            return false;
        }
        tracing::info!(
            "submit ahead (LARP_SUBMIT_AHEAD, opt-in): title queue calls run in order on larp-submit-ahead; \
             ExecuteCommandLists returns once host lists are detached"
        );
        true
    })
}

/// The submit worker's own switches, on by default
/// (`LARP_SUBMIT_AHEAD_SEND_AS_PREPARED`, `LARP_SUBMIT_AHEAD_UNTHROTTLE`).
fn enabled(name: &str) -> bool {
    default_on(std::env::var(name).ok().as_deref())
}

/// Keep the first call and its immediate successor eligible for early sends.
/// With two title submissions already outstanding, avoid splitting another
/// call into multiple flights (and more helper/epilogue passes). Queue waits
/// and signals alone never imply that there is work to overlap preparation.
/// An explicit send-as-prepared setting takes precedence over this hint.
pub(crate) fn send_as_prepared() -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        std::env::var("LARP_SUBMIT_AHEAD_SEND_AS_PREPARED").ok().map(|s| !opted_out(&s))
    });
    let early = allow_split(asked, crate::perf_flags::wddm_batch(), OUTSTANDING.load(Relaxed));
    if !early && asked.is_none() {
        add(WHOLE, 1);
    }
    early
}

fn allow_split(asked: Option<bool>, batch: bool, outstanding: u64) -> bool {
    asked.unwrap_or(!batch || outstanding < 2)
}

/// Scheduling hint only. Never used for ordering or drain completion.
static OUTSTANDING: AtomicU64 = AtomicU64::new(0);

/// A call queued for `larp-submit-ahead`.
enum Work {
    /// A detached title submission.
    Lists(crate::queue::Ahead),
    /// A queue `Signal` or `Wait`.
    Call(Box<dyn FnOnce() + Send>),
}

/// Pending calls in FIFO order, plus monotonic pushed/done counters.
struct Line {
    queue: VecDeque<(Work, Instant)>,
    pushed: u64,
    done: u64,
    blocked_producers: usize,
    drains: VecDeque<u64>,
}

impl Line {
    const fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            pushed: 0,
            done: 0,
            blocked_producers: 0,
            drains: VecDeque::new(),
        }
    }

    fn register_drain(&mut self, target: u64) {
        // Targets are snapshots of pushed under the line lock. Keep all
        // distinct targets so a second waiter cannot miss its boundary
        // while still waking up from the first broadcast.
        if self.drains.back().is_none_or(|&last| last < target) {
            self.drains.push_back(target);
        }
    }

    fn finish(&mut self, calls: usize) -> bool {
        self.done += calls as u64;
        let mut wake = false;
        while self.drains.front().is_some_and(|&at| at <= self.done) {
            self.drains.pop_front();
            wake = true;
        }
        wake
    }

    fn publish(&mut self, calls: usize) -> bool {
        let wake = self.finish(calls);
        DONE.store(self.done, SeqCst);
        if wake {
            DRAIN_AT.store(self.drains.front().copied().unwrap_or(0), SeqCst);
        }
        wake
    }
}

static LINE: Mutex<Line> = Mutex::new(Line::new());
/// Signalled when an idle worker gets work.
static GIVEN: Condvar = Condvar::new();
/// Signalled when the worker takes a call and a producer needs room.
static ROOM: Condvar = Condvar::new();
/// Signalled when the earliest pending drain reaches its target.
static RAN: Condvar = Condvar::new();
/// Lock-free mirror of [`Line::pushed`] and [`Line::done`] for [`busy`] (updated under [`LINE`]).
static PUSHED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
/// Lock-free mirror of the first of [`Line::drains`] (0: none; updated under
/// [`LINE`]): the worker looks at it between the calls of a group.
static DRAIN_AT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// True on the `larp-submit-ahead` worker thread.
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

fn lock() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether any queued calls have not yet finished running. False when off.
pub(crate) fn busy() -> bool {
    on() && PUSHED.load(SeqCst) != DONE.load(SeqCst)
}

/// Reason the title thread drained the worker ([`drain`]).
#[derive(Clone, Copy)]
pub(crate) enum Drain {
    Present = 0,
    Fence = 1,
    Release = 2,
    Other = 3,
}

// Per-interval telemetry counters.
const CALLS: usize = 0;
const LISTS: usize = 1;
const OTHER: usize = 2;
const TAKE_US: usize = 3;
const RUN_US: usize = 4;
const DELAY_US: usize = 5;
const DELAY_MOST_US: usize = 6;
const QUEUED_MOST: usize = 7;
const FULL: usize = 8;
const FULL_US: usize = 9;
const RUNS: usize = 10;
/// Drains that waited, and their microseconds, by [`Drain`] (2 slots each).
const DRAINS: usize = 11;
/// Runs begun more than [`LATE_US`] after enqueue.
const LATE: usize = DRAINS + 8;
/// Queue calls run in a group behind another ([`take_group`]).
const GROUPED: usize = LATE + 1;
const WHOLE: usize = GROUPED + 1;
const N: usize = WHOLE + 1;

/// Threshold (8 ms, half a 60 FPS frame) past which a queued run is counted late ([`LATE`]).
const LATE_US: u64 = 8_000;

static STATS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Relaxed);
}

/// Spawns `larp-submit-ahead` once; returns false if spawning failed (calls run inline).
fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| match std::thread::Builder::new().name("larp-submit-ahead".into()).spawn(worker) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "submit ahead (LARP_SUBMIT_AHEAD): failed to spawn worker thread; running inline");
            false
        }
    })
}

/// Enqueues `work` in FIFO order behind previously queued calls.
fn push(work: Work) {
    if !started() {
        run(work);
        return;
    }
    let mut line = lock();
    let mut full_since = None;
    if line.queue.len() >= MOST_QUEUED {
        full_since = Some(Instant::now());
        line.blocked_producers += 1;
        while line.queue.len() >= MOST_QUEUED {
            line = ROOM.wait(line).unwrap_or_else(|e| e.into_inner());
        }
        line.blocked_producers -= 1;
    }
    let idle = line.done == line.pushed;
    if matches!(work, Work::Lists(_)) {
        OUTSTANDING.fetch_add(1, Relaxed);
    }
    let at = Instant::now();
    line.queue.push_back((work, at));
    line.pushed += 1;
    PUSHED.store(line.pushed, SeqCst);
    let queued = line.queue.len();
    drop(line);
    if idle {
        GIVEN.notify_one();
    }
    STATS[QUEUED_MOST].fetch_max(queued as u64, Relaxed);
    if let Some(began) = full_since {
        add(FULL, 1);
        add(FULL_US, at.duration_since(began).as_micros() as u64);
    }
}

/// Enqueues a detached title submission (taken starting at `began`).
pub(crate) fn push_lists(ahead: crate::queue::Ahead, began: Instant) {
    add(CALLS, 1);
    add(LISTS, ahead.lists() as u64);
    push(Work::Lists(ahead));
    add(TAKE_US, began.elapsed().as_micros() as u64);
}

/// Enqueues a queue `Signal` or `Wait` behind pending calls ([`busy`]).
pub(crate) fn push_call(call: impl FnOnce() + Send + 'static) {
    add(OTHER, 1);
    push(Work::Call(Box::new(call)));
}

/// Waits until every call enqueued before this point has run.
/// No-op on the worker thread itself or when the switch is off.
pub(crate) fn drain(why: Drain) {
    if !busy() || WORKER.get() {
        return;
    }
    wait_all(why);
}

fn wait_all(why: Drain) {
    let began = Instant::now();
    let mut line = lock();
    let target = line.pushed;
    if line.done >= target {
        return;
    }
    line.register_drain(target);
    DRAIN_AT.store(line.drains[0], SeqCst);
    while line.done < target {
        line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(line);
    add(DRAINS + 2 * why as usize, 1);
    add(
        DRAINS + 2 * why as usize + 1,
        began.elapsed().as_micros() as u64,
    );
}

fn run(work: Work) {
    match work {
        Work::Lists(ahead) => ahead.run(),
        Work::Call(call) => call(),
    }
}

/// The front of the line, and with `coalesce` the calls queued right behind
/// it, queue calls and title submissions alike (at most
/// [`CALL_GROUP_MOST`] in all): they run back to back in their order and
/// finish together, or earlier for a drain ([`finish_early`]).
fn take_group<T>(queue: &mut VecDeque<T>, coalesce: bool, group: &mut Vec<T>) {
    let most = if coalesce { CALL_GROUP_MOST } else { 1 };
    let take = queue.len().min(most);
    group.extend(queue.drain(..take));
}

/// Whether the worker, `ran` calls into a group taken when `base` calls were
/// done, finishes them now: a drain is registered (`drain_at`, 0: none)
/// whose target they reach, and calls of the group remain (`left`; the
/// group's end finishes the rest anyway).
fn finish_early(drain_at: u64, base: u64, ran: u64, left: bool) -> bool {
    left && drain_at != 0 && drain_at <= base + ran
}

/// Worker loop for `larp-submit-ahead`: executes queued calls in strict FIFO order.
fn worker() {
    WORKER.set(true);
    crate::host::frame_thread();
    if enabled("LARP_SUBMIT_AHEAD_UNTHROTTLE") {
        crate::host::disable_thread_power_throttling();
    }
    // Match the title's submit thread priority so queued submissions are not delayed behind bulk workers.
    // SAFETY: GetCurrentThread returns a valid pseudo-handle for this thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        if let Err(error) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) {
            tracing::warn!(%error, "submit ahead: could not raise worker priority");
        }
    }
    let coalesce = crate::perf_flags::wddm_batch();
    let mut group: Vec<(Work, Instant)> = Vec::with_capacity(CALL_GROUP_MOST);
    let mut line = lock();
    loop {
        take_group(&mut line.queue, coalesce, &mut group);
        if group.is_empty() {
            line = GIVEN.wait(line).unwrap_or_else(|e| e.into_inner());
            continue;
        }
        let needs_room = line.blocked_producers != 0;
        let base = line.done;
        drop(line);
        if needs_room {
            if group.len() > 1 {
                ROOM.notify_all();
            } else {
                ROOM.notify_one();
            }
        }
        let taken = group.len();
        let (mut delay_sum, mut delay_max, mut late, mut run_us) = (0, 0, 0, 0);
        // Calls of the group already finished (for a drain inside it).
        let mut finished = 0;
        for (ran, (work, at)) in (1..).zip(group.drain(..)) {
            let began = Instant::now();
            let delay = began.duration_since(at).as_micros() as u64;
            delay_sum += delay;
            delay_max = delay_max.max(delay);
            late += u64::from(delay > LATE_US);
            let lists = matches!(work, Work::Lists(_));
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(work))).is_err() {
                // Mirror the title-thread FFI boundary where unwinding is impossible.
                tracing::error!(
                    "submit ahead (LARP_SUBMIT_AHEAD): a queued title call panicked on larp-submit-ahead; aborting"
                );
                std::process::abort();
            }
            if lists {
                OUTSTANDING.fetch_sub(1, Relaxed);
            }
            run_us += began.elapsed().as_micros() as u64;
            if finish_early(DRAIN_AT.load(SeqCst), base, ran as u64, ran < taken) {
                finish(finished..ran);
                finished = ran;
            }
        }
        add(GROUPED, taken as u64 - 1);
        add(RUNS, taken as u64);
        add(DELAY_US, delay_sum);
        STATS[DELAY_MOST_US].fetch_max(delay_max, Relaxed);
        add(LATE, late);
        add(RUN_US, run_us);
        // The rest under the lock the next take needs anyway.
        line = lock();
        if line.publish(taken - finished) {
            RAN.notify_all();
        }
    }
}

/// Counts the calls `calls` of the worker's group as done, waking the drains
/// they reach.
fn finish(calls: std::ops::Range<usize>) {
    if calls.is_empty() {
        return;
    }
    let mut line = lock();
    let wake_drains = line.publish(calls.len());
    drop(line);
    if wake_drains {
        RAN.notify_all();
    }
}

/// Logs per-frame `LARP_SUBMIT_AHEAD` telemetry alongside the periodic frame line.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let s: [u64; N] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    let per = |v: u64| v as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let runs = s[RUNS].max(1);
    let drain = |d: Drain| {
        (
            per(s[DRAINS + 2 * d as usize]),
            ms(s[DRAINS + 2 * d as usize + 1]),
        )
    };
    let (present, fence, release, other) = (
        drain(Drain::Present),
        drain(Drain::Fence),
        drain(Drain::Release),
        drain(Drain::Other),
    );
    tracing::info!(
        "submit ahead (LARP_SUBMIT_AHEAD), a frame over {frames:.0} frames: {:.1} title submissions ({:.1} lists) \
         and {:.1} signals and waits behind them; on the title's threads {:.3} ms taking the lists, {:.3} ms waiting \
         at present ({:.1}), {:.3} at a fence ({:.1}), {:.3} at queue release ({:.1}), {:.3} elsewhere ({:.1}), \
         {:.3} for room in a full line ({:.1}); on larp-submit-ahead {:.3} ms running them, begun {:.3} ms after \
         enqueue on average and {:.3} at most, {} runs over 8 ms late; at most {} calls waiting; {:.1} calls \
         (signals, waits and title submissions) taken behind another without the line's lock, {:.1} multi-list \
         calls kept whole under backlog (LARP_WDDM_BATCH)",
        per(s[CALLS]),
        per(s[LISTS]),
        per(s[OTHER]),
        ms(s[TAKE_US]),
        present.1,
        present.0,
        fence.1,
        fence.0,
        release.1,
        release.0,
        other.1,
        other.0,
        ms(s[FULL_US]),
        per(s[FULL]),
        ms(s[RUN_US]),
        s[DELAY_US] as f64 / 1e3 / runs as f64,
        s[DELAY_MOST_US] as f64 / 1e3,
        s[LATE],
        s[QUEUED_MOST],
        per(s[GROUPED]),
        per(s[WHOLE]),
    );
}

#[cfg(test)]
mod tests {
    use super::{
        CALL_GROUP_MOST, Drain, Line, Work, default_off, default_on, finish_early, opted_out, push,
        take_group, wait_all,
    };
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// Calls and submissions queued back to back are taken together in
    /// their order, up to the limit; off, one at a time.
    #[test]
    fn queued_calls_and_submissions_group_in_order() {
        let mut queue: VecDeque<u32> = [0, 2, 4, 5, 6, 8, 7, 9].into_iter().collect();
        let mut group = Vec::new();
        take_group(&mut queue, false, &mut group);
        assert_eq!(group, [0], "off: one at a time");
        group.clear();
        take_group(&mut queue, true, &mut group);
        assert_eq!(group, [2, 4, 5, 6, 8, 7, 9], "nothing reordered or left behind");
        group.clear();
        take_group(&mut queue, true, &mut group);
        assert!(group.is_empty());

        let mut calls: VecDeque<u32> = (0..2 * CALL_GROUP_MOST as u32).collect();
        take_group(&mut calls, true, &mut group);
        assert_eq!(group, (0..CALL_GROUP_MOST as u32).collect::<Vec<_>>());
        group.clear();
        take_group(&mut calls, true, &mut group);
        assert_eq!(group, (CALL_GROUP_MOST as u32..2 * CALL_GROUP_MOST as u32).collect::<Vec<_>>());
        assert!(calls.is_empty());
    }

    /// A drain whose target lies inside a group is finished as soon as its
    /// last call has run; none, or one beyond, waits for the group's end.
    #[test]
    fn a_drain_inside_a_group_finishes_it_early() {
        // Group of 4 taken at done = 10: calls 11..=14.
        assert!(!finish_early(0, 10, 1, true), "no drain");
        assert!(!finish_early(12, 10, 1, true), "target not reached yet");
        assert!(finish_early(12, 10, 2, true), "target reached mid-group");
        assert!(finish_early(11, 10, 3, true), "an earlier target is reached too");
        assert!(!finish_early(14, 10, 4, false), "the group's end finishes it");
        assert!(!finish_early(20, 10, 3, true), "a target past the group waits for its end");
    }

    /// Finishing a group counts each call, and wakes a drain whose target
    /// lies inside it.
    #[test]
    fn a_finished_group_wakes_drains_inside_it() {
        let mut line = Line::new();
        line.pushed = 5;
        line.register_drain(2);
        let woke = line.finish(3);
        assert!(woke);
        assert_eq!(line.done, 3);
        assert!(line.drains.is_empty());
    }

    #[test]
    fn opt_out_parsing_accepts_expected_values() {
        for v in ["0", " 0 ", "off", "OFF", "false", "False", "no", " NO "] {
            assert!(opted_out(v), "{v:?} turns it off");
        }
        for v in ["1", "on", "true", "yes", "", "2", "auto"] {
            assert!(!opted_out(v), "{v:?} leaves it on");
        }
    }

    /// `LARP_SUBMIT_AHEAD` is opt-in; its worker switches remain on by default.
    #[test]
    fn switches_follow_their_default_policies() {
        assert!(!default_off(None), "unset submit-ahead: off");
        for v in ["1", "on", "true", "TRUE", "yes", " 1 "] {
            assert!(default_off(Some(v)), "{v:?}: on");
        }
        for v in ["0", "off", "false", "no", " Off ", "", "auto"] {
            assert!(!default_off(Some(v)), "{v:?}: off");
        }
        assert!(default_on(None), "unset: on");
        for v in ["1", "on", "true", "TRUE", " 1 "] {
            assert!(default_on(Some(v)), "{v:?}: on");
        }
        for v in ["0", "off", "false", "no", " Off "] {
            assert!(!default_on(Some(v)), "{v:?}: off");
        }
    }

    /// Only the default can adapt to a backlog of title submissions.
    #[test]
    fn send_as_prepared_keeps_frame_start_and_explicit_overrides() {
        for outstanding in 0..=64 {
            assert_eq!(super::allow_split(None, true, outstanding), outstanding < 2);
            assert!(super::allow_split(None, false, outstanding));
            assert!(super::allow_split(Some(true), true, outstanding));
            assert!(!super::allow_split(Some(false), false, outstanding));
        }
    }

    #[test]
    fn overlapping_drains_wake_at_the_earliest_target() {
        let mut line = Line::new();
        line.pushed = 4;
        line.register_drain(2);
        line.register_drain(3);
        line.register_drain(3);
        assert!(!line.finish(1));
        assert!(line.finish(1));
        // The second waiter need not wake and register again.
        line.register_drain(4);
        assert_eq!(line.drains, [3, 4]);
        assert!(line.finish(1));
        assert!(line.finish(1));
        assert!(line.drains.is_empty());
    }

    /// Calls run in strict FIFO order even past a full line, and `wait_all` waits for completion.
    #[test]
    fn calls_run_in_order_and_a_drain_waits_for_them() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..200u32 {
            let seen = Arc::clone(&seen);
            push(Work::Call(Box::new(move || {
                if i % 50 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                seen.lock().unwrap().push(i);
            })));
        }
        wait_all(Drain::Other);
        assert_eq!(*seen.lock().unwrap(), (0..200).collect::<Vec<_>>());
    }
}
