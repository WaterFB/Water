//! DualSense haptics (`LARP_DS_HAPTICS`, default on when a PlayStation
//! controller is detected; `0` disables): the PS5 build's haptic sounds,
//! played on the controller's actuators. Ported from lobomfz/VIctory-xmem#273
//! (`crates/victory-loader/src/haptics.rs`, f9b5585), Windows only.
//!
//! Sounds meant for the pad's actuators carry effect route 7, which both
//! builds' mixers send to the `PadHaptics` mix group. A mix group is one of
//! the title's software submixes: per channel, a buffer of 256 floats each
//! mixer frame (pointers at group+0x670, channel count at group+0x7d0). The
//! PS5 build hands that stereo submix to its pad's haptics port; the Xbox
//! build makes the same group but gives it no output (no sends, nothing at
//! group+0x7b0), so it reaches no speaker.
//!
//! A hook in front of the mixer's per-group output step (`0x144e59960`, run
//! on the title's mixer thread once per frame for each live group) copies
//! that group's two channels into a ring; a thread of ours plays the ring on
//! channels 3 and 4 (the actuators) of the controller's 4-channel USB audio
//! endpoint, "Speakers (DualSense Wireless Controller)", through WASAPI in
//! shared mode. Route 6 is the pad speaker. This build folds it into route 2
//! instead of creating a Pad group. With USB playback available and
//! LARP_DS_SPEAKER=1 we restore that group and play it on channels 1 and 2
//! (off by default: the pad speaker stays silent unless asked for;
//! LARP_DS_SPEAKER_GAIN_DB defaults to 0 dB). The mixer can skip either
//! group independently, so each has its own queue.
//!
//! Gain: the title's audio settings give haptics +14 dB on PC with a PS5
//! controller (`Haptics_PC_With_PS5_Controller_Gain`, our case: Windows
//! audio to the controller) and +20 dB on the PS5 (`Haptics_PS5_Gain`); the
//! Xbox build applies neither. The default is +8 dB: in play the group peaks
//! around -5 dBFS, so +14 clips the loudest events, and +8 felt right on a
//! wired pad. `LARP_HAPTICS_GAIN_DB` overrides it. `LARP_HAPTICS_LOG=1`
//! logs the group's state once and the levels and frame counts every few
//! seconds.

#[cfg(windows)]
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

#[cfg(all(windows, feature = "diagnostics"))]
mod cadence;

/// The mixer's per-group output step (title offset) and its first 17 bytes
/// (`push rsi; push rdi; push rbx; sub rsp, 0xa0; mov rsi, [rcx+0x7b0]`, all
/// position independent).
const OUTPUT_STEP: usize = 0x4e5_9960;
const OUTPUT_PROLOGUE: [u8; 17] = [
    0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00, 0x00, 0x00, 0x48, 0x8b, 0xb1, 0xb0, 0x07, 0x00,
    0x00,
];
/// The mix group manager (a pointer, title offset) and the `PadHaptics`
/// group's index (u16, a field of the audio engine object at 0x14aa31d00).
const MANAGER: usize = 0xa92_4088;
const PAD_HAPTICS_ID: usize = 0xaa3_6944;
/// In the manager: group count (u32) and the groups (pointer).
const GROUP_COUNT: usize = 0x14;
const GROUPS: usize = 0x18;
const GROUP_SIZE: usize = 0x820;
/// In a group: channel buffer pointers, channel count, output object,
/// output (send) count.
const GROUP_BUFFERS: usize = 0x670;
const GROUP_CHANNELS: usize = 0x7d0;
const GROUP_OUTPUT: usize = 0x7b0;
const GROUP_SENDS: usize = 0x7cc;

/// Samples per channel in a mixer frame.
const FRAME: usize = 256;
/// The mixer's and the controller's rate.
const RATE: u32 = 48_000;
/// Ring capacity in stereo frames (~85 ms); older audio is dropped beyond it.
const RING: usize = 4096;
/// Most frames kept waiting for the player (~43 ms).
const BACKLOG: usize = 2048;
const DEFAULT_GAIN_DB: f32 = 8.0;

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static PLAYER_STARTED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LIVE_DISABLED: AtomicBool = AtomicBool::new(false);
static STOPPING: AtomicBool = AtomicBool::new(false);
static LOG: AtomicBool = AtomicBool::new(false);
static DESCRIBED: AtomicBool = AtomicBool::new(false);
/// Linear gain, as f32 bits.
static GAIN: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HapticsSetting {
    Off,
    Auto,
    ForceOn,
}

fn parse_haptics_setting(raw: Option<&str>) -> HapticsSetting {
    let Some(val) = raw.map(str::trim) else {
        return HapticsSetting::Auto;
    };
    if val.is_empty() {
        return HapticsSetting::Auto;
    }
    if val == "0"
        || val.eq_ignore_ascii_case("off")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
    {
        return HapticsSetting::Off;
    }
    if val == "1"
        || val.eq_ignore_ascii_case("on")
        || val.eq_ignore_ascii_case("true")
        || val.eq_ignore_ascii_case("yes")
    {
        return HapticsSetting::ForceOn;
    }
    HapticsSetting::Auto
}

/// Stereo frames from the mixer to the player.
struct Ring {
    data: Box<[[f32; 2]]>,
    start: usize,
    len: usize,
    /// For the log: mixer frames seen, frames dropped, peak before gain.
    frames: u64,
    dropped: u64,
    peak: f32,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            data: vec![[0.0; 2]; capacity].into_boxed_slice(),
            start: 0,
            len: 0,
            frames: 0,
            dropped: 0,
            peak: 0.0,
        }
    }

    fn push(&mut self, left: &[f32], right: &[f32]) {
        let cap = self.data.len();
        for (&l, &r) in left.iter().zip(right) {
            if self.len == cap {
                self.start = (self.start + 1) % cap;
                self.len -= 1;
                self.dropped += 1;
            }
            self.data[(self.start + self.len) % cap] = [l, r];
            self.len += 1;
            self.peak = self.peak.max(l.abs()).max(r.abs());
        }
        self.frames += 1;
    }

    /// Takes up to `out.len()` frames; returns how many.
    fn pop_into(&mut self, out: &mut [[f32; 2]]) -> usize {
        let n = out.len().min(self.len);
        let cap = self.data.len();
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.data[(self.start + i) % cap];
        }
        self.start = (self.start + n) % cap;
        self.len -= n;
        n
    }

    /// Drops the oldest frames beyond `max`, so latency stays bounded when
    /// the mixer runs a little faster than the controller.
    fn trim(&mut self, max: usize) {
        if self.len > max {
            let extra = self.len - max;
            self.start = (self.start + extra) % self.data.len();
            self.len = max;
            self.dropped += extra as u64;
        }
    }

    fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
    }
}

static RING_STATE: Mutex<Option<Ring>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Ring>> {
    RING_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// Single mixer producer, single WASAPI consumer. Publish complete blocks only.
// Never wait on the actuator mutex or allocate in a speaker callback.
struct SpeakerQueue {
    samples: [AtomicU64; RING],
    write: AtomicUsize,
    read: AtomicUsize,
}

impl SpeakerQueue {
    const fn new() -> Self {
        Self {
            samples: [const { AtomicU64::new(0) }; RING],
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    fn push(&self, left: &[f32; FRAME], right: &[f32; FRAME]) {
        let write = self.write.load(Ordering::Relaxed);
        if write.wrapping_sub(self.read.load(Ordering::Acquire)) > RING - FRAME {
            return;
        }
        for (i, (&l, &r)) in left.iter().zip(right).enumerate() {
            let pair = u64::from(l.to_bits()) | (u64::from(r.to_bits()) << 32);
            self.samples[write.wrapping_add(i) % RING].store(pair, Ordering::Relaxed);
        }
        self.write
            .store(write.wrapping_add(FRAME), Ordering::Release);
    }

    fn pop_into(&self, out: &mut [[f32; 2]]) -> usize {
        let read = self.read.load(Ordering::Relaxed);
        let end = self.write.load(Ordering::Acquire);
        let available = end.wrapping_sub(read).min(BACKLOG);
        let start = end.wrapping_sub(available);
        let count = available.min(out.len());
        for (i, sample) in out[..count].iter_mut().enumerate() {
            let pair = self.samples[start.wrapping_add(i) % RING].load(Ordering::Relaxed);
            *sample = [
                f32::from_bits(pair as u32),
                f32::from_bits((pair >> 32) as u32),
            ];
        }
        // A concurrent mute/clear wins over this read.
        if self
            .read
            .compare_exchange(
                read,
                start.wrapping_add(count),
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            count
        } else {
            0
        }
    }

    fn clear(&self) {
        // Mute and endpoint loss can coincide. Never rewind a newer clear.
        let _ = self
            .read
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |_| {
                Some(self.write.load(Ordering::Acquire))
            });
    }
}

static SPEAKER_QUEUE: SpeakerQueue = SpeakerQueue::new();
static SPEAKER_GAIN: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

fn interleave(
    haptics: &[[f32; 2]],
    gain: f32,
    speaker: &[[f32; 2]],
    speaker_gain: f32,
    channels: usize,
    out: &mut [f32],
) {
    out.fill(0.0);
    if channels < 4 {
        return;
    }
    for (frame, o) in haptics.iter().zip(out.chunks_exact_mut(channels)) {
        o[2] = (frame[0] * gain).clamp(-1.0, 1.0);
        o[3] = (frame[1] * gain).clamp(-1.0, 1.0);
    }
    for (frame, o) in speaker.iter().zip(out.chunks_exact_mut(channels)) {
        for (dst, &sample) in o.iter_mut().zip(frame) {
            if sample.is_finite() {
                *dst = (sample * speaker_gain).clamp(-1.0, 1.0);
            }
        }
    }
}

/// The actuator gain's range in dB, for the variable and the F10 row alike.
const GAIN_DB_RANGE: std::ops::RangeInclusive<f32> = -24.0..=24.0;

/// The linear actuator gain for `db`, clamped to [`GAIN_DB_RANGE`]; `None`
/// for NaN or an infinity.
fn linear_gain(db: f32) -> Option<f32> {
    db.is_finite()
        .then(|| 10f32.powf(db.clamp(*GAIN_DB_RANGE.start(), *GAIN_DB_RANGE.end()) / 20.0))
}

/// The start gain from `LARP_HAPTICS_GAIN_DB`'s text: [`DEFAULT_GAIN_DB`]
/// when it is unset or not a number, and clamped like the F10 row, so a
/// value such as `40` cannot turn every effect into a clipped full-strength
/// buzz.
fn gain_from_text(text: Option<&str>) -> f32 {
    let db = text
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|db| db.is_finite());
    if let Some(db) = db.filter(|db| !GAIN_DB_RANGE.contains(db)) {
        tracing::warn!(db, "LARP_HAPTICS_GAIN_DB is outside -24..+24 dB; clamped");
    }
    db.and_then(linear_gain)
        .unwrap_or_else(|| 10f32.powf(DEFAULT_GAIN_DB / 20.0))
}

fn gain_from_env() -> f32 {
    gain_from_text(std::env::var("LARP_HAPTICS_GAIN_DB").ok().as_deref())
}

fn speaker_enabled(text: Option<&str>) -> bool {
    parse_haptics_setting(text) == HapticsSetting::ForceOn
}

fn speaker_gain(text: Option<&str>) -> f32 {
    text.and_then(|v| v.trim().parse().ok())
        .and_then(linear_gain)
        .unwrap_or(1.0)
}

/// The `PadHaptics` group, once the title has made it.
///
/// # Safety
/// The title's image is mapped at `base`.
unsafe fn pad_haptics_group(base: usize) -> Option<usize> {
    // SAFETY: globals of the mapped image; the manager and its groups are the
    // title's, alive while its mixer runs.
    unsafe {
        let manager = std::ptr::read_volatile((base + MANAGER) as *const usize);
        if manager == 0 {
            return None;
        }
        let id = std::ptr::read_volatile((base + PAD_HAPTICS_ID) as *const u16);
        let count = std::ptr::read_volatile((manager + GROUP_COUNT) as *const u32);
        let groups = std::ptr::read_volatile((manager + GROUPS) as *const usize);
        (id != 0xffff && u32::from(id) < count && groups != 0)
            .then(|| groups + usize::from(id) * GROUP_SIZE)
    }
}

/// # Safety
/// The group belongs to the current output callback. Non-null channel
/// buffers hold FRAME floats and may only be borrowed during that callback.
unsafe fn buffers<'a>(group: usize) -> Option<(&'a [f32; FRAME], &'a [f32; FRAME])> {
    if group == 0 {
        return None;
    }
    unsafe {
        let channels = *((group + GROUP_CHANNELS) as *const u32);
        if !(1..=16).contains(&channels) {
            return None;
        }
        let buffers = (group + GROUP_BUFFERS) as *const *const [f32; FRAME];
        let left = *buffers;
        let right = if channels == 1 { left } else { *buffers.add(1) };
        if !left.is_aligned() || !right.is_aligned() {
            return None;
        }
        Some((left.as_ref()?, right.as_ref()?))
    }
}

#[cfg(windows)]
fn absolute_jump(to: usize) -> [u8; 14] {
    let mut jump = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    jump[6..].copy_from_slice(&(to as u64).to_le_bytes());
    jump
}

// The Scarlett route-6 restore follows the Pad group analysis in
// larp-more-better v0.6.1 and v0.6.3 (#132, GPL-3.0-or-later).
// No police radio or other source overrides.
#[cfg(windows)]
mod speaker {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEM_RELEASE, MEM_RESERVE,
        MemExtendedParameterAddressRequirements, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_READWRITE, VirtualAlloc2, VirtualFree, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    const REGISTER_TAIL: usize = 0x5cb_302b;
    const REGISTER: usize = 0x58f_baa0;
    const CREATE: usize = 0x180_e380;
    const REWRITE: usize = 0x4de_69cf;
    const TABLE: usize = 0x674_f470; // signed offsets relative to TABLE, starting with route 2
    const ROUTE6: usize = TABLE + (6 - 2) * 4;
    const SELECT: usize = 0x4de_6bc0;
    const CASE6: usize = 0x4de_6fbc;
    const SEND: usize = 0x4de_7800;
    const CAPACITY: usize = 0x10;
    const REGISTERED: usize = 0x1240;
    const REGISTERED_COUNT: usize = 0x12d0;
    const REGISTERED_MAX: u32 = ((REGISTERED_COUNT - REGISTERED) / 8) as u32;

    // The stock route-6 lookup returns zero. Keep that result until both
    // registration and USB playback succeed. No guessed adjacent engine ID.
    static ID: AtomicU32 = AtomicU32::new(0);
    static GROUP: AtomicUsize = AtomicUsize::new(0);
    static PLAYING: AtomicBool = AtomicBool::new(false);
    static SEND_FN: AtomicUsize = AtomicUsize::new(0);
    static RESUME: AtomicUsize = AtomicUsize::new(0);
    static FIRST_CHANNELS: AtomicU32 = AtomicU32::new(0);

    type Register = unsafe extern "system" fn(usize, usize) -> usize;
    type Create = unsafe extern "system" fn(usize, *const u8, u32, u8, u8, i32) -> usize;

    unsafe extern "system" fn after_haptics(manager: usize, haptics: usize) -> usize {
        let base = IMAGE.load(Ordering::Relaxed);
        // SAFETY: replace only the verified tail call. Forward both original
        // arguments and preserve its return value, even if Pad cannot be made.
        unsafe {
            let register = std::mem::transmute::<usize, Register>(base + REGISTER);
            let result = register(manager, haptics);
            ID.store(0, Ordering::Release);
            GROUP.store(0, Ordering::Release);
            let create = std::mem::transmute::<usize, Create>(base + CREATE);
            if let Some((id, group)) = create_pad(manager, haptics, create, register) {
                GROUP.store(group, Ordering::Release);
                ID.store(id, Ordering::Release);
                if LOG.load(Ordering::Relaxed) {
                    tracing::info!(id, "haptics: registered Pad speaker on route 6");
                }
            } else {
                tracing::warn!("haptics: Pad unavailable, keeping the original speaker route");
            }
            result
        }
    }

    // SAFETY: called during group setup, with exclusive access to this live manager.
    unsafe fn create_pad(
        manager: usize,
        haptics: usize,
        create: Create,
        register: Register,
    ) -> Option<(u32, usize)> {
        if manager == 0 || haptics == 0 {
            return None;
        }
        // The title's allocator appends without checking either fixed array.
        // The group ID is narrowed to a byte by the PadHaptics initializer.
        unsafe {
            let capacity = *((manager + CAPACITY) as *const u32);
            let id = *((manager + GROUP_COUNT) as *const u32);
            let registered = *((manager + REGISTERED_COUNT) as *const u32);
            let groups = *((manager + GROUPS) as *const usize);
            if groups == 0
                || id == 0
                || id >= capacity
                || id >= 0xff
                || registered >= REGISTERED_MAX
            {
                return None;
            }
            let expected = groups.checked_add(id as usize * GROUP_SIZE)?;
            if expected - GROUP_SIZE != haptics {
                return None;
            }
            // Keep the mono request. The mixer may widen the group to the
            // host layout, but SEND still writes only channel zero.
            let group = create(manager, c"Pad".as_ptr().cast(), 1, 1, 0, -1);
            // CREATE increments the count before it allocates the channel.
            // An exhausted audio pool can leave a group with no buffer.
            if group != expected
                || *((manager + GROUP_COUNT) as *const u32) != id + 1
                || pad_source(group).is_none()
            {
                return None;
            }
            register(manager, group);
            Some((id, group))
        }
    }

    pub(super) fn set_playing(on: bool) {
        PLAYING.store(on, Ordering::Release);
        if !on {
            SPEAKER_QUEUE.clear();
        }
    }

    extern "system" fn route() -> u32 {
        if PLAYING.load(Ordering::Acquire) {
            ID.load(Ordering::Acquire)
        } else {
            0
        }
    }

    // Called in place of "mov edi,2". EDI already holds 6. No other
    // registers may be disturbed before the original jump back to 4de67b8.
    #[unsafe(naked)]
    unsafe extern "system" fn rewrite() {
        core::arch::naked_asm!(
            "cmp byte ptr [rip + {playing}], 0", "je 2f",
            "cmp dword ptr [rip + {id}], 0", "jne 3f",
            "2: mov edi, 2", "3: ret",
            playing = sym PLAYING, id = sym ID,
        )
    }

    // The route-6 branch has the lookup result in R15D, gain in XMM6
    // and the send list in RDI. The enclosing Win64 frame already has
    // aligned call space. CASE6 uses only preserved registers and stack
    // locals to add its optional haptic send. Leave room for that send.
    #[unsafe(naked)]
    unsafe extern "system" fn select() {
        core::arch::naked_asm!(
            "test r15d, r15d", "jle 2f",
            "cmp dword ptr [rdi + 4], 14", "jae 2f",
            "cmp dword ptr [rdi + 0x54], 14", "jae 2f",
            "mov ecx, r15d", "vmovaps xmm1, xmm6", "mov r8, rdi", "xor r9d, r9d",
            "call qword ptr [rip + {send}]",
            "2: jmp qword ptr [rip + {resume}]",
            send = sym SEND_FN, resume = sym RESUME,
        )
    }

    // LMB #132. SEND's R9D is zero even for 5.1/7.1. Other planes may
    // be absent or contain unrelated data. Do not downmix the game's
    // surround bus into the pad or change the four-channel USB layout.
    // SAFETY: group is live during creation or this output callback. At
    // creation only inspect the pointer, before samples have been mixed.
    unsafe fn pad_source(group: usize) -> Option<(u32, *const [f32; FRAME])> {
        if group == 0 {
            return None;
        }
        unsafe {
            let channels = *((group + GROUP_CHANNELS) as *const u32);
            if !matches!(channels, 1 | 2 | 6 | 8) {
                return None;
            }
            let first = *((group + GROUP_BUFFERS) as *const *const [f32; FRAME]);
            (!first.is_null() && first.is_aligned()).then_some((channels, first))
        }
    }

    // SAFETY: during output, channel zero holds FRAME initialized floats.
    unsafe fn capture_mono(group: usize, queue: &SpeakerQueue) -> Option<u32> {
        let (channels, first) = unsafe { pad_source(group)? };
        let mono = unsafe { &*first };
        queue.push(mono, mono);
        Some(channels)
    }

    // SAFETY: only the current live output group can be read, never a
    // cached pointer from a previous mixer or another group's buffers.
    pub(super) unsafe fn capture(group: usize) {
        if group == 0 || GROUP.load(Ordering::Acquire) != group || route() == 0 {
            return;
        }
        if let Some(channels) = unsafe { capture_mono(group, &SPEAKER_QUEUE) } {
            if LOG.load(Ordering::Relaxed) && FIRST_CHANNELS.load(Ordering::Relaxed) == 0 {
                let _ = FIRST_CHANNELS.compare_exchange(
                    0,
                    channels,
                    Ordering::Release,
                    Ordering::Relaxed,
                );
            }
        }
    }

    // Report from the player, keeping the mixer free of logging locks.
    pub(super) fn log_first_frame() {
        let channels = FIRST_CHANNELS.load(Ordering::Acquire);
        if matches!(channels, 1 | 2 | 6 | 8) {
            FIRST_CHANNELS.store(u32::MAX, Ordering::Relaxed);
            tracing::info!(
                channels,
                "haptics: first Pad speaker frame on USB channels 1 and 2"
            );
        }
    }

    // Check every dependency before writing anything. Route 6 returns
    // directly (EAX=0), while the adjacent route 7 reads engine+0x4c44.
    const SIGNATURES: &[(usize, &[u8])] = &[
        (
            REGISTER_TAIL - 13,
            &[
                0x66, 0x89, 0x05, 0x1f, 0x39, 0xd8, 0x04, 0x48, 0x83, 0xc4, 0x38, 0x5f, 0x5e, 0xe9,
                0x70, 0x8a, 0xc4, 0xff,
            ],
        ),
        (REGISTER, &[0x48, 0x63, 0x81, 0xd0, 0x12, 0, 0]),
        (
            CREATE,
            &[
                0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38,
            ],
        ),
        (REWRITE, &[0xbf, 2, 0, 0, 0, 0xe9, 0xdf, 0xfd, 0xff, 0xff]),
        (SELECT - 3, &[0x83, 0xfd, 6, 0x0f, 0x84, 0xf6, 3, 0, 0]),
        (
            CASE6,
            &[0x45, 0x84, 0xf6, 0x0f, 0x84, 0xa7, 0xfc, 0xff, 0xff],
        ),
        (
            SEND,
            &[0x48, 0x83, 0xec, 0x48, 0x83, 0xf9, 0xff, 0x74, 0x43],
        ),
        (ROUTE6, &(0x4de_7317i32 - TABLE as i32).to_le_bytes()),
        (ROUTE6 + 4, &(0x4de_7344i32 - TABLE as i32).to_le_bytes()),
    ];

    // SAFETY: the title is mapped but not running. The four rel32 sites
    // need nearby relays because the host can be more than 2 GiB away.
    pub(super) unsafe fn install(base: usize, size: usize) -> bool {
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        for &(offset, expected) in SIGNATURES {
            if offset + expected.len() > size
                || unsafe {
                    std::slice::from_raw_parts((base + offset) as *const u8, expected.len())
                } != expected
            {
                return false;
            }
        }

        let mut bounds = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: (base.saturating_sub(0x6000_0000).max(0x10000) & !0xffff)
                as *mut _,
            HighestEndingAddress: (base + 0x6000_0000 - 1) as *mut _,
            Alignment: 0,
        };
        let mut param = MEM_EXTENDED_PARAMETER::default();
        param.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        param.Anonymous2.Pointer = (&raw mut bounds).cast();
        // SAFETY: the page is ours until publication. Each relay occupies
        // 14 of its 16 bytes and every displacement fits in the above range.
        unsafe {
            let page = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                4096,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
                &mut param,
                1,
            );
            if page.is_null() {
                return false;
            }
            let sites = [
                (
                    REGISTER_TAIL + 1,
                    REGISTER_TAIL + 5,
                    after_haptics as *const (),
                ),
                (ROUTE6, TABLE, route as *const ()),
                (SELECT + 2, SELECT + 6, select as *const ()),
                (REWRITE + 1, REWRITE + 5, rewrite as *const ()),
            ];
            for (i, &(_, _, target)) in sites.iter().enumerate() {
                let jump = absolute_jump(target as usize);
                std::ptr::copy_nonoverlapping(
                    jump.as_ptr(),
                    page.cast::<u8>().add(i * 16),
                    jump.len(),
                );
            }
            let mut old = 0;
            if VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &mut old) == 0
                || FlushInstructionCache(GetCurrentProcess(), page, 4096) == 0
            {
                VirtualFree(page, 0, MEM_RELEASE);
                return false;
            }

            // SELECT and REWRITE share one page. Acquire all three writable
            // pages up front so a failure cannot install only part of route 6.
            let pages = [REGISTER_TAIL, ROUTE6, SELECT];
            let mut protections = [0; 3];
            let mut writable = 0;
            for (i, offset) in pages.into_iter().enumerate() {
                if VirtualProtect(
                    (base + offset) as *const _,
                    1,
                    PAGE_EXECUTE_READWRITE,
                    &mut protections[i],
                ) == 0
                {
                    break;
                }
                writable += 1;
            }
            if writable == pages.len() {
                SEND_FN.store(base + SEND, Ordering::Relaxed);
                RESUME.store(base + CASE6, Ordering::Relaxed);
                for (i, &(offset, origin, _)) in sites.iter().enumerate() {
                    let rel = (page as usize + i * 16).wrapping_sub(base + origin) as i32;
                    std::ptr::write_unaligned((base + offset) as *mut i32, rel);
                }
                *((base + REWRITE) as *mut u8) = 0xe8; // call rewrite
            } else {
                VirtualFree(page, 0, MEM_RELEASE);
            }
            for i in 0..writable {
                VirtualProtect((base + pages[i]) as *const _, 1, protections[i], &mut old);
                FlushInstructionCache(
                    GetCurrentProcess(),
                    ((base + pages[i]) & !0xfff) as *const _,
                    4096,
                );
            }
            writable == pages.len()
        }
    }

    #[test]
    fn route_six_relays_fall_back_until_ready_and_preserve_route_seven() {
        use windows_sys::Win32::System::Memory::VirtualAlloc;

        unsafe extern "system" fn record(id: u32, gain: f32, list: *mut u32, channel: u32) {
            unsafe { list.cast::<[u32; 3]>().write([id, gain.to_bits(), channel]) };
        }

        // Only commit fixture pages containing a signature. Execute our
        // relays with synthetic registers, never any title instructions.
        unsafe {
            let size = ROUTE6 + 8;
            let image = VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_READWRITE);
            assert!(!image.is_null());
            let base = image as usize;
            for &(at, bytes) in SIGNATURES {
                let dst = (base + at) as *mut u8;
                assert!(
                    !VirtualAlloc(dst.cast(), bytes.len(), MEM_COMMIT, PAGE_READWRITE).is_null()
                );
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            }
            let route7 = (base + ROUTE6 + 4) as *mut i32;
            let original = *route7;
            *route7 = 0;
            assert!(!install(base, size));
            assert_eq!(*((base + REWRITE) as *const u8), 0xbf);
            *route7 = original;
            assert!(install(base, size));
            assert_eq!(*route7, original);
            let target = |offset: usize, origin: usize| {
                let disp = std::ptr::read_unaligned((base + offset) as *const i32);
                (base + origin).wrapping_add_signed(disp as isize)
            };
            let relay = target(REGISTER_TAIL + 1, REGISTER_TAIL + 5);
            let lookup =
                std::mem::transmute::<usize, extern "system" fn() -> u32>(target(ROUTE6, TABLE));
            let rewrite_at = target(REWRITE + 1, REWRITE + 5);
            let select_at = target(SELECT + 2, SELECT + 6);
            SEND_FN.store(record as *const () as usize, Ordering::Relaxed);
            for (playing, id, expected) in [(false, 9, 0), (true, 0, 0), (true, 9, 9)] {
                PLAYING.store(playing, Ordering::Release);
                ID.store(id, Ordering::Release);
                let effect: u32;
                core::arch::asm!("call {relay}", relay = in(reg) rewrite_at, inout("edi") 6u32 => effect);
                assert_eq!(effect, if expected == 0 { 2 } else { 6 });
                assert_eq!(lookup(), expected);
                let mut list = [0u32; 24];
                core::arch::asm!(
                    "sub rsp, 32", "lea rax, [rip + 2f]", "mov [rip + {resume}], rax",
                    "jmp r10", "2: add rsp, 32",
                    resume = sym RESUME, in("r10") select_at, in("r15d") expected,
                    in("rdi") list.as_mut_ptr(), in("xmm6") 0.25f32, clobber_abi("system"),
                );
                assert_eq!(
                    list[..3],
                    if expected == 0 {
                        [0; 3]
                    } else {
                        [id, 0.25f32.to_bits(), 0]
                    }
                );
            }
            PLAYING.store(false, Ordering::Release);
            ID.store(0, Ordering::Release);
            SEND_FN.store(0, Ordering::Relaxed);
            RESUME.store(0, Ordering::Relaxed);
            VirtualFree(relay as *mut _, 0, MEM_RELEASE);
            VirtualFree(image, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn route_six_duplicates_only_the_send_plane_beside_stereo_actuators() {
        let queue = SpeakerQueue::new();
        let mut group = [0usize; GROUP_SIZE / 8];
        let ptr = group.as_mut_ptr() as usize;
        let mono = std::array::from_fn::<_, FRAME, _>(|i| i as f32 / FRAME as f32);
        let unrelated = [-0.75f32; FRAME];
        // SAFETY: private aligned group and live planes. Test both absent
        // and unrelated data in other channels.
        unsafe {
            let width = (ptr + GROUP_CHANNELS) as *mut u32;
            let planes = (ptr + GROUP_BUFFERS) as *mut *const f32;
            *planes = mono.as_ptr();
            *planes.add(2) = unrelated.as_ptr();
            for channels in [1, 2, 6, 8] {
                *width = channels;
                *planes.add(1) = if channels == 6 { std::ptr::null() } else { unrelated.as_ptr() };
                assert_eq!(capture_mono(ptr, &queue), Some(channels));
                let mut speaker = [[0.0; 2]; FRAME];
                assert_eq!(queue.pop_into(&mut speaker), FRAME);
                let mut output = [0.0; FRAME * 4];
                interleave(&[[0.25, -0.5]; FRAME], 1.0, &speaker, 1.0, 4, &mut output);
                for (frame, sample) in output.chunks_exact(4).zip(mono) {
                    assert_eq!(frame, [sample, sample, 0.25, -0.5]);
                }
            }
            *width = 0;
            assert_eq!(capture_mono(ptr, &queue), None);
            *width = 8;
            *planes = std::ptr::null();
            assert_eq!(capture_mono(ptr, &queue), None);
        }
    }

    #[test]
    fn pad_registration_checks_both_capacities_and_uses_the_appended_id() {
        unsafe extern "system" fn create(
            m: usize,
            _: *const u8,
            channels: u32,
            _: u8,
            _: u8,
            _: i32,
        ) -> usize {
            unsafe {
                let count = &mut *((m + GROUP_COUNT) as *mut u32);
                let address = *((m + GROUPS) as *const usize) + *count as usize * GROUP_SIZE;
                *count += 1;
                *((address + GROUP_CHANNELS) as *mut u32) = channels;
                address
            }
        }
        unsafe extern "system" fn register(m: usize, group: usize) -> usize {
            unsafe { *((m + REGISTERED) as *mut usize) = group };
            0
        }
        let mut manager = [0usize; REGISTERED_COUNT / 8 + 1];
        let m = manager.as_mut_ptr() as usize;
        let mut groups = [0usize; 2 * GROUP_SIZE / 8];
        let haptics = groups.as_mut_ptr() as usize;
        // SAFETY: private aligned fixtures for the manager and two groups.
        unsafe {
            *((m + GROUP_COUNT) as *mut u32) = 1;
            *((m + GROUPS) as *mut usize) = haptics;
            *((m + CAPACITY) as *mut u32) = 1;
            assert_eq!(create_pad(m, haptics, create, register), None);
            *((m + CAPACITY) as *mut u32) = 2;
            *((m + REGISTERED_COUNT) as *mut u32) = REGISTERED_MAX;
            assert_eq!(create_pad(m, haptics, create, register), None);
            *((m + REGISTERED_COUNT) as *mut u32) = 0;
            let pad = haptics + GROUP_SIZE;
            assert_eq!(create_pad(m, haptics, create, register), None);
            assert_eq!(manager[REGISTERED / 8], 0);
            *((m + GROUP_COUNT) as *mut u32) = 1;
            let samples = [0.0f32; FRAME];
            *((pad + GROUP_BUFFERS) as *mut *const f32) = samples.as_ptr();
            assert_eq!(create_pad(m, haptics, create, register), Some((1, pad)));
            assert_eq!(manager[REGISTERED / 8], pad);
            assert_eq!(*((pad + GROUP_CHANNELS) as *const u32), 1);
        }
    }
}

/// In front of the mixer's per-group output step.
unsafe extern "system" fn output_step(group: usize) -> usize {
    #[cfg(all(windows, feature = "diagnostics"))]
    // SAFETY: the displaced prologue reads this live group's output object.
    unsafe {
        cadence::observe(group);
    }
    let feedback = super::Feedback::current();
    if feedback.enabled() && ACTIVE.load(Ordering::Relaxed) {
        let base = IMAGE.load(Ordering::Relaxed);
        // SAFETY: the title's group, on its mixer thread, after the frame's mix and effects.
        unsafe {
            if pad_haptics_group(base) == Some(group) {
                take(group, feedback);
            } else {
                #[cfg(windows)]
                speaker::capture(group);
            }
        }
    }
    let original = TRAMPOLINE.load(Ordering::Relaxed);
    // SAFETY: our trampoline executes the displaced prologue and jumps back.
    unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(original)(group)
    }
}

/// Copies the group's frame into the ring.
///
/// # Safety
/// `group` is the title's `PadHaptics` group, during its output step.
unsafe fn take(group: usize, feedback: super::Feedback) {
    // SAFETY: fields of the title's group; its buffers hold FRAME floats each.
    unsafe {
        if LOG.load(Ordering::Relaxed) && !DESCRIBED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                group = format_args!("{group:#x}"),
                channels = std::ptr::read_volatile((group + GROUP_CHANNELS) as *const u32),
                output = format_args!(
                    "{:#x}",
                    std::ptr::read_volatile((group + GROUP_OUTPUT) as *const usize)
                ),
                sends = std::ptr::read_volatile((group + GROUP_SENDS) as *const u32),
                "haptics: first PadHaptics frame"
            );
        }
        let Some((left, right)) = buffers(group) else {
            return;
        };
        if let Some(ring) = lock().as_mut()
            && feedback.allows()
        {
            ring.push(left, right);
        }
    }
}

/// Starts the WASAPI player thread and enables ring capture once (at startup
/// when a PlayStation pad is present or `LARP_DS_HAPTICS=1`, or later when a
/// PlayStation pad connects after launch).
#[cfg(windows)]
fn start_player() {
    if STOPPING.load(Ordering::Acquire) || PLAYER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    *lock() = Some(Ring::new(RING));
    ACTIVE.store(true, Ordering::Release);
    if let Err(e) = std::thread::Builder::new()
        .name("larp-haptics".into())
        .spawn(player::run)
    {
        ACTIVE.store(false, Ordering::Release);
        PLAYER_STARTED.store(false, Ordering::Release);
        tracing::warn!(error = %e, "haptics: the player thread did not start");
        return;
    }
    tracing::info!(
        gain_db = format_args!(
            "{:.1}",
            20.0 * f32::from_bits(GAIN.load(Ordering::Relaxed)).log10()
        ),
        log = LOG.load(Ordering::Relaxed),
        "haptics: the PadHaptics submix goes to the DualSense's actuators (LARP_DS_HAPTICS, LARP_HAPTICS_GAIN_DB, LARP_HAPTICS_LOG)"
    );
}

#[cfg(windows)]
static WAKE_SEQ: Mutex<u64> = Mutex::new(0);
#[cfg(windows)]
static WAKE: Condvar = Condvar::new();

#[cfg(windows)]
fn wake_seq() -> u64 {
    *WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(windows)]
fn wake_player() {
    let mut seq = WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *seq = seq.wrapping_add(1);
    WAKE.notify_all();
}

#[cfg(windows)]
fn wait_for_retry(since_seq: u64, timeout: std::time::Duration) {
    let guard = WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = WAKE.wait_timeout_while(guard, timeout, |seq| {
        *seq == since_seq && !STOPPING.load(Ordering::Acquire)
    });
}

/// Called by [`super::playstation`] when a PlayStation pad connects after
/// launch so USB PadHaptics starts automatically even if the pad was asleep or
/// unplugged at startup, and wakes an already-running player thread immediately
/// on USB replug instead of waiting out the 3-second retry sleep.
#[cfg(windows)]
pub(super) fn on_playstation_connected() {
    if HOOKED.load(Ordering::Acquire)
        && !STOPPING.load(Ordering::Acquire)
        && !LIVE_DISABLED.load(Ordering::Acquire)
    {
        start_player();
        wake_player();
    }
}

/// Updates the USB actuator gain live in dB (clamped to `-24..=24` dB).
#[allow(dead_code)] // live F10 setting in LarpCity; VODKA sets it at start
pub(super) fn set_gain_db(db: f32) {
    if let Some(linear) = linear_gain(db) {
        GAIN.store(linear.to_bits(), Ordering::Relaxed);
    }
}

/// Whether the PadHaptics mixer hook is installed (so live toggling is available).
#[cfg(windows)]
#[allow(dead_code)] // live F10 setting in LarpCity; VODKA sets it at start
pub(super) fn is_hooked() -> bool {
    HOOKED.load(Ordering::Acquire)
}

/// Applies a live USB PadHaptics mode (`"0"`, `"1"`, or `"auto"`) from the F10
/// menu. Returns `true` if applied immediately, or `false` if the mixer hook
/// was disabled at startup (requires restart).
#[cfg(windows)]
#[allow(dead_code)] // live F10 setting in LarpCity; VODKA sets it at start
pub(super) fn set_live_mode(mode: &str) -> bool {
    if !HOOKED.load(Ordering::Acquire) || STOPPING.load(Ordering::Acquire) {
        return false;
    }
    match parse_haptics_setting(Some(mode)) {
        HapticsSetting::Off => {
            LIVE_DISABLED.store(true, Ordering::Release);
            ACTIVE.store(false, Ordering::Release);
            clear_pending();
        }
        HapticsSetting::ForceOn => {
            LIVE_DISABLED.store(false, Ordering::Release);
            if PLAYER_STARTED.load(Ordering::Acquire) {
                ACTIVE.store(true, Ordering::Release);
            } else {
                start_player();
            }
        }
        HapticsSetting::Auto => {
            LIVE_DISABLED.store(false, Ordering::Release);
            if super::playstation::present() {
                if PLAYER_STARTED.load(Ordering::Acquire) {
                    ACTIVE.store(true, Ordering::Release);
                } else {
                    start_player();
                }
            } else {
                ACTIVE.store(false, Ordering::Release);
                clear_pending();
            }
        }
    }
    true
}

/// Drop mixed audio without tearing down the controller or overriding the
/// user's choice of haptics backend.
pub(super) fn clear_pending() {
    #[cfg(windows)]
    speaker::set_playing(false);
    if let Some(ring) = lock().as_mut() {
        ring.clear();
    }
}

/// Stops ring capture and signals the WASAPI player thread to stop on exit.
/// Safe and idempotent when called repeatedly or when haptics was never started.
#[cfg(windows)]
pub(super) fn stop() {
    STOPPING.store(true, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    clear_pending();
    wake_player();
}

#[cfg(all(windows, test))]
pub(super) fn player_started_for_test() -> bool {
    PLAYER_STARTED.load(Ordering::Acquire)
}

#[cfg(all(windows, test))]
pub(super) fn reset_for_test() {
    STOPPING.store(false, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    LIVE_DISABLED.store(false, Ordering::Release);
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookDisabledBy {
    Haptics,
    DualSense,
}

// Only Auto consults the HID setting. Explicit haptics can use USB audio
// independently of HID.
#[cfg(windows)]
fn hook_disabled_by(
    setting: HapticsSetting,
    mode: impl FnOnce() -> super::playstation::Mode,
) -> Option<HookDisabledBy> {
    match setting {
        HapticsSetting::Off => Some(HookDisabledBy::Haptics),
        HapticsSetting::Auto if mode() == super::playstation::Mode::Off => {
            Some(HookDisabledBy::DualSense)
        }
        HapticsSetting::Auto | HapticsSetting::ForceOn => None,
    }
}

/// Puts the hook in front of the mixer's output step and starts the player
/// when enabled (on by default when a PlayStation controller is detected or
/// connects later; `LARP_DS_HAPTICS=0` disables it).
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and nothing of it runs yet.
#[cfg(windows)]
pub(super) unsafe fn apply_asked(base: usize, size: usize) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualProtect,
    };
    let setting = parse_haptics_setting(std::env::var("LARP_DS_HAPTICS").ok().as_deref());
    match hook_disabled_by(setting, super::playstation::mode) {
        Some(HookDisabledBy::Haptics) => {
            #[cfg(feature = "diagnostics")]
            cadence::on_hook(Err(
                "LARP_DS_HAPTICS=0 disables the mixer hook. Restore Auto for haptics and DualSense, then restart.",
            ));
            tracing::debug!("haptics: disabled by LARP_DS_HAPTICS=0");
            return;
        }
        Some(HookDisabledBy::DualSense) => {
            #[cfg(feature = "diagnostics")]
            cadence::on_hook(Err(
                "LARP_DUALSENSE=0 disables the mixer hook with automatic haptics. Restore Auto for DualSense and restart.",
            ));
            tracing::debug!("haptics: skipped because LARP_DUALSENSE=0");
            return;
        }
        None => {}
    }
    LOG.store(
        super::playstation::env_flag("LARP_HAPTICS_LOG"),
        Ordering::Relaxed,
    );
    if OUTPUT_STEP + OUTPUT_PROLOGUE.len() > size || PAD_HAPTICS_ID + 2 > size {
        #[cfg(feature = "diagnostics")]
        cadence::on_hook(Err("mixer output step outside the main image"));
        return;
    }
    let at = base + OUTPUT_STEP;
    // SAFETY: inside the mapped image (checked above); nothing runs yet.
    let found = unsafe { std::slice::from_raw_parts(at as *const u8, OUTPUT_PROLOGUE.len()) };
    if found != OUTPUT_PROLOGUE {
        #[cfg(feature = "diagnostics")]
        cadence::on_hook(Err("unexpected mixer output step prologue"));
        tracing::warn!(
            "haptics: not hooked, the mixer's output step is not the expected code (another build?)"
        );
        return;
    }
    // SAFETY: a fresh page of our own for the trampoline.
    let trampoline = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            64,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    }
    .cast::<u8>();
    if trampoline.is_null() {
        #[cfg(feature = "diagnostics")]
        cadence::on_hook(Err("mixer trampoline allocation failed"));
        return;
    }
    // SAFETY: our page: the displaced prologue, then a jump back after it.
    unsafe {
        std::ptr::copy_nonoverlapping(OUTPUT_PROLOGUE.as_ptr(), trampoline, OUTPUT_PROLOGUE.len());
        let back = absolute_jump(at + OUTPUT_PROLOGUE.len());
        std::ptr::copy_nonoverlapping(
            back.as_ptr(),
            trampoline.add(OUTPUT_PROLOGUE.len()),
            back.len(),
        );
    }
    GAIN.store(gain_from_env().to_bits(), Ordering::Relaxed);
    TRAMPOLINE.store(trampoline as usize, Ordering::Relaxed);
    IMAGE.store(base, Ordering::Relaxed);
    let mut patch = [0x90u8; OUTPUT_PROLOGUE.len()];
    patch[..14].copy_from_slice(&absolute_jump(
        output_step as unsafe extern "system" fn(usize) -> usize as usize,
    ));
    let mut old = 0;
    // SAFETY: the title's function head (checked above), made writable for the write and put back.
    unsafe {
        if VirtualProtect(
            at as *const _,
            patch.len(),
            PAGE_EXECUTE_READWRITE,
            &mut old,
        ) == 0
        {
            #[cfg(feature = "diagnostics")]
            cadence::on_hook(Err("mixer output step not writable"));
            tracing::warn!("haptics: not hooked, the mixer's code would not become writable");
            return;
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), at as *mut u8, patch.len());
        VirtualProtect(at as *const _, patch.len(), old, &mut old);
    }
    // Opt-in: route-6 sounds stay in the main mix unless LARP_DS_SPEAKER=1.
    let enabled = speaker_enabled(std::env::var("LARP_DS_SPEAKER").ok().as_deref());
    let gain = speaker_gain(std::env::var("LARP_DS_SPEAKER_GAIN_DB").ok().as_deref());
    SPEAKER_GAIN.store(gain.to_bits(), Ordering::Relaxed);
    // SAFETY: still at startup. The speaker hooks check their own signatures
    // and can fail independently of the already-installed actuator hook.
    let installed = enabled && unsafe { speaker::install(base, size) };
    if enabled && !installed {
        tracing::warn!("haptics: Pad speaker hook unavailable, keeping the original audio route");
    }
    if LOG.load(Ordering::Relaxed) {
        tracing::info!(
            enabled,
            installed,
            gain_db = 20.0 * gain.log10(),
            "haptics: DualSense speaker configuration"
        );
    }
    HOOKED.store(true, Ordering::Release);
    #[cfg(feature = "diagnostics")]
    cadence::on_hook(Ok(()));
    if setting == HapticsSetting::ForceOn || super::playstation::present() {
        start_player();
    } else {
        tracing::info!(
            "haptics: mixer hook ready in standby (will start automatically when a PlayStation pad connects; LARP_DS_HAPTICS=0 disables)"
        );
    }
}

/// Plays the ring on the controller's audio endpoint.
#[cfg(windows)]
mod player {
    use super::super::Feedback;
    use super::{
        ACTIVE, BACKLOG, GAIN, LOG, RATE, SPEAKER_GAIN, SPEAKER_QUEUE, STOPPING, interleave, lock,
        speaker,
    };
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient, IAudioRenderClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        STGM_READ,
    };
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::core::GUID;

    /// `PKEY_Device_FriendlyName`.
    const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };
    /// Buffer asked of WASAPI and how full we keep it (100 ns units / frames).
    const BUFFER_HNS: i64 = 400_000;
    const TARGET_FRAMES: u32 = RATE / 1000 * 25;
    /// `WAVE_FORMAT_IEEE_FLOAT` and `WAVE_FORMAT_EXTENSIBLE`.
    const FLOAT_TAG: u16 = 3;
    const EXTENSIBLE_TAG: u16 = 0xfffe;
    /// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
    const FLOAT_SUBTYPE: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    pub fn run() {
        // SAFETY: COM on this thread of ours.
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            tracing::warn!(error = %e, "haptics: no COM; not played");
            return;
        }
        let mut announced = false;
        while !STOPPING.load(Ordering::Acquire) {
            let before_probe = super::wake_seq();
            // SAFETY: COM calls with parameters built here.
            match unsafe { find() } {
                Ok(Some((device, name))) => {
                    announced = false;
                    // SAFETY: as above.
                    if let Err(e) = unsafe { play(&device, &name) } {
                        if !STOPPING.load(Ordering::Acquire) {
                            tracing::warn!(error = %e, "haptics: playback stopped; looking for the controller again");
                        }
                    }
                }
                Ok(None) if !announced => {
                    tracing::warn!(
                        "haptics: no 4-channel DualSense audio endpoint (connect it by USB); looking again every few seconds"
                    );
                    announced = true;
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "haptics: could not list audio endpoints"),
            }
            super::clear_pending();
            if STOPPING.load(Ordering::Acquire) {
                break;
            }
            super::wait_for_retry(before_probe, Duration::from_secs(3));
        }
    }

    /// Whether an endpoint name is the controller's.
    pub(super) fn is_dualsense(name: &str) -> bool {
        name.contains("DualSense") || name.contains("Wireless Controller")
    }

    /// Picks the first matching DualSense candidate whose probed channel count
    /// is 4, skipping non-DualSense endpoints and any candidate whose probe
    /// fails (e.g. a stale or asleep Bluetooth "Wireless Controller" endpoint).
    pub(super) fn select_endpoint<D, E, I, F>(
        candidates: I,
        mut probe_channels: F,
    ) -> Option<(D, String)>
    where
        I: IntoIterator<Item = (D, String)>,
        F: FnMut(&D, &str) -> Result<u16, E>,
        E: std::fmt::Display,
    {
        for (device, name) in candidates {
            if !is_dualsense(&name) {
                continue;
            }
            match probe_channels(&device, &name) {
                Ok(4) => return Some((device, name)),
                Ok(channels) => {
                    tracing::debug!(
                        name,
                        channels,
                        "haptics: skipping non-4-channel controller endpoint"
                    );
                }
                Err(error) => {
                    tracing::debug!(name, %error, "haptics: skipping unavailable controller endpoint");
                }
            }
        }
        None
    }

    /// The controller's endpoint: a render endpoint by its name, with 4 channels.
    unsafe fn find() -> windows::core::Result<Option<(IMMDevice, String)>> {
        // SAFETY: COM calls with parameters built here; the property and the
        // mix format are read, then freed.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let count = list.GetCount()?;
            let mut candidates = Vec::with_capacity(count as usize);
            for i in 0..count {
                let Ok(device) = list.Item(i) else {
                    continue;
                };
                let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
                    continue;
                };
                let Ok(mut value) = store.GetValue(&FRIENDLY_NAME) else {
                    continue;
                };
                let inner = &value.Anonymous.Anonymous;
                let name = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                    inner.Anonymous.pwszVal.to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                let _ = PropVariantClear(&mut value);
                candidates.push((device, name));
            }
            Ok(select_endpoint(candidates, |device, _| {
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let format = client.GetMixFormat()?;
                if format.is_null() {
                    return Ok(0);
                }
                let channels = (*format).nChannels;
                CoTaskMemFree(Some(format as *const _));
                Ok::<u16, windows::core::Error>(channels)
            }))
        }
    }

    unsafe fn play(device: &IMMDevice, name: &str) -> windows::core::Result<()> {
        // SAFETY: COM calls with parameters built here; the render buffer is
        // written only between `GetBuffer` and `ReleaseBuffer`.
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            if format.is_null() {
                tracing::warn!(
                    name,
                    "haptics: controller returned null mix format; retrying"
                );
                return Ok(());
            }
            let f = *format;
            let float = f.wFormatTag == FLOAT_TAG
                || (f.wFormatTag == EXTENSIBLE_TAG && f.cbSize >= 22 && {
                    // WAVEFORMATEXTENSIBLE: SubFormat after the 18-byte header and 6 more bytes.
                    let sub = (format as *const u8)
                        .add(24)
                        .cast::<GUID>()
                        .read_unaligned();
                    sub == FLOAT_SUBTYPE
                });
            let channels = usize::from(f.nChannels);
            let rate = f.nSamplesPerSec;
            let bits = f.wBitsPerSample;
            if channels != 4 {
                CoTaskMemFree(Some(format as *const _));
                return Ok(());
            }
            let result =
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_HNS, 0, format, None);
            CoTaskMemFree(Some(format as *const _));
            result?;
            if !(float && bits == 32 || !float && bits == 16) {
                tracing::warn!(
                    bits,
                    float,
                    "haptics: the controller's mix format is not 32-bit float or 16-bit; not played"
                );
                return Ok(());
            }
            if rate != RATE {
                tracing::warn!(
                    rate,
                    "haptics: the controller's rate is not 48 kHz; haptics will play off pitch"
                );
            }
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            let mut applied = Feedback::default();
            tracing::info!(
                name,
                channels,
                rate,
                bits,
                buffer = size,
                "haptics: opened the controller's USB audio endpoint"
            );
            let target = TARGET_FRAMES.min(size);
            let mut frames = vec![[0f32; 2]; size as usize];
            let mut speaker_frames = vec![[0f32; 2]; size as usize];
            let speaker_gain = f32::from_bits(SPEAKER_GAIN.load(Ordering::Relaxed));
            let mut mixed = vec![0f32; size as usize * channels];
            let mut logged = Instant::now();
            let (mut played, mut starved) = (0u64, 0u64);
            while !STOPPING.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(3));
                if STOPPING.load(Ordering::Acquire) {
                    break;
                }
                // Reset the dedicated controller stream to discard samples
                // already submitted to WASAPI, including a fast mute/unmute.
                let now = Feedback::current();
                if now != applied {
                    speaker::set_playing(false);
                    if applied.enabled() {
                        client.Stop()?;
                        client.Reset()?;
                    }
                    if now.enabled() {
                        client.Start()?;
                    }
                    applied = now;
                }
                if !applied.enabled() || !ACTIVE.load(Ordering::Acquire) {
                    continue;
                }
                speaker::set_playing(true);
                speaker::log_first_frame();
                let padding = client.GetCurrentPadding()?;
                if padding >= target {
                    continue;
                }
                let want = (target - padding) as usize;
                let (actuators, stats) = {
                    let mut guard = lock();
                    let Some(ring) = guard.as_mut() else {
                        return Ok(());
                    };
                    ring.trim(BACKLOG);
                    let got = ring.pop_into(&mut frames[..want]);
                    let stats = (ring.frames, ring.dropped, ring.peak);
                    if LOG.load(Ordering::Relaxed) && logged.elapsed() >= Duration::from_secs(5) {
                        ring.frames = 0;
                        ring.dropped = 0;
                        ring.peak = 0.0;
                    }
                    (got, stats)
                };
                let speakers = SPEAKER_QUEUE.pop_into(&mut speaker_frames[..want]);
                let got = actuators.max(speakers);
                // Nothing to play: let the endpoint run dry (it plays silence)
                // rather than add latency ahead of the next haptic sound.
                if got > 0 && applied.allows() {
                    let data = render.GetBuffer(got as u32)?;
                    let gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
                    let out = &mut mixed[..got * channels];
                    interleave(
                        &frames[..actuators],
                        gain,
                        &speaker_frames[..speakers],
                        speaker_gain,
                        channels,
                        out,
                    );
                    if float {
                        std::ptr::copy_nonoverlapping(out.as_ptr(), data.cast::<f32>(), out.len());
                    } else {
                        let data = std::slice::from_raw_parts_mut(data.cast::<i16>(), out.len());
                        for (d, &s) in data.iter_mut().zip(out.iter()) {
                            *d = (s * 32767.0) as i16;
                        }
                    }
                    render.ReleaseBuffer(got as u32, 0)?;
                    played += got as u64;
                } else if padding == 0 {
                    starved += 1;
                }
                if LOG.load(Ordering::Relaxed) && logged.elapsed() >= Duration::from_secs(5) {
                    let secs = logged.elapsed().as_secs_f32();
                    tracing::info!(
                        mixer_frames_per_s = stats.0 as f32 / secs,
                        dropped = stats.1,
                        peak_db = 20.0 * stats.2.max(1e-9).log10(),
                        played_per_s = played as f32 / secs,
                        starved,
                        "haptics: levels"
                    );
                    logged = Instant::now();
                    played = 0;
                    starved = 0;
                }
            }
            let _ = client.Stop();
            Ok(())
        }
    }
}

/// Hooks the mixer when `LARP_DS_HAPTICS` is on (default on when a PlayStation
/// controller is detected; `0` disables), once, in the main image.
#[cfg(windows)]
pub(super) fn install() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(base) = crate::runtime::main_image() else {
        #[cfg(feature = "diagnostics")]
        cadence::on_hook(Err("main image unavailable"));
        return;
    };
    // SAFETY: called while the HLE modules are set up, before the title runs.
    unsafe { apply_asked(base, crate::runtime::image_size(base)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_slider_mutes_all_feedback_and_discards_pending_data() {
        use super::super::{Feedback, playstation};

        // Isolate title settings, the audio ring and the live trigger gate
        // from the other tests. This fixture opens no hardware devices.
        const CHILD: &str = "LARP_TEST_CONTROLLER_FEEDBACK";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("LARP_DS_TRIGGERS", "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let apply = |strength: u32| {
            let mut block = [0u8; larp_game::settings::BLOCK_SIZE];
            block[0x230..0x234].copy_from_slice(&strength.to_le_bytes());
            // SAFETY: complete private settings block, no title initialized.
            unsafe { crate::settings::applying(block.as_mut_ptr()) };
        };
        apply(10);
        let original = Feedback::current();
        let motors = original.motors(10, 20);
        assert_eq!(motors.speeds(), (10, 20));
        let mut ring = Ring::new(8);
        ring.push(&[1.0], &[1.0]);
        *lock() = Some(ring);
        SPEAKER_QUEUE.push(&[0.5; FRAME], &[0.5; FRAME]);
        playstation::set_live_trigger_intensity("strong");
        playstation::set_levels(original, 1.0, 1.0);
        let active = playstation::triggers();
        assert_ne!(active, playstation::Triggers::default());

        apply(0);
        assert_eq!(motors.speeds(), (0, 0));
        assert_eq!(lock().as_ref().unwrap().len, 0);
        assert_eq!(SPEAKER_QUEUE.pop_into(&mut [[0.0; 2]]), 0);
        assert_eq!(playstation::triggers(), playstation::Triggers::default());
        playstation::set_levels(Feedback::current(), 1.0, 1.0);
        apply(1);
        // A late event from before the mute must also stay silent.
        playstation::set_levels(original, 1.0, 1.0);
        assert_eq!(playstation::triggers(), playstation::Triggers::default());
        assert_eq!(motors.speeds(), (0, 0));
        let resumed = Feedback::current();
        assert_eq!(resumed.motors(10, 20).speeds(), (10, 20));
        playstation::set_levels(resumed, 1.0, 1.0);
        assert_eq!(playstation::triggers(), active);
    }

    #[test]
    fn ring_keeps_order_and_drops_oldest() {
        let mut r = Ring::new(4);
        r.push(&[1.0, 2.0, 3.0], &[-1.0, -2.0, -3.0]);
        r.push(&[4.0, 5.0], &[-4.0, -5.0]);
        assert_eq!(r.dropped, 1);
        assert_eq!(r.frames, 2);
        assert_eq!(r.peak, 5.0);
        let mut out = [[0.0; 2]; 8];
        assert_eq!(r.pop_into(&mut out), 4);
        assert_eq!(
            out[..4],
            [[2.0, -2.0], [3.0, -3.0], [4.0, -4.0], [5.0, -5.0]]
        );
        assert_eq!(r.pop_into(&mut out), 0);
        r.push(&[1.0, 2.0, 3.0], &[0.0; 3]);
        r.trim(1);
        assert_eq!(r.pop_into(&mut out), 1);
        assert_eq!(out[0], [3.0, 0.0]);
    }

    #[test]
    fn interleaves_on_channels_3_and_4() {
        let mut out = [9.0f32; 8];
        interleave(&[[0.1, -0.2], [0.5, 0.9]], 2.0, &[], 1.0, 4, &mut out);
        assert_eq!(out, [0.0, 0.0, 0.2, -0.4, 0.0, 0.0, 1.0, 1.0]);
        // Fewer than 4 channels: nothing is played.
        let mut out = [9.0f32; 4];
        interleave(
            &[[0.1, 0.2], [0.3, 0.4]],
            1.0,
            &[[1.0; 2]],
            1.0,
            2,
            &mut out,
        );
        assert_eq!(out, [0.0; 4]);
    }

    #[test]
    fn pad_speaker_is_opt_in() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("auto")] {
            assert!(!speaker_enabled(off), "{off:?}");
        }
        for on in [Some("1"), Some("on")] {
            assert!(speaker_enabled(on), "{on:?}");
        }
    }

    #[test]
    fn speaker_and_actuators_have_independent_levels_and_lengths() {
        let mut out = [9.0; 12];
        let speaker = [[0.25, -2.0], [f32::NAN, f32::INFINITY], [1.0, -0.25]];
        interleave(&[[0.2, -0.3]], 1.0, &speaker, 2.0, 4, &mut out);
        assert_eq!(
            out,
            [
                0.5, -1.0, 0.2, -0.3, 0.0, 0.0, 0.0, 0.0, 1.0, -0.5, 0.0, 0.0
            ]
        );
        interleave(&[], 4.0, &speaker[..1], 0.5, 4, &mut out);
        assert_eq!(out[..4], [0.125, -1.0, 0.0, 0.0]);
        assert_eq!(out[4..], [0.0; 8]);
        for input in [None, Some(""), Some("NaN"), Some("inf"), Some("oops")] {
            assert_eq!(speaker_gain(input), 1.0);
        }
        assert_eq!(speaker_gain(Some(" 50 ")), linear_gain(24.0).unwrap());
        assert_eq!(speaker_gain(Some("-6")), linear_gain(-6.0).unwrap());
    }

    #[test]
    fn speaker_queue_bounds_latency_and_preserves_partial_blocks_across_wrap() {
        let queue = SpeakerQueue::new();
        let mut out = [[0.0; 2]; FRAME];
        for i in 0..RING / FRAME {
            queue.push(&[i as f32; FRAME], &[-(i as f32); FRAME]);
        }
        assert_eq!(queue.pop_into(&mut out[..1]), 1);
        let oldest = ((RING - BACKLOG) / FRAME) as f32;
        assert_eq!(out[0], [oldest, -oldest]);
        queue.push(&[0.3; FRAME], &[-0.3; FRAME]);
        assert_eq!(queue.pop_into(&mut out), FRAME);
        assert_eq!(out[0], [oldest + 1.0, -oldest - 1.0]);
        for _ in 1..BACKLOG / FRAME {
            assert_eq!(queue.pop_into(&mut out), FRAME);
        }
        assert_eq!(out, [[0.3, -0.3]; FRAME]);
        assert_eq!(queue.pop_into(&mut out), 0);
    }

    #[test]
    fn absent_buffers_are_silent_and_mono_never_reads_a_second_pointer() {
        let mut group = [0usize; GROUP_SIZE / 8];
        let at = group.as_mut_ptr() as usize;
        let left = [0.25f32; FRAME];
        let right = [-0.5f32; FRAME];
        // SAFETY: real, aligned channel arrays live throughout each borrow.
        unsafe {
            assert!(buffers(0).is_none());
            assert!(buffers(at).is_none());
            let channels = (at + GROUP_CHANNELS) as *mut u32;
            *channels = 1;
            assert!(buffers(at).is_none());
            let pointers = (at + GROUP_BUFFERS) as *mut *const f32;
            *pointers = left.as_ptr();
            assert_eq!(buffers(at), Some((&left, &left)));
            *channels = 2;
            assert!(buffers(at).is_none());
            *pointers.add(1) = right.as_ptr();
            assert_eq!(buffers(at), Some((&left, &right)));
            *channels = u32::MAX;
            assert!(buffers(at).is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn endpoint_names() {
        assert!(player::is_dualsense(
            "Speakers (DualSense Wireless Controller)"
        ));
        assert!(player::is_dualsense("Speakers (Wireless Controller)"));
        assert!(!player::is_dualsense("Speakers (Realtek(R) Audio)"));
    }

    #[cfg(windows)]
    #[test]
    fn endpoint_selection_skips_failing_and_stereo_endpoints_to_reach_usb_4ch() {
        let candidates = vec![
            (0u32, "Speakers (Realtek(R) Audio)".to_owned()),
            (1u32, "Speakers (Wireless Controller)".to_owned()),
            (2u32, "Headset (Wireless Controller)".to_owned()),
            (3u32, "Speakers (DualSense Wireless Controller)".to_owned()),
        ];
        let picked = player::select_endpoint(candidates, |&id, _| match id {
            1 => Err("AUDCLNT_E_DEVICE_INVALIDATED"),
            2 => Ok(2),
            3 => Ok(4),
            other => panic!("non-DualSense endpoint {other} should not be probed"),
        });
        assert_eq!(
            picked,
            Some((3u32, "Speakers (DualSense Wireless Controller)".to_owned()))
        );

        // When every matching candidate fails or is non-4-channel, returns None cleanly.
        let none = player::select_endpoint(
            vec![
                (10u32, "Speakers (Wireless Controller)".to_owned()),
                (11u32, "Headset (DualSense Wireless Controller)".to_owned()),
            ],
            |&id, _| if id == 10 { Err("unavailable") } else { Ok(2) },
        );
        assert_eq!(none, None);
    }

    #[cfg(windows)]
    #[test]
    fn wake_player_interrupts_reconnect_wait_promptly() {
        use std::time::{Duration, Instant};

        let seq = wake_seq();
        let waker = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            wake_player();
        });
        let started = Instant::now();
        wait_for_retry(seq, Duration::from_secs(3));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "retry wait should wake promptly on USB reconnect or shutdown"
        );
        waker.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn mixer_hook_respects_haptics_and_dualsense_modes() {
        use super::super::playstation::Mode;

        for mode in [Mode::Off, Mode::Auto, Mode::Both, Mode::Native] {
            let blocker = |raw| hook_disabled_by(parse_haptics_setting(raw), || mode);
            assert_eq!(blocker(Some("0")), Some(HookDisabledBy::Haptics));
            assert_eq!(blocker(Some("1")), None);
            for raw in [None, Some("auto")] {
                assert_eq!(
                    blocker(raw),
                    (mode == Mode::Off).then_some(HookDisabledBy::DualSense)
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn explicit_haptics_skips_dualsense_mode_lookup() {
        let mode = || -> super::super::playstation::Mode {
            panic!("only Auto should consult LARP_DUALSENSE")
        };
        assert_eq!(
            hook_disabled_by(HapticsSetting::Off, mode),
            Some(HookDisabledBy::Haptics)
        );
        assert_eq!(hook_disabled_by(HapticsSetting::ForceOn, mode), None);
    }

    #[test]
    fn haptics_env_parser_trims_whitespace() {
        assert_eq!(parse_haptics_setting(None), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("")), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("   ")), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("0")), HapticsSetting::Off);
        // Windows cmd `set LARP_DS_HAPTICS=0 && ...` leaves a trailing space.
        assert_eq!(parse_haptics_setting(Some("0 ")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some(" off ")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some("FALSE")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some("1")), HapticsSetting::ForceOn);
        assert_eq!(parse_haptics_setting(Some("1 ")), HapticsSetting::ForceOn);
        assert_eq!(
            parse_haptics_setting(Some(" true ")),
            HapticsSetting::ForceOn
        );
    }

    #[test]
    fn live_gain_updates_linear_scale_and_clamps() {
        set_gain_db(0.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - 1.0).abs() < 1e-5);
        set_gain_db(6.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - 1.995_262).abs() < 1e-4);
        set_gain_db(100.0);
        let max_scale = 10f32.powf(24.0 / 20.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - max_scale).abs() < 1e-4);
        set_gain_db(-100.0);
        let min_scale = 10f32.powf(-24.0 / 20.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - min_scale).abs() < 1e-5);
        set_gain_db(f32::NAN);
        set_gain_db(f32::INFINITY);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - min_scale).abs() < 1e-5);
    }

    #[test]
    fn the_start_gain_is_clamped_like_the_live_one() {
        let db = |db: f32| 10f32.powf(db / 20.0);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(close(gain_from_text(Some("40")), db(24.0)));
        assert!(close(gain_from_text(Some("-100")), db(-24.0)));
        assert!(close(gain_from_text(Some(" 8 ")), db(8.0)));
        assert!(close(gain_from_text(Some("0")), 1.0));
        for junk in [None, Some(""), Some("x"), Some("NaN"), Some("inf")] {
            assert!(close(gain_from_text(junk), db(DEFAULT_GAIN_DB)), "{junk:?}");
        }
    }
}
