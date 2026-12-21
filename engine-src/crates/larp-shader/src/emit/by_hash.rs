//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`], [`SUN_TILE_PACK`], [`WATER_TAPS`]): a stretch of the program's GFX10 code is
//!   swapped for other GFX10 code before decoding (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::patched_code`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds. Code replaced to keep more in LDS than the title's build of the program
//!   allocates gets its LDS by the same key ([`LDS_BYTES`]).
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], [`IDLE_LDS_READS`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`STRIPPED_GONE`], [`LOOPS_OPEN`], with [`TILED_SHADOW_PAIRS`] and [`HAIR_SHADOWS`] for
//!   the tiled shadow switches): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`], [`idle_lds_reads`],
//!   [`lowering`], [`stripped_gone`], [`loops_open`]: the lists' analyses are general, the
//!   lists say for which programs they are on). The key is the hash a program is known by ([`hash`]): the first 16 hex digits of the BLAKE3 of
//!   its container, which the saved shaders, the logs and the crash reports name it with.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

use crate::dxbc::{Container, FourCC};
use crate::ir::Reg;

// Per-shader pass vectors from larp-more-better v0.6.3 (GPL-3.0-or-later).
pub(crate) mod tune_table;
#[allow(unused_imports)]
pub(crate) use tune_table::current_tune;
pub(crate) use tune_table::tune_for;

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table.
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

// Adapted from @frizzynero (nerofrizzy/Whiskey v0.1.1), sun tiles in 2f03a2df10503cef.
// s20 holds the OR reduction read at 0xbe8. Keep its low nibble before the load at
// 0x1334 replaces s20. Nothing else uses s9 before the pack. s8 comes from s21 & 15
// or 2 via readfirstlane, so shifting and adding cannot carry between fields.
// Neither SCC result is read before the next shift at 0x1390. s46 feeds v23..v26
// for image_store at 0x13e4. Whether that view saturates to a byte is unverified.
const SUN_TILE_PACK: &[Code] = &[
    Code {
        len: 7424,
        fnv: 0x7c6d_ae8c_1b0c_607b,
        from: 0x1330,
        to: 0x1334,
        words: &[0x8709_8F14], // s_and_b32 s9, s20, 15
        every_host: true,
    },
    Code {
        len: 7424,
        fnv: 0x7c6d_ae8c_1b0c_607b,
        from: 0x1354,
        to: 0x1358,
        words: &[0x98AE_0809], // s_lshl4_add_u32 s46, s9, s8
        every_host: true,
    },
];

// Only the matching program's feed_code digest depends on this experiment.
fn sun_tile_pack() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| sun_tile_requested(std::env::var("LARP_SUN_TILE_PACK").ok().as_deref()))
}

// Tequila keeps this on by default (VODKA 0.7.1 ships it opt-in): it is the confirmed
// fix for the 16x16 black squares in sunlight (Whiskey f0df676, ported in 6acd1c6).
// `LARP_SUN_TILE_PACK=0` (or off/false) turns it off.
fn sun_tile_requested(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
}

// Private A/B for CS_TemporalResolve2_Water, adapted from PoolBoyVI's VODKA #1285.
// The 3x3 temporal search uses all four projected taps even when only store zero
// survives. Reuse the existing s96 (half = 1, full = 0). As in #1285, the
// v_nop at 0x114 can set SCC before 0x118 replaces it. The next writer after
// the loop index is at 0x1e0, before its reader at 0x1e8. Preserve s74 and
// the loop back-edge. This experiment leaves the one/four-store split intact.
const WATER_TAPS: &[Code] = &[
    Code {
        len: 78528,
        fnv: 0x50dd_1599_dd20_8467,
        from: 0x114,
        to: 0x118,
        every_host: true,
        words: &[0x8F59_8160], // s_lshl_b32 s89, s96, 1
    },
    Code {
        len: 78528,
        fnv: 0x50dd_1599_dd20_8467,
        from: 0x1d8,
        to: 0x1dc,
        every_host: true,
        words: &[0x9302_594A], // s_mul_i32 s2, s74, s89
    },
];

fn water_taps_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_WATER_TAPS").ok().as_deref() == Some("1"))
}

fn water_tap_rules(
    len: usize,
    fnv: u64,
    enabled: impl Fn() -> bool,
) -> impl Iterator<Item = &'static Code> {
    WATER_TAPS
        .iter()
        .filter(move |r| r.len == len && r.fnv == fnv && enabled())
}

const S_NOP: u32 = 0xBF80_0000;

/// The rules for a program's GFX10 code as stored, on this host, in the table's
/// order: a program may have several, each a stretch of its own.
pub(super) fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    code_rules_for(code.len(), code_key(code))
}

fn code_rules_for(len: usize, fnv: u64) -> impl Iterator<Item = &'static Code> {
    code_rules_with(len, fnv, sun_tile_pack)
        .chain(water_tap_rules(len, fnv, water_taps_enabled))
}

fn code_rules_with(
    len: usize,
    fnv: u64,
    sun_pack: impl Fn() -> bool,
) -> impl Iterator<Item = &'static Code> {
    let matches = move |r: &&Code| r.len == len && r.fnv == fnv;
    let sun = SUN_TILE_PACK
        .iter()
        .filter(move |r| matches(r) && sun_pack());
    CODE.iter()
        .filter(matches)
        .chain(sun)
        .filter(|r| r.every_host || super::host_uses_wave32())
}

/// Apply the active rules to the program's GFX10 code as stored.
pub(crate) fn replace_code(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    apply_code_rules(code, rules);
}

fn apply_code_rules(code: &mut [u8], rules: impl IntoIterator<Item = &'static Code>) {
    for rule in rules {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Shared memory required by replacement code on every host, keyed by the same
/// (length, FNV-1a) as CODE. The last field is the allocation in bytes.
const LDS_BYTES: &[(usize, u64, u32)] = include!("by_hash/lds_bytes.rs");

fn lds_rule(len: usize, fnv: u64) -> Option<u32> {
    LDS_BYTES.iter().find(|e| e.0 == len && e.1 == fnv).map(|e| e.2)
}

/// Only hash candidates. This runs once per lowering attempt, on the original code.
pub(super) fn lds_bytes(code: &[u8], cs: &crate::native::ComputeIo) -> u32 {
    if !LDS_BYTES.iter().any(|e| e.0 == code.len()) {
        return cs.lds_bytes();
    }
    lds_rule(code.len(), code_key(code)).unwrap_or_else(|| cs.lds_bytes())
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// `ds_swizzle_b32` gives 0 for a source lane outside EXEC, as the ISA has it (the
    /// instruction reads `thread_valid[j] ? data[j] : 0`), where every lane of the wave walks
    /// the code and EXEC is each lane's guard. Without the rule a swizzle reads whatever the
    /// source lane's register holds.
    pub swizzle_exec: bool,
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead (`Lower::live_edges`), so a
    /// value without a host form there stops nothing. The entry's comment says why no lane
    /// that comes that way reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c`.
pub(super) fn rules(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { swizzle_exec: false, unread: &[] }) };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form. For a program whose wave is its unit of work (a tile, a probe):
    /// each half-wave on its own would compute half-tile results.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`lane_pairs` in the parent module). A host wave then is a whole console
    /// wave and gives the wave-wide values itself. A group of one wave can keep its own
    /// group memory and barriers. Larger groups use only the dword and initial barrier
    /// the host waves count themselves with. The entry's comment names the wave-wide
    /// values and why each half-wave's own would be wrong.
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it. The
    /// per-lane branches around its wave-wide values are taken by the whole console wave
    /// (`widen` in the parent module, on the program with every skip left in), and the two
    /// host waves exchange those values through group memory. The entry's comment names the
    /// wave-wide values and why each half-wave's own would be wrong.
    ///
    /// Unlike [`Rule::WaveWide`] it is tried after the exact forms, with the resources
    /// (waterfall proofs) tracked on the per-lane form of the program and with the lowering's
    /// rules for console branches (`lower::with_console_branches`: lane loops kept whole in
    /// their regions, values made of scalars read without an exchange).
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form – and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no
    /// exchange. For a program whose wave is its unit of work: each half-wave on its own would
    /// compute half-wave results.
    ///
    /// Not `emit`'s own wave-wide form, which starts from the program with its skips left
    /// out: there a wave with no lane in EXEC walks into loops the console never enters with
    /// EXEC empty, and a loop left by a VCC test (`s_cbranch_vccz` back while no lane's compare
    /// holds) never ends, since no lane's compare can hold. It runs to the iteration limit
    /// with every group barrier inside it, which is what stood on the card in four runs
    /// (`ptfx_CS_lightAtlas_Sprite`, 0x3898..0x612c, entered with the skip at 0x377c gone).
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    /// Each host wave counts its own lanes and reserves its own slots with its own atomic add:
    /// no group barrier and no group memory but the dword the host waves count themselves with.
    /// For a program whose first form translates, with the two host waves exchanging lane masks
    /// and the reservation's base through group memory, and loses one host wave's slots on a
    /// host: the entry's comment says what was seen.
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Optimization profile selected for a single program by hash (`PROFILES` or
/// `LARP_SHADER_PROFILES`), trading cross-block CSE, hoisting, and
/// rematerialization against Wave32 register pressure and occupancy.
/// Adapted from @frizzynero (nerofrizzy/Whiskey v0.1.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) enum OptProfile {
    /// Default pressure-aware heuristic (`Balanced` / `WideLoads` / `Standard`).
    #[default]
    Auto,
    /// Pure baseline: full cross-block CSE, `DOM_LOADS`, descriptor hoisting, LICM.
    Standard,
    /// Pressure-aware relief: local handles/host-table/fixed/const-int,
    /// no `DOM_LOADS`, no heap-handle hoisting, capped header LICM & loop handles.
    Balanced,
    /// Full pressure relief: all CSE block-local, no `DOM_LOADS`,
    /// no `place_descriptors`, no heap-handle hoisting, no LICM.
    Aggressive,
    /// Baseline minus `place_descriptors`, `hoist_heap_handles`, and cross-block
    /// `FIXED`/`DOM_LOADS`; keeps full cross-block pure `REUSE` and LICM.
    NoFixed,
    /// Baseline minus `place_descriptors`, `hoist_heap_handles`, and LICM;
    /// keeps full cross-block pure `REUSE` and `FIXED`/`DOM_LOADS`.
    NoHoist,
    /// Baseline + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    RematOnly,
    /// `Balanced` + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    BalancedRemat,
    /// `Balanced` + Phase 1 + Phase 2 + Phase 3 intra-block sinking.
    BalancedSinkRemat,
    /// `Aggressive` + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    AggressiveRemat,
    /// `Aggressive` + Phase 1 + Phase 2 + Phase 3 intra-block sinking.
    AggressiveSinkRemat,
    /// `NoHoist` + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    NoHoistRemat,
    /// `NoFixed` + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    NoFixedRemat,
    /// `Standard` + aggressive shifted & reassociated 128-bit `Load4` raw-buffer vectorization.
    WideLoads,
    /// `Balanced` + `wide_shifted_loads`.
    BalancedWide,
    /// `BalancedRemat` + `wide_shifted_loads`.
    BalancedRematWide,
    /// `BalancedSinkRemat` + `wide_shifted_loads`.
    BalancedSinkRematWide,
    /// `NoHoist` + `wide_shifted_loads`.
    NoHoistWide,
    /// `AggressiveSinkRemat` + `wide_shifted_loads`.
    AggressiveSinkRematWide,
    /// `Standard` CSE/LICM/dom_loads, but `place_descriptors` hoists only loop descriptors.
    LoopOnlyDesc,
    /// `LoopOnlyDesc` + `wide_shifted_loads`.
    LoopOnlyDescWide,
}

impl OptProfile {
    fn tag(self) -> u64 {
        match self {
            Self::Auto => 0,
            Self::Standard => 1,
            Self::Balanced => 2,
            Self::Aggressive => 3,
            Self::NoFixed => 4,
            Self::NoHoist => 5,
            Self::RematOnly => 6,
            Self::BalancedRemat => 7,
            Self::BalancedSinkRemat => 8,
            Self::AggressiveRemat => 9,
            Self::AggressiveSinkRemat => 10,
            Self::NoHoistRemat => 11,
            Self::NoFixedRemat => 12,
            Self::WideLoads => 13,
            Self::BalancedWide => 14,
            Self::BalancedRematWide => 15,
            Self::BalancedSinkRematWide => 16,
            Self::NoHoistWide => 17,
            Self::AggressiveSinkRematWide => 18,
            Self::LoopOnlyDesc => 19,
            Self::LoopOnlyDescWide => 20,
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" => Some(Self::Auto),
            "standard" | "std" | "baseline" => Some(Self::Standard),
            "balanced" | "bal" | "exp9b" => Some(Self::Balanced),
            "aggressive" | "agg" | "exp9" => Some(Self::Aggressive),
            "nofixed" | "no_fixed" => Some(Self::NoFixed),
            "nohoist" | "no_hoist" => Some(Self::NoHoist),
            "rematonly" | "remat_only" | "remat" => Some(Self::RematOnly),
            "balancedremat" | "balanced_remat" | "balremat" => Some(Self::BalancedRemat),
            "balancedsinkremat" | "balanced_sink_remat" | "balsink" | "exp10" => {
                Some(Self::BalancedSinkRemat)
            }
            "aggressiveremat" | "aggressive_remat" | "aggremat" => Some(Self::AggressiveRemat),
            "aggressivesinkremat" | "aggressive_sink_remat" | "aggsink" => {
                Some(Self::AggressiveSinkRemat)
            }
            "nohoistremat" | "nohoist_remat" | "no_hoist_remat" => Some(Self::NoHoistRemat),
            "nofixedremat" | "nofixed_remat" | "no_fixed_remat" => Some(Self::NoFixedRemat),
            "wideloads" | "wide_loads" | "load4" => Some(Self::WideLoads),
            "balancedwide" | "balanced_wide" => Some(Self::BalancedWide),
            "balancedrematwide" | "balanced_remat_wide" => Some(Self::BalancedRematWide),
            "balancedsinkrematwide" | "balanced_sink_remat_wide" => {
                Some(Self::BalancedSinkRematWide)
            }
            "nohoistwide" | "no_hoist_wide" => Some(Self::NoHoistWide),
            "aggressivesinkrematwide" | "aggressive_sink_remat_wide" => {
                Some(Self::AggressiveSinkRematWide)
            }
            "looponlydesc" | "loop_only_desc" => Some(Self::LoopOnlyDesc),
            "looponlydescwide" | "loop_only_desc_wide" => Some(Self::LoopOnlyDescWide),
            _ => None,
        }
    }
}

const PROFILES: &[(u64, OptProfile)] = include!("by_hash/profiles.rs");

/// `larp-more-better` v0.6.1 per-shader tune table entries that genuinely disable hoisting
/// (`licm_mode: "Off"`, `d2_deschoist: "Off"`). The 10 `"pressure_hoist": false` entries
/// (including `8bbcbda6008eaa37`, `b37565055f2f7d3b` glass, and `c5d4ff74b695d1f2` tinted glass)
/// mean *unrestrained full LICM* and are handled via `TUNE_NO_PRESSURE_HOIST` in `tune_table.rs`
/// (mapping them to `OptProfile::NoHoist` here inverted their meaning and disabled all hoisting!).
const LMB_PROFILES: &[(u64, OptProfile)] = &[
    (0x5e197ce95da2d6ad, OptProfile::NoHoist), // LMB: licm/deschoist/sink off
    (0x6697dff15287e544, OptProfile::NoHoist), // LMB: licm/deschoist/sink off
];

fn lmb_tune_profiles_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_LMB_TUNE_PROFILES")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
    })
}

struct EnvProfiles {
    map: std::collections::HashMap<u64, OptProfile>,
    wildcard: Option<OptProfile>,
}

fn parse_profile_spec(spec: &str) -> EnvProfiles {
    let mut map = std::collections::HashMap::new();
    let mut wildcard = None;
    for raw_line in spec.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        for token in line.split([',', ';']) {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            let Some((lhs, rhs)) = token.split_once('=') else {
                continue;
            };
            let Some(prof) = OptProfile::parse(rhs) else {
                continue;
            };
            let key = lhs.trim();
            if key == "*" {
                wildcard = Some(prof);
            } else {
                let hex = key
                    .strip_prefix("0x")
                    .or_else(|| key.strip_prefix("0X"))
                    .unwrap_or(key);
                if let Ok(h) = u64::from_str_radix(hex, 16) {
                    map.insert(h, prof);
                }
            }
        }
    }
    EnvProfiles { map, wildcard }
}

fn env_profiles() -> &'static EnvProfiles {
    static ENV: std::sync::OnceLock<EnvProfiles> = std::sync::OnceLock::new();
    ENV.get_or_init(|| {
        let Some(val) = std::env::var("LARP_SHADER_PROFILES").ok() else {
            return EnvProfiles {
                map: std::collections::HashMap::new(),
                wildcard: None,
            };
        };
        let trimmed = val.trim();
        let text = if let Some(path) = trimmed.strip_prefix('@') {
            std::fs::read_to_string(path).unwrap_or_default()
        } else {
            trimmed.to_owned()
        };
        parse_profile_spec(&text)
    })
}

/// The resolved optimization profile for program hash `h`.
/// Returns `OptProfile::Auto` for `h == 0` (synthetic modules outside `enter_hash`).
pub(crate) fn opt_profile_of(h: u64) -> OptProfile {
    if h == 0 {
        return OptProfile::Auto;
    }
    let env = env_profiles();
    if let Some(&prof) = env.map.get(&h) {
        return prof;
    }
    if let Some(prof) = env.wildcard {
        return prof;
    }
    if let Some((profile, _)) = tune_table::measured_default(h) {
        return profile;
    }
    // NVIDIA Wave32 only. Keep foliage's block-local loads and sink
    // short-lived arithmetic. TerrainNormalTint benefits from reusing
    // loads across blocks, while TerrainTransform needs local fixed
    // loads to keep its peak down. Sink across blocks in glass to
    // offset the longer lifetime of the light fields reused by CODE.
    // The profile tag feeds rules_for.
    if super::host_nvidia() && super::host_uses_wave32() {
        match h {
            0x89a6_2261_7919_c92a => return OptProfile::BalancedRemat,
            0xdf4b_2c77_98c1_4c90 => return OptProfile::RematOnly,
            0x56a8_4ca7_3fca_9a9c => return OptProfile::NoFixedRemat,
            0x5630_e9f8_8a7b_f24d => return OptProfile::BalancedSinkRemat,
            // Wave 7 f7h: validated Ada Wave32 RematOnly profiles for giant
            // sr_tracing glasses/SSR resolve & prepass shaders (cuts inner loop
            // reads and peak SSA 236->223, 224->219, 237->226, 144->121).
            0xbb85_ae39_b748_72a7
            | 0x4be5_9685_cba3_5bdf
            | 0xa647_8bc7_f371_1c07
            | 0x7168_dd78_1ca7_efb9 => return OptProfile::RematOnly,
            _ => {}
        }
    }
    // The static tables were measured on NVIDIA Ada/Blackwell Wave32 (4080/5080 RTX 50 DXIL
    // timings). Their remat/hoist choices trade register pressure for the 32-lane occupancy
    // cliff, which AMD RDNA (Wave64 by default) and Intel Arc (Wave8/16) never hit, so they
    // fall back to the per-module heuristics there. An env profile above still applies anywhere.
    if !tuned_host() {
        return OptProfile::Auto;
    }
    if let Some(e) = PROFILES.iter().find(|e| e.0 == h) {
        return e.1;
    }
    if lmb_tune_profiles_enabled()
        && let Some(e) = LMB_PROFILES.iter().find(|e| e.0 == h)
    {
        return e.1;
    }
    OptProfile::Auto
}

/// Whether the per-hash tuning tables (`PROFILES`, `LMB_PROFILES`, the static/JSON tune table)
/// apply on this host: they were measured on NVIDIA Wave32 only.
fn tuned_host_from(nvidia: bool, wave32: bool) -> bool {
    nvidia && wave32
}

#[cfg(test)]
thread_local! {
    /// Test override of [`tuned_host`]. Unset means "tuned host", so the table tests keep
    /// asserting the table contents without racing on the process-wide NVIDIA flag.
    pub(crate) static TEST_TUNED_HOST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// [`tuned_host_from`] for the current adapter.
pub(crate) fn tuned_host() -> bool {
    #[cfg(test)]
    {
        TEST_TUNED_HOST.get().unwrap_or(true)
    }
    #[cfg(not(test))]
    {
        tuned_host_from(super::host_nvidia(), super::host_uses_wave32())
    }
}

/// The resolved optimization profile of the program currently being emitted on this thread.
pub(crate) fn current_opt_profile() -> OptProfile {
    opt_profile_of(current_hash())
}

/// Programs whose LDS reads stay inside the group's memory in the lanes outside EXEC
/// (`lower::with_idle_lds_reads`). Each of them runs on a host of 32-lane waves in a form that
/// leaves skips or early-outs out, so that every lane walks to the group barriers its LDS
/// accesses need; the lanes the console keeps out of a region then stand at its `ds_read`s
/// with whatever their address registers last held (the places of each program with its
/// entries).
// The same holds for every program that reads LDS under a guard; the rule is by hash only so
// that the other programs' translations stay as they are.
const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

/// Whether the program in `c` is one of [`IDLE_LDS_READS`].
pub(super) fn idle_lds_reads(c: &Container) -> bool {
    idle_lds_reads_of(hash(c))
}

fn idle_lds_reads_of(h: u64) -> bool {
    IDLE_LDS_READS.contains(&h)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`. A first-lane read of a value alike in every lane is then the
/// lane's own value (no exchange), and a branch on such values is one the wave takes
/// together (the two host waves can meet behind it).
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number): one host wave
/// holds all of them, and the halves meet before and after the region.
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`): the
/// count is the host view's size over the stride of the program's used-resource entry, as for
/// a view an instruction uses.
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is made
/// with each at the same place and coordinates, and each channel is taken from the sample of the
/// edge the wave came into the join by. The host has no sampler handle that control flow picks
/// (neither a phi nor a select of handles), so the program does not translate otherwise. What
/// the console code does, and the places of each program: with the entries.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`): between two of the console's `s_barrier`s, every LDS dword that
/// one lane writes and another lane reads is touched only by atomics, or by one lane alone. The
/// two host waves of a console wave then keep every order the program relies on without the
/// group barriers a console wave split in two otherwise gets before its LDS accesses
/// (`lower::lds_meetings`), and the wave-wide values are the allocation idiom's, whose
/// reservation may be an atomic add on a counter in LDS (`lower::wave_local`), shared by the
/// whole group as a buffer counter is by every group. These programs' local waves reserve no
/// exchange dwords. (The host waves' own count, `wave_base`, keeps its barrier in the prologue.)
///
/// The number is the LDS the program's own arrays take, in dwords (the console allocates in
/// 512-byte steps): the dword the host waves count themselves with (`wave_base`) goes after it,
/// inside the 32 KiB a host group may have. Every form of the program gets its LDS cut to that
/// number, so the program must not reach past it: say in the entry what bounds its addresses.
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered views are all rasterizer ordered on the console (its
/// primitive-ordered section, which waits for the earlier overlapping waves before it reads
/// and writes them): every UAV handle of the program is declared rasterizer ordered
/// (`Shader::heap_handle`). What in the console code shows which views the section orders:
/// with the entries.
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add. What the program adds and what
/// the driver refuses: with the entries.
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// Programs whose scalar buffer reads (`s_buffer_load_dword*`) of a table's SRV at an offset
/// the code computes must stop at the title's view (`Lower::smem`): each such entry is taken
/// as a slot alone (`HostShader::slot_views`), so the host binds a raw view with the title's
/// bounds and D3D12 gives zero past it, as the console's range check does. Elsewhere the
/// entry may be served from the whole-heap view (`BYTES_IN_HEAP`), which keeps the view's
/// start but not its end. What the program reads past its view: with the entries.
const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

/// `Rule::WaveWide` compute programs whose cross-lane operations inside the byte-offset range
/// `[from, to)` are wave-local early-outs or wave-uniform scalar spills rather than 64-lane
/// tile reductions: on a Wave32 host, those run per host wave, while everything outside the
/// range keeps exact 64-lane `WaveWide`. Ported from skuza-oss/vodka PR #1850 (motixo,
/// 60fd1f4, unmerged upstream): the three CS_GenerateShadowMasks* programs spilled registers
/// badly on NVIDIA in hair close-ups. `LARP_LOCAL_WAVE_BODY=0` turns it off.
const LOCAL_WAVE_BODY: &[(u64, usize, usize)] = include!("by_hash/local_wave_body.rs");

fn local_wave_body() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_LOCAL_WAVE_BODY")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
    })
}

// Ported from larp-more-better (GPL-3.0-or-later), PR #4426 and issue #90.
/// Immediate point samples that round coordinates on a 1/256 texel grid.
const ROUNDED_POINT_SAMPLES: &[u64] = include!("by_hash/rounded_point_samples.rs");
/// Partition the froxel columns between adjacent 8x8 groups.
const SUBMERGED_VOLUME_COLUMNS: u64 = 0x926c_46ba_b3b8_6bd6;

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    pub rounded_points: bool,
    pub submerged_volume_columns: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// [`BOUNDED_SCALAR_READS`].
    pub bounded_scalar_reads: bool,
    /// [`LOCAL_WAVE_BODY`]: byte-offset range `[from, to)` kept wave-local on Wave32 hosts.
    pub local_wave_body: Option<(usize, usize)>,
    /// Table view containing a scalar unsigned UAV: user-data index and table dword.
    pub uint_buffer: Option<(u8, u32)>,
    /// [`SORT_RAY_TILES`]: LDS accesses at addresses made of the group's id stay inside the
    /// title's dwords (`lower::group_derived`).
    pub lds_title_bounds: bool,
}

/// The two ray-tile radix sorts (CS_SortRayTiles: a1bf269d5b19f025 without skips, and its
/// b1317a69b11072be sibling), 640 title LDS dwords each. Their histogram scratch is indexed by
/// the group's tile, and the edge tiles' indices run past the title's dwords: the console's
/// range check drops those writes and reads zero, while the native translation keeps its own
/// dwords behind the title's (the wave halves' exchange slots, `ds_add_rtn_u32` counters), which
/// such a write then overwrites (black sky bars and blotches on RTX 20/30/40, larp-more-better
/// v0.6.3's fix, GPL-3.0-or-later). Both also take a replacement shader where `shader-replace/`
/// ships one; this is for their native translation.
pub(super) const SORT_RAY_TILES: [u64; 2] = [0xa1bf_269d_5b19_f025, 0xb131_7a69_b110_72be];

/// The lowering details of the program in `c`.
pub(super) fn lowering(c: &Container) -> Lowering {
    lowering_of(hash(c))
}

pub(super) fn lowering_of(h: u64) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        rounded_points: ROUNDED_POINT_SAMPLES.contains(&h),
        submerged_volume_columns: h == SUBMERGED_VOLUME_COLUMNS,
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        bounded_scalar_reads: BOUNDED_SCALAR_READS.contains(&h),
        local_wave_body: LOCAL_WAVE_BODY
            .iter()
            .find(|e| e.0 == h && local_wave_body())
            .map(|e| (e.1, e.2)),
        uint_buffer: classifier_flags(h, classifier_uint()),
        lds_title_bounds: SORT_RAY_TILES.contains(&h),
    }
}

/// Whether the classifiers use R32_UINT for packed tile flags. Adapted from
/// VGLALALA/vodka-rdna 6b35050 and iceboerg00/larp-amd 526e909. This loses
/// tiled shadows on RTX 5060, so only AMD uses it by default.
pub fn classifier_uint() -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = ASKED.get_or_init(|| {
        super::lighting_override(std::env::var("LARP_CLASSIFIER_UINT").ok().as_deref())
    });
    asked.unwrap_or_else(super::host_is_amd)
}

/// The tile classifiers whose packed tile flags (table 0 +0x780, user data 4, dword 480) go
/// through R32_UINT views under [`classifier_uint`]: the RT shadow-tile classifier
/// (9991e29feaa26e3e) and the four tiled shadow classifiers larp-more-better v0.6.3
/// (GPL-3.0-or-later) reads them that way for: CS_CalcRasterClassificationListCounts
/// (eae3498e6553afa8), CS_CalcRTClassificationListCounts (67353810417f6c19),
/// CS_WriteRasterClassificationResults (b8f3f7979d6bbc50) and its RT sibling
/// (4e9b58cc637d9272). (Programs with a replacement shader, eae3... and b8f3..., read the flags
/// as that shader does; the entry holds for their native translation.)
const CLASSIFIER_FLAGS: [u64; 5] = [
    0x9991e29feaa26e3e,
    0x67353810417f6c19,
    0x4e9b58cc637d9272,
    0xeae3498e6553afa8,
    0xb8f3f7979d6bbc50,
];

fn classifier_flags(hash: u64, enabled: bool) -> Option<(u8, u32)> {
    (enabled && CLASSIFIER_FLAGS.contains(&hash)).then_some((4, 480))
}

#[test]
fn amd_lighting_only_types_the_five_classifier_flag_buffers() {
    for amd in [false, true] {
        for (value, enabled) in [
            (None, amd),
            (Some("invalid"), amd),
            (Some("0"), false),
            (Some(" off "), false),
            (Some("FALSE"), false),
            (Some("1"), true),
            (Some(" On "), true),
        ] {
            let uint = super::lighting_override(value).unwrap_or(amd);
            for hash in CLASSIFIER_FLAGS {
                assert_eq!(classifier_flags(hash, uint), enabled.then_some((4, 480)));
            }
            assert_eq!(classifier_flags(0x9991e29feaa26e3f, uint), None);
            assert_eq!(classifier_flags(0x6d7fe7745ab9c6d8, uint), None);
        }
    }
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            rounded_points: false,
            submerged_volume_columns: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            bounded_scalar_reads: false,
            local_wave_body: None,
            uint_buffer: None,
            lds_title_bounds: false,
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`, alone or under
/// the wave-wide branches) keep each `s_cbranch_execz` they leave out as a mark, and keep a wave
/// that has no lane left there from what the console does not run behind it (`ir::gone_on`,
/// `lower::Lower::gone`): at an early-out it ends; behind a skip it loads and stores nothing and
/// leaves every loop at its next test. What in the console code asks for it: with the entries.
///
/// Keyed by hash so that no other program reaches the code: CS_ClusterLightsWorldSpace
/// (d3e5b737ea7cc150), whose APPROXIMATE local-waves form also leaves early-outs out, chose
/// another form with it and stays as it was.
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Programs of [`STRIPPED_GONE`] whose stripped forms may also leave out the cautious half of
/// the stall guard (`ir::loops_open`): the tiled shadow programs, which keep skips to it and fall
/// to the approximate local-waves form with them (5 each in the first three). Their marks already
/// end every loop of a region for a wave with no lane left. Keyed by hash so that the water
/// program the guard was written for (CS_TransmissionVolumetrics_Tiled, dark 8 x 8 slabs without
/// it) keeps it. Which of them leave it out: [`loops_open_of`] (`LARP_TILED_SHADOWS_OPEN`).
/// Table layout ported from larp-more-better v0.6.3 (GPL-3.0-or-later).
pub(super) const LOOPS_OPEN: &[u64] = include!("by_hash/loops_open.rs");

/// CS_ShadowRenderTiledCascades (larp-rt-ultra 2.0): the tenth tiled shadow program of
/// [`LOOPS_OPEN`], which keeps the cautious guard unless `LARP_TILED_SHADOWS_OPEN=1` asks
/// (larp-more-better v0.6.3 opens all ten only on that request).
const SHADOW_RENDER_TILED_CASCADES: u64 = 0x191e_caed_66ee_a3b1;

/// `LARP_TILED_SHADOWS_OPEN` (read once).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopsOpen {
    /// Unset (or anything else): the nine tiled shadow programs Tequila has always opened, all
    /// of [`LOOPS_OPEN`] but [`SHADOW_RENDER_TILED_CASCADES`].
    Default,
    /// `0`, `off` or `false`: none; every stripped form keeps the full stall guard
    /// (larp-more-better v0.6.3's default).
    Closed,
    /// `1`, `on` or `true`: all ten (larp-more-better v0.6.3's opt-in).
    All,
}

fn loops_open_mode_for(value: Option<&str>) -> LoopsOpen {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false") => LoopsOpen::Closed,
        Some("1" | "on" | "true") => LoopsOpen::All,
        _ => LoopsOpen::Default,
    }
}

fn loops_open_mode() -> LoopsOpen {
    static MODE: std::sync::OnceLock<LoopsOpen> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| loops_open_mode_for(std::env::var("LARP_TILED_SHADOWS_OPEN").ok().as_deref()))
}

/// Whether the program in `c` leaves the cautious stall guard out ([`loops_open_of`]).
pub(super) fn loops_open(c: &Container) -> bool {
    loops_open_of(hash(c))
}

fn loops_open_of(h: u64) -> bool {
    loops_open_with(h, loops_open_mode(), hair_shadows())
}

fn loops_open_with(h: u64, mode: LoopsOpen, hair: HairShadows) -> bool {
    let listed = match mode {
        LoopsOpen::Closed => false,
        LoopsOpen::Default => h != SHADOW_RENDER_TILED_CASCADES && LOOPS_OPEN.contains(&h),
        LoopsOpen::All => LOOPS_OPEN.contains(&h),
    };
    // `LARP_HAIR_SHADOWS=guarded` keeps the whole guard on the hair programs.
    listed && !(hair == HairShadows::Guarded && HAIR_SHADOWS.contains(&h))
}

/// Whether the program in `c` is one of [`STRIPPED_GONE`].
pub(super) fn stripped_gone(c: &Container) -> bool {
    stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
}

/// The tiled shadow programs that take lane pairs ([`WHOLE`]: `Rule::LanePairs`, two console
/// lanes a host thread) by default: no LDS, no `s_barrier`, and their 64-lane ballots are the
/// whole console wave's with no exchange (the 16 x 16 stair-step blocks of the stripped forms
/// on NVIDIA). Ported from larp-more-better v0.6.3 (GPL-3.0-or-later), where native Windows
/// NVIDIA hosts pair them; Tequila pairs them on every host (`whole.rs`).
const TILED_SHADOW_PAIRS: &[u64] = include!("by_hash/tiled_shadow_pairs.rs");

/// The four tiled hair shadow programs (a subset of [`TILED_SHADOW_PAIRS`]), steered on their
/// own by `LARP_HAIR_SHADOWS`. Ported from larp-more-better v0.6.3 (GPL-3.0-or-later).
const HAIR_SHADOWS: &[u64] = include!("by_hash/hair_shadows.rs");

/// CS_ShadowRenderTiledCascadesAlphaCB: the sun's tiled shadow route larp-more-better v0.6.3
/// pairs on NVIDIA alone; here, with CS_ShadowRenderTiledCascadesCB, `LARP_PAIRED_SHADOWS`
/// ([`crate::paired_shadows`]) decides ([`rule_of`]).
const CASCADES_ALPHA_CB: u64 = include!("by_hash/cascades_alpha_cb.rs");
const CASCADES_CB: u64 = 0xbe6c_e5d8_49d5_1127;
/// The constant-cost RT local shadow classifier, wave-wide when the #432 routes are unpaired.
const RT_LOCAL_SHADOW_CLASSIFIER: u64 = 0x2620_6188_6907_2a85;

/// `LARP_TILED_SHADOWS` (read once): unset, `default`, `pairs` or `all` keep [`WHOLE`]'s lane
/// pairs for [`TILED_SHADOW_PAIRS`]; `stripped` takes those eleven and
/// [`SHADOW_RENDER_TILED_CASCADES`] (stripped already) to their stripped forms on every host, as
/// larp-more-better v0.6.3's switch of the same name does.
fn tiled_shadows_stripped() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| tiled_shadows_stripped_for(std::env::var("LARP_TILED_SHADOWS").ok().as_deref()))
}

fn tiled_shadows_stripped_for(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("stripped"))
}

/// `LARP_HAIR_SHADOWS` (read once), for [`HAIR_SHADOWS`] alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HairShadows {
    /// Unset (or anything else): as the other tiled shadow programs (`LARP_TILED_SHADOWS`).
    Default,
    /// `stripped`: the stripped form (its stall guard as `LARP_TILED_SHADOWS_OPEN` says).
    Stripped,
    /// `guarded`: the stripped form with the whole stall guard kept.
    Guarded,
    /// `pairs`: two console lanes a host thread (the whole console wave).
    Pairs,
}

fn hair_shadows_for(value: Option<&str>) -> HairShadows {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("stripped") => HairShadows::Stripped,
        Some("guarded") => HairShadows::Guarded,
        Some("pairs") => HairShadows::Pairs,
        _ => HairShadows::Default,
    }
}

fn hair_shadows() -> HairShadows {
    static MODE: std::sync::OnceLock<HairShadows> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| hair_shadows_for(std::env::var("LARP_HAIR_SHADOWS").ok().as_deref()))
}

/// The opaque RT reflection denoisers (larp-more-better v0.6.3, GPL-3.0-or-later, `RT_OPAQUE`):
/// CS_TemporalResolve2_Opaque_FrameStatistics, SpatialFilter_Std and SpatialFilter.
const RT_OPAQUE: [u64; 3] = include!("by_hash/rt_opaque.rs");

/// `LARP_RT_OPAQUE` (in [`crate::SWITCHES`], read once): on unless `0`, `off` or `false`.
#[allow(dead_code)] // no lowering or host hook consumes the set yet
pub(crate) fn rt_opaque_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch_on(std::env::var("LARP_RT_OPAQUE").ok().as_deref()))
}

/// Whether `h` is one of the opaque RT reflection denoisers ([`RT_OPAQUE`]) with
/// `LARP_RT_OPAQUE` on: the set a lowering or host rule for them is keyed by.
pub(crate) fn rt_opaque_of(h: u64) -> bool {
    rt_opaque_enabled() && RT_OPAQUE.contains(&h)
}

// --- `LARP_RR_RT_BLEND` -----------------------------------------------------------------------
//
// Ported from larp-more-better v0.6.3 (GPL-3.0-or-later; rickestrickster/larp v1.3.0-rr-release):
// with DLSS Ray Reconstruction on, the title's own opaque RT reflection denoiser (its temporal
// resolve's 4 to 31 frames of history, its PCG spatial blur) runs before RR's, and the two
// denoise twice: smears and boiling blotches. Opt-in, off by default: unset, native 4K TAA and
// every program's translation stay exactly as they are.

/// CS_TemporalResolve2_Opaque_FrameStatistics ([`RT_OPAQUE`]'s first).
pub const RT_OPAQUE_TEMPORAL_RESOLVE: u64 = RT_OPAQUE[0];
/// SpatialFilter_Std ([`RT_OPAQUE`]'s second).
pub const RT_OPAQUE_SPATIAL_FILTER_STD: u64 = RT_OPAQUE[1];
/// SpatialFilter ([`RT_OPAQUE`]'s third).
pub const RT_OPAQUE_SPATIAL_FILTER: u64 = RT_OPAQUE[2];

/// [`rules_for`] tag of the RR blend's capped temporal resolve.
const RR_TEMPORAL_TAG: u64 = u64::from_le_bytes(*b"rr_tempo");
/// [`rules_for`] tag of [`Lowering::lds_title_bounds`].
const LDS_TITLE_BOUNDS_TAG: u64 = u64::from_le_bytes(*b"lds_titl");

/// `LARP_RR_RT_BLEND`:
/// - `0`, `raw` or `bypass`: `Some(0.0)`, the current frame alone (and the spatial filters
///   bypassed);
/// - a number from 0 to below 0.999 (`0.5`, `0.75`): `Some(cap)`, the history weight at most
///   that (clamped to 0.99);
/// - unset, empty, `off`, `1` or anything else: `None`, the title's denoiser as it is.
pub fn parse_rr_rt_blend(value: Option<&str>) -> Option<f32> {
    let raw = value?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("off") {
        return None;
    }
    if raw.eq_ignore_ascii_case("raw") || raw.eq_ignore_ascii_case("bypass") {
        return Some(0.0);
    }
    raw.parse::<f32>().ok().filter(|c| c.is_finite() && *c < 0.999).map(|c| c.clamp(0.0, 0.99))
}

/// Whether DLSS Ray Reconstruction is on for this process, set once by the host
/// ([`latch_rr_shader_gate`]) before the first translation.
struct RrShaderGate(std::sync::OnceLock<bool>);

impl RrShaderGate {
    const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }

    fn latch(&self, active: bool) -> bool {
        *self.0.get_or_init(|| active)
    }

    fn get(&self) -> bool {
        self.0.get().copied().unwrap_or(false)
    }
}

static RR_SHADER_GATE: RrShaderGate = RrShaderGate::new();

/// Records, once, whether DLSS Ray Reconstruction is on (the host calls this before the first
/// translation); the value that holds from then on comes back. Without it no translation
/// takes `LARP_RR_RT_BLEND`.
pub fn latch_rr_shader_gate(active: bool) -> bool {
    RR_SHADER_GATE.latch(active)
}

/// Whether Ray Reconstruction was latched on ([`latch_rr_shader_gate`]).
pub fn rr_shader_gate() -> bool {
    RR_SHADER_GATE.get()
}

fn rr_rt_blend_env() -> Option<f32> {
    static CAP: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| parse_rr_rt_blend(std::env::var("LARP_RR_RT_BLEND").ok().as_deref()))
}

/// The cap that applies: `LARP_RR_RT_BLEND`'s, only with Ray Reconstruction on.
pub fn rr_rt_blend_for(env_cap: Option<f32>, rr_on: bool) -> Option<f32> {
    if rr_on { env_cap } else { None }
}

fn rr_rt_blend() -> Option<f32> {
    rr_rt_blend_for(rr_rt_blend_env(), rr_shader_gate())
}

/// The history weight cap of program `h` (`lower::rr_blend_sites`): the temporal resolve's,
/// with `LARP_RT_OPAQUE` on.
pub(super) fn rt_temporal_blend_cap_of(h: u64) -> Option<f32> {
    rt_temporal_blend_cap_for(h, rr_rt_blend())
}

fn rt_temporal_blend_cap_for(h: u64, cap: Option<f32>) -> Option<f32> {
    (h == RT_OPAQUE_TEMPORAL_RESOLVE && rt_opaque_of(h)).then_some(cap).flatten()
}

/// Whether program `h` is a spatial filter to bypass (`LARP_RR_RT_BLEND=0`). Its rewrite
/// (the PCG blur's sample count taken as zero, larp-more-better's `bypass_rt_spatial_filter`)
/// works on the finished DXIL in the bitcode passes, which this port does not reach yet: no
/// translation reads it, and no cache key takes it ([`feed_rr_rt_blend`]) until one does.
#[allow(dead_code)] // the bitcode rewrite is not ported (`bitcode/opt.rs`)
pub(super) fn rt_spatial_filter_bypass_of(h: u64) -> bool {
    rt_spatial_filter_bypass_for(h, rr_rt_blend())
}

fn rt_spatial_filter_bypass_for(h: u64, cap: Option<f32>) -> bool {
    matches!(h, RT_OPAQUE_SPATIAL_FILTER_STD | RT_OPAQUE_SPATIAL_FILTER)
        && rt_opaque_of(h)
        && cap.is_some_and(|c| c <= 0.0)
}

/// The `shader-replace/` programs the host must skip for cap `cap`, so that the native
/// translation (which takes the cap) runs instead of a replacement made without it: the
/// temporal resolve for any cap. (The spatial filters join it once their bypass is ported,
/// [`rt_spatial_filter_bypass_of`]; until then their replacements are as good as their
/// translation.)
pub fn rr_rt_blend_excluded_hashes_for(cap: Option<f32>) -> &'static [&'static str] {
    match cap {
        Some(_) => &RT_OPAQUE_HEX[..1],
        None => &[],
    }
}

/// [`rr_rt_blend_excluded_hashes_for`] the current setting (`LARP_RR_RT_BLEND`, the RR gate).
pub fn rr_rt_blend_excluded_hashes() -> &'static [&'static str] {
    rr_rt_blend_excluded_hashes_for(rr_rt_blend())
}

const fn hex16(h: u64) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut i = 0;
    while i < 16 {
        let nibble = ((h >> (60 - 4 * i)) & 0xf) as u8;
        out[i] = if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 };
        i += 1;
    }
    out
}

const fn ascii(bytes: &'static [u8; 16]) -> &'static str {
    match core::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => panic!("hex digits are ascii"),
    }
}

static RT_OPAQUE_HEX_BYTES: [[u8; 16]; 3] = [hex16(RT_OPAQUE[0]), hex16(RT_OPAQUE[1]), hex16(RT_OPAQUE[2])];
static RT_OPAQUE_HEX: [&str; 3] = [
    ascii(&RT_OPAQUE_HEX_BYTES[0]),
    ascii(&RT_OPAQUE_HEX_BYTES[1]),
    ascii(&RT_OPAQUE_HEX_BYTES[2]),
];

/// The RR blend's part of program `h`'s [`rules_for`]: only what its translation takes.
fn feed_rr_rt_blend(h: u64, cap: Option<f32>, f: &mut Feed) -> bool {
    match rt_temporal_blend_cap_for(h, cap) {
        Some(c) => {
            f.u64(RR_TEMPORAL_TAG);
            f.u32(c.to_bits());
            true
        }
        None => false,
    }
}

/// A switch that is on unless its value is `0`, `off` or `false` (any case, trimmed).
fn switch_on(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
}

/// Programs whose raw buffer loads in lanes outside EXEC stay inside their views
/// (larp-more-better v0.6.3, GPL-3.0-or-later, `IDLE_RAW_LOADS`, `lower::with_idle_raw_loads`
/// there). Data and lookup only: this lowering has no such hook yet, so nothing reads it and no
/// cache key takes it.
const IDLE_RAW_LOADS: &[u64] = include!("by_hash/idle_raw_loads.rs");

/// Whether the program in `c` is one of [`IDLE_RAW_LOADS`].
#[allow(dead_code)] // the lowering hook is not ported (`lower.rs`)
pub(super) fn idle_raw_loads(c: &Container) -> bool {
    IDLE_RAW_LOADS.contains(&hash(c))
}

/// Programs of one console wave per group whose waterfall loops read a lane of a value by each
/// lane's own index (larp-more-better v0.6.3, GPL-3.0-or-later, `SNAPSHOT_LANE_READS`,
/// `lower::snapshot_reads` there). Data and lookup only: this lowering has no such hook yet, so
/// nothing reads it and no cache key takes it.
const SNAPSHOT_LANE_READS: &[u64] = include!("by_hash/snapshot_lane_reads.rs");

/// Whether the program in `c` is one of [`SNAPSHOT_LANE_READS`].
#[allow(dead_code)] // the lowering hook is not ported (`lower.rs`)
pub(super) fn snapshot_lane_reads(c: &Container) -> bool {
    SNAPSHOT_LANE_READS.contains(&hash(c))
}

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The rule for the program in `c`, if it has one.
pub(super) fn rule(c: &Container) -> Option<Rule> {
    rule_of(hash(c))
}

fn rule_of(h: u64) -> Option<Rule> {
    rule_with_tune(h, tune_for(h))
}

fn rule_with_tune(h: u64, tune: Option<tune_table::ShaderTuneVec>) -> Option<Rule> {
    // Tequila's paired and guarded shadow routes take priority over LMB's
    // Blackwell wave default for CascadesAlphaCB.
    if let Some(mode) = tune.and_then(|t| t.wave_mode)
        && !matches!(h, CASCADES_ALPHA_CB | CASCADES_CB | RT_LOCAL_SHADOW_CLASSIFIER | SHADOW_RENDER_TILED_CASCADES)
        && !TILED_SHADOW_PAIRS.contains(&h)
    {
        return mode.to_rule();
    }
    rule_with(h, crate::paired_shadows(), tiled_shadows_stripped(), hair_shadows())
}

/// [`rule_of`] under the given `LARP_PAIRED_SHADOWS`, `LARP_TILED_SHADOWS` and
/// `LARP_HAIR_SHADOWS`.
fn rule_with(h: u64, paired: bool, stripped: bool, hair: HairShadows) -> Option<Rule> {
    if matches!(h, CASCADES_ALPHA_CB | CASCADES_CB | RT_LOCAL_SHADOW_CLASSIFIER) && !paired {
        return (h == RT_LOCAL_SHADOW_CLASSIFIER).then_some(Rule::WaveWide);
    }
    if HAIR_SHADOWS.contains(&h) {
        match hair {
            HairShadows::Pairs => return Some(Rule::LanePairs),
            HairShadows::Stripped | HairShadows::Guarded => return None,
            HairShadows::Default => {}
        }
    }
    if stripped && (h == SHADOW_RENDER_TILED_CASCADES || TILED_SHADOW_PAIRS.contains(&h)) {
        return None;
    }
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

// CS_TemporalResolve2_Water. Adapted from TibixDev, iceboerg00/larp-amd #720
// (d13781ef). The two five-tap fallback searches omit the depth-guided
// taps' ray-ID check. These are byte offsets in this exact program.
const WATER_RESOLVE: u64 = 0x9a33_a94e_2820_9a2f;
const WATER_FALLBACK_LOADS: &[usize] = &[
    0x12244, 0x12294, 0x122d0, 0x12314, 0x1236c,
    0x1246c, 0x124bc, 0x124f8, 0x1253c, 0x12594,
];
// (root table slot, dword in the table), as returned by Lower::table_place.
const WATER_RADIANCE: (u8, u32) = (1, 13 * 8);
const WATER_RAY_ID: (u8, u32) = (1, 6 * 8);
// The center and all 85 guided neighbors mask bit 29 before accepting
// radiance (first v_and_b32 at 0x5f8). The no-ray sentinel also sets it.
pub(super) const WATER_REJECT_BIT: u32 = 1 << 29;

pub(super) fn water_ray_load(hash: u64, place: Option<(u8, u32)>) -> bool {
    hash == WATER_RESOLVE && place == Some(WATER_RAY_ID)
}

pub(super) fn water_fallback_load(hash: u64, offset: usize) -> bool {
    hash == WATER_RESOLVE && WATER_FALLBACK_LOADS.contains(&offset)
}

/// Reuse the ray ID only if the same table already supplies its texture SRV.
pub(super) fn water_ray_view(
    radiance: Option<(u8, u32)>,
    user_data: u8,
    used: &[crate::UsedResource],
) -> Option<(u8, u32)> {
    (radiance == Some(WATER_RADIANCE)
        && used.iter().any(|u| {
            u.root == crate::RootType::Table
                && u.kind == crate::ResourceType::Srv
                && u.user_data == user_data
                && (u.slot, u.table_offset_dwords) == WATER_RAY_ID
                && u.dwords == 8
        }))
    .then_some(WATER_RAY_ID)
}

fn feed_water_fallback(f: &mut Feed, hash: u64) -> bool {
    if hash != WATER_RESOLVE {
        return false;
    }
    f.u64(11);
    f.u32(WATER_REJECT_BIT);
    for (slot, dword) in [WATER_RADIANCE, WATER_RAY_ID] {
        f.u8(slot);
        f.u32(dword);
    }
    f.list(WATER_FALLBACK_LOADS, |f, &offset| f.usize(offset));
    true
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

/// [`rules_for`]'s tag of a program that leaves the cautious stall guard out ([`loops_open_of`]):
/// a number of its own, apart from every other tag and sub-tag of the digest.
const LOOPS_OPEN_TAG: u64 = 0x6c6f_6f70_735f_6f70;

/// The rules by hash that apply to the program in `container`, as one digest of their values
/// (not of their source text, so that a comment or the order of a table's entries changes
/// nothing): what each lookup above gives for it, the same lookups [`super::translate`]
/// consults, and the [`super::sites`] entry ([`super::sites::feed`]), each in a canonical
/// encoding behind a tag of its own; [`NO_RULES`] when none applies. The shader cache keys
/// each translation on it (`larp-gpu` `shader_cache`), and the tables' data files
/// (`by_hash/`, `sites/`) are not among the translator's sources ([`crate::sources`]): an
/// entry edited, added or removed changes the key of the programs it applies to and of no
/// other. What an entry's fields mean is this file's and the lowering's code, which are.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let h = hash(&c);
    rules_for_tune(&c, h, tune_for(h))
}

fn rules_for_tune(c: &Container, h: u64, tune: Option<tune_table::ShaderTuneVec>) -> [u8; 32] {
    let mut f = Feed(blake3::Hasher::new());
    // Hash the stored code once for both the replacements and their LDS allocation.
    let mut any = super::translated_program(c)
        .is_ok_and(|p| feed_code(&mut f, p.code.len(), code_key(&p.code)));
    // [`TABLE`], by the code's key
    let r = rules(c);
    if r != Rules::default() {
        let Rules { swizzle_exec, unread } = r;
        f.u64(2);
        f.bool(swizzle_exec);
        f.list(unread, |f, u| {
            let Unread { join, from, regs } = u;
            f.usize(*join);
            f.usize(*from);
            f.list(regs, |f, &r| f.reg(r));
        });
        any = true;
    }
    // [`WHOLE`]
    if let Some(rule) = rule_with_tune(h, tune) {
        f.u64(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists
    let l = lowering_of(h);
    if l != Lowering::default() {
        let Lowering {
            alike, halves, batch, counted, chosen_samplers, own_barriers, ordered_views, exchanged_adds,
            bounded_scalar_reads, local_wave_body, uint_buffer, rounded_points, submerged_volume_columns,
            lds_title_bounds,
        } = l;
        f.u64(4);
        for on in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(on);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        if let Some((user_data, dword)) = uint_buffer {
            f.u64(8);
            f.u64(u64::from(user_data));
            f.u32(dword);
        }
        // Only when on, so that the digest of every program the list does not name stays
        // as it was.
        if rounded_points {
            f.u64(13);
        }
        if submerged_volume_columns {
            f.u64(14);
        }
        if bounded_scalar_reads {
            f.u64(9);
        }
        if let Some((from, to)) = local_wave_body {
            f.u64(11);
            f.usize(from);
            f.usize(to);
        }
        if lds_title_bounds {
            f.u64(LDS_TITLE_BOUNDS_TAG);
        }
        any = true;
    }
    any |= feed_rr_rt_blend(h, rr_rt_blend(), &mut f);
    if idle_lds_reads_of(h) {
        f.u64(5);
        any = true;
    }
    if stripped_gone_of(h) {
        f.u64(6);
        any = true;
    }
    // [`LOOPS_OPEN`] as `LARP_TILED_SHADOWS_OPEN` / `LARP_HAIR_SHADOWS` leave it (a program that
    // keeps the cautious guard feeds nothing)
    if loops_open_of(h) {
        f.u64(LOOPS_OPEN_TAG);
        any = true;
    }
    any |= feed_water_fallback(&mut f, h);
    // (tag 7)
    any |= super::sites::feed(h, &mut f);
    // (tag 12) per-shader optimization profile (`PROFILES` / `LARP_SHADER_PROFILES`)
    let prof = opt_profile_of(h);
    if prof != OptProfile::Auto {
        f.u64(12);
        f.u64(prof.tag());
        any = true;
    }
    if let Some(tv) = tune {
        tv.feed(&mut f);
        any = true;
    }
    if any { *f.0.finalize().as_bytes() } else { NO_RULES }
}

fn feed_code(f: &mut Feed, len: usize, fnv: u64) -> bool {
    let mut any = feed_replacements(f, code_rules_for(len, fnv));
    // [`LDS_BYTES`], by the same code
    if let Some(bytes) = lds_rule(len, fnv) {
        f.u64(10);
        f.u32(bytes);
        any = true;
    }
    any
}

fn feed_replacements(f: &mut Feed, rules: impl Iterator<Item = &'static Code>) -> bool {
    let mut any = false;
    for rule in rules {
        let Code { len, fnv, from, to, words, every_host } = rule;
        f.u64(1);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*from);
        f.usize(*to);
        f.list(words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    any
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }
}

#[cfg(test)]
mod reflection_tests;

#[cfg(test)]
mod sun_tile_tests;

#[cfg(test)]
mod wave32_patch_tests {
    use super::*;

    #[test]
    fn mesh_glass_and_cascade_patches_fit_and_decode() {
        for (len, fnv) in [
            (32576, 0x54cd_7ebf_a450_65d9),
            (22080, 0xa18d_c6bb_2ddb_3ff6),
            (10752, 0x760e_080e_e1ab_c87d),
            (3392, 0x67b3_087a_e493_748b),
            (25920, 0x0ec8_5304_869e_2e06),
            (85120, 0xdf3a_5dc8_4c08_1844),
            (71424, 0xd4ad_cd05_ee09_9342),
        ] {
            let mut end = 0;
            let mut rules: Vec<_> = CODE.iter().filter(|r| (r.len, r.fnv) == (len, fnv)).collect();
            assert!(!rules.is_empty());
            rules.sort_by_key(|r| r.from);
            for r in rules {
                assert!(!r.every_host);
                assert_eq!((r.from % 4, r.to % 4), (0, 0));
                assert!(end <= r.from && r.from < r.to && r.to <= len);
                assert!(4 * r.words.len() <= r.to - r.from);
                let bytes: Vec<_> = r.words.iter().copied().chain([0xbf81_0000])
                    .flat_map(u32::to_le_bytes).collect();
                let decoded = crate::gfx10::decode(&bytes).unwrap();
                assert_eq!(decoded.last().unwrap().text(true), "s_endpgm");
                end = r.to;
            }
        }
    }

    #[test]
    fn mesh_allocation_rejects_either_invalid_count() {
        let counts = || (0u32..=129).chain([0x8000_0000, u32::MAX]);
        for v in counts() {
            for p in counts() {
                let reject = (v.wrapping_sub(1) | p.wrapping_sub(1)) > 127;
                assert_eq!(reject, v == 0 || v > 128 || p == 0 || p > 128);
            }
        }
    }
}

#[cfg(test)]
mod water_fallback_tests {
    use super::*;
    use crate::{ResourceType, RootType, UsedResource};

    #[test]
    fn only_two_five_tap_searches_are_guarded_and_keyed() {
        let mut expected = Feed(blake3::Hasher::new());
        expected.u64(11);
        expected.u32(0x2000_0000);
        for dword in [104, 48] {
            expected.u8(1);
            expected.u32(dword);
        }
        expected.usize(10);
        for base in [0x12244, 0x1246c] {
            for delta in [0, 0x50, 0x8c, 0xd0, 0x128] {
                let offset = base + delta;
                assert!(water_fallback_load(0x9a33_a94e_2820_9a2f, offset));
                assert!(!water_fallback_load(WATER_RESOLVE ^ 1, offset));
                expected.usize(offset);
            }
        }
        assert!(!water_fallback_load(WATER_RESOLVE, 0x112bc)); // depth-guided tap
        assert!(!water_fallback_load(WATER_RESOLVE, 0x127b8)); // history input
        let mut actual = Feed(blake3::Hasher::new());
        assert!(!feed_water_fallback(&mut actual, WATER_RESOLVE ^ 1));
        assert!(feed_water_fallback(&mut actual, WATER_RESOLVE));
        assert_eq!(actual.0.finalize(), expected.0.finalize());
    }

    #[test]
    fn ray_id_requires_the_matching_table_and_texture_view() {
        let id = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 48,
            lower_bound: 6,
            stride: 0,
            dwords: 8,
            user_data: 4,
            slot: 1,
        };
        let color = Some((1, 104));
        assert!(water_ray_load(WATER_RESOLVE, Some((1, 48))));
        assert!(!water_ray_load(WATER_RESOLVE ^ 1, Some((1, 48))));
        for wrong in [None, Some((2, 48)), Some((1, 40)), color] {
            assert!(!water_ray_load(WATER_RESOLVE, wrong));
        }
        assert_eq!(water_ray_view(color, 4, &[id]), Some((1, 48)));
        for wrong in [None, Some((2, 104)), Some((1, 96))] {
            assert_eq!(water_ray_view(wrong, 4, &[id]), None);
        }
        assert_eq!(water_ray_view(color, 4, &[]), None);
        for wrong in [
            UsedResource { slot: 2, ..id },
            UsedResource { user_data: 5, ..id },
            UsedResource { table_offset_dwords: 56, ..id },
            UsedResource { root: RootType::Descriptor, ..id },
            UsedResource { kind: ResourceType::Uav, ..id },
            UsedResource { dwords: 4, ..id },
        ] {
            assert_eq!(water_ray_view(color, 4, &[wrong]), None);
        }
    }
}

#[cfg(test)]
mod loops_open_tests {
    use super::*;

    /// The nine tiled shadow programs that leave the cautious stall guard out.
    const SHADOWS: [u64; 9] = [
        0xd7db57731ada919b,
        0xb4b0427232707598,
        0xabd7a22106898c66,
        0xf133e35efed2a48a,
        0x20b78ee12ecdb57d,
        0xce79e9eba7ae0348,
        0xfa0bd10a35bfef3c,
        0x922e1d0ee1e19a85,
        0xbe6ce5d849d51127,
    ];

    /// CS_TV_Tiled, the water program the cautious guard was written for.
    const WATER: u64 = 0x5dc3b25986622949;

    #[test]
    fn the_table_holds_the_ten_shadow_programs_and_nothing_else() {
        let mut table = LOOPS_OPEN.to_vec();
        table.sort_unstable();
        let mut shadows = SHADOWS.to_vec();
        shadows.push(SHADOW_RENDER_TILED_CASCADES);
        shadows.sort_unstable();
        assert_eq!(table, shadows);
    }

    #[test]
    fn by_default_the_nine_shadow_programs_open_their_loops() {
        let open = |h| loops_open_with(h, LoopsOpen::Default, HairShadows::Default);
        for h in SHADOWS {
            assert!(open(h), "{h:#018x}");
        }
        assert!(!open(SHADOW_RENDER_TILED_CASCADES));
        assert!(!open(WATER));
    }

    #[test]
    fn the_switch_closes_every_loop_or_opens_all_ten() {
        for h in LOOPS_OPEN.iter().copied().chain([WATER]) {
            assert!(!loops_open_with(h, LoopsOpen::Closed, HairShadows::Default), "{h:#018x}");
            assert_eq!(
                loops_open_with(h, LoopsOpen::All, HairShadows::Default),
                h != WATER,
                "{h:#018x}"
            );
        }
        assert_eq!(loops_open_mode_for(None), LoopsOpen::Default);
        assert_eq!(loops_open_mode_for(Some("2")), LoopsOpen::Default);
        for v in ["0", " off ", "FALSE"] {
            assert_eq!(loops_open_mode_for(Some(v)), LoopsOpen::Closed, "{v}");
        }
        for v in ["1", "On", " true"] {
            assert_eq!(loops_open_mode_for(Some(v)), LoopsOpen::All, "{v}");
        }
    }

    #[test]
    fn guarded_hair_shadows_keep_the_whole_guard() {
        for mode in [LoopsOpen::Default, LoopsOpen::All] {
            for &h in HAIR_SHADOWS {
                let listed = loops_open_with(h, mode, HairShadows::Default);
                assert!(!loops_open_with(h, mode, HairShadows::Guarded), "{h:#018x}");
                assert_eq!(loops_open_with(h, mode, HairShadows::Stripped), listed, "{h:#018x}");
            }
            // (the others go as the switch says)
            let cascades = 0xd7db57731ada919b;
            assert!(loops_open_with(cascades, mode, HairShadows::Guarded));
        }
    }

    #[test]
    fn every_shadow_program_is_also_stripped_gone() {
        // The table only narrows STRIPPED_GONE: a program outside it never reaches the guard.
        for &h in LOOPS_OPEN {
            assert!(stripped_gone_of(h), "{h:#018x}");
        }
    }

    #[test]
    fn the_water_program_keeps_the_cautious_guard() {
        // It is stripped like the shadows, so only this table keeps the guard on for it.
        assert!(stripped_gone_of(WATER));
        assert!(!LOOPS_OPEN.contains(&WATER));
    }

    #[test]
    fn rounded_point_samples_and_volume_columns_are_hash_specific() {
        let atlas = 0x52a8_6f2c_41d1_882b;
        assert!(lowering_of(atlas).rounded_points);
        assert!(!lowering_of(atlas ^ 1).rounded_points);
        assert!(lowering_of(SUBMERGED_VOLUME_COLUMNS).submerged_volume_columns);
        assert!(!lowering_of(SUBMERGED_VOLUME_COLUMNS ^ 1).submerged_volume_columns);
        assert_eq!(rule_of(SUBMERGED_VOLUME_COLUMNS), Some(Rule::WaveWideMade));
        assert_eq!(rule_of(0xe75ab410050ae3e0), Some(Rule::LanePairs));
        for hash in [0xc9da71da40af2e28, 0xdf3cf10a274e26ca] {
            assert_eq!(rule_of(hash), Some(Rule::WaveWideMade));
        }
    }

    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 22] = [
            ("TILED_SHADOW_PAIRS", TILED_SHADOW_PAIRS.to_vec()),
            ("HAIR_SHADOWS", HAIR_SHADOWS.to_vec()),
            ("RT_OPAQUE", RT_OPAQUE.to_vec()),
            ("IDLE_RAW_LOADS", IDLE_RAW_LOADS.to_vec()),
            ("SNAPSHOT_LANE_READS", SNAPSHOT_LANE_READS.to_vec()),
            ("CLASSIFIER_FLAGS", CLASSIFIER_FLAGS.to_vec()),
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("PROFILES", PROFILES.iter().map(|e| e.0).collect()),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("ROUNDED_POINT_SAMPLES", ROUNDED_POINT_SAMPLES.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("BOUNDED_SCALAR_READS", BOUNDED_SCALAR_READS.to_vec()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
            ("LOOPS_OPEN", LOOPS_OPEN.to_vec()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    /// The decoration blur's two programs, and no other, read their table's SRV with bounds.
    #[test]
    fn bounded_scalar_reads_name_the_decoration_blur_only() {
        for h in [0xfd67_a8f1_ed9d_bd52, 0x99c7_7b68_6a2d_332c] {
            let on = Lowering { bounded_scalar_reads: true, ..Lowering::default() };
            assert_eq!(lowering_of(h), on, "{h:016x}");
        }
        assert!(!lowering_of(0xfd67_a8f1_ed9d_bd53).bounded_scalar_reads);
        assert_eq!(BOUNDED_SCALAR_READS.len(), 2);
    }
}

#[cfg(test)]
mod tiled_shadow_tests {
    use super::stripped_gone_of;

    #[test]
    fn tiled_shadows_keep_distinct_routes_and_guarded_fallbacks() {
        let paired = [
            0xab5455fc6abb804f, 0x31d703207b51549a, 0x1d44a723bdebbf27,
            0x65de113e23fa4fdd, 0x466ec41d3f9d24c0, 0x56f3bf2d9388e5a7,
            0x240cb516c1af0bc3, 0xb4b0427232707598, 0xabd7a22106898c66,
            0xd7db57731ada919b, 0x804b342cb4b9d1e9, // existing MiscCB route
            0x922e1d0ee1e19a85, 0xbe6ce5d849d51127, // two #432 routes, paired by default
        ];
        for h in paired {
            assert_eq!(super::rule_of(h), Some(super::Rule::LanePairs), "{h:016x}");
            assert!(stripped_gone_of(h), "missing guarded fallback: {h:016x}");
        }
        assert_eq!(
            super::rule_of(0x2620_6188_6907_2a85),
            Some(super::Rule::LanePairs),
            "constant-cost RT local shadow classifier paired by default"
        );
        // The four other #432 routes, plus the translated fallback for plain Cascades.
        for h in [0xf133e35efed2a48a, 0x20b78ee12ecdb57d, 0xce79e9eba7ae0348,
                  0xfa0bd10a35bfef3c, 0x191ecaed66eea3b1] {
            assert_eq!(super::rule_of(h), None, "{h:016x}");
            assert!(stripped_gone_of(h), "missing guarded form: {h:016x}");
        }
    }

    #[test]
    fn the_default_switches_keep_the_routes_of_whole() {
        use super::{HairShadows, WHOLE, rule_with};
        let whole = |h: u64| WHOLE.iter().find(|e| e.0 == h).map(|e| e.1);
        for &h in super::TILED_SHADOW_PAIRS {
            assert_eq!(whole(h), Some(super::Rule::LanePairs), "{h:016x}");
            assert_eq!(rule_with(h, true, false, HairShadows::Default), whole(h), "{h:016x}");
            assert_eq!(rule_with(h, true, false, HairShadows::Pairs), whole(h), "{h:016x}");
            assert!(stripped_gone_of(h), "{h:016x}");
        }
        assert_eq!(rule_with(super::SHADOW_RENDER_TILED_CASCADES, true, false, HairShadows::Default), None);
        assert!(super::HAIR_SHADOWS.iter().all(|h| super::TILED_SHADOW_PAIRS.contains(h)));
        assert_eq!(super::TILED_SHADOW_PAIRS.len(), 11);
        assert_eq!(super::CASCADES_ALPHA_CB, 0x922e1d0ee1e19a85);
    }

    #[test]
    fn stripped_tiled_shadows_take_the_twelve_to_their_stripped_forms() {
        use super::{HairShadows, rule_with, tiled_shadows_stripped_for};
        for &h in super::TILED_SHADOW_PAIRS.iter().chain(&[super::SHADOW_RENDER_TILED_CASCADES]) {
            assert_eq!(rule_with(h, true, true, HairShadows::Default), None, "{h:016x}");
            assert!(stripped_gone_of(h), "{h:016x}");
        }
        // (the sun's paired routes stay with LARP_PAIRED_SHADOWS, the rest of WHOLE as it is)
        for h in [super::CASCADES_ALPHA_CB, super::CASCADES_CB, super::RT_LOCAL_SHADOW_CLASSIFIER] {
            assert_eq!(rule_with(h, true, true, HairShadows::Default), Some(super::Rule::LanePairs));
        }
        assert_eq!(rule_with(super::RT_LOCAL_SHADOW_CLASSIFIER, false, true, HairShadows::Default), Some(super::Rule::WaveWide));
        assert_eq!(rule_with(super::CASCADES_CB, false, false, HairShadows::Default), None);
        assert_eq!(rule_with(0xe75ab410050ae3e0, true, true, HairShadows::Default), Some(super::Rule::LanePairs));
        for (v, on) in [(None, false), (Some("default"), false), (Some("pairs"), false), (Some(" Stripped "), true)] {
            assert_eq!(tiled_shadows_stripped_for(v), on, "{v:?}");
        }
    }

    #[test]
    fn hair_shadows_steer_the_four_hair_programs_alone() {
        use super::{HAIR_SHADOWS, HairShadows, rule_with, hair_shadows_for};
        for &h in HAIR_SHADOWS {
            for stripped in [false, true] {
                assert_eq!(rule_with(h, true, stripped, HairShadows::Pairs), Some(super::Rule::LanePairs));
                assert_eq!(rule_with(h, true, stripped, HairShadows::Stripped), None);
                assert_eq!(rule_with(h, true, stripped, HairShadows::Guarded), None);
            }
            assert_eq!(rule_with(h, true, true, HairShadows::Default), None);
        }
        let misc = 0x65de113e23fa4fdd;
        assert_eq!(rule_with(misc, true, false, HairShadows::Stripped), Some(super::Rule::LanePairs));
        assert_eq!(hair_shadows_for(None), HairShadows::Default);
        assert_eq!(hair_shadows_for(Some("other")), HairShadows::Default);
        assert_eq!(hair_shadows_for(Some(" STRIPPED")), HairShadows::Stripped);
        assert_eq!(hair_shadows_for(Some("guarded")), HairShadows::Guarded);
        assert_eq!(hair_shadows_for(Some("Pairs ")), HairShadows::Pairs);
    }

    #[test]
    fn rt_opaque_is_on_unless_switched_off() {
        assert!(super::switch_on(None));
        assert!(super::switch_on(Some("1")));
        assert!(super::switch_on(Some("on")));
        for v in ["0", "off", " FALSE "] {
            assert!(!super::switch_on(Some(v)), "{v}");
        }
        assert_eq!(
            super::RT_OPAQUE,
            [0x71883e40620a567a, 0x63381c3250b287fa, 0xff6fdf23ce0b9048]
        );
    }

    #[test]
    fn parses_profile_specs() {
        use super::{OptProfile, parse_profile_spec};
        let spec = "# comment\n922e1d0ee1e19a85=BalancedSinkRemat\n0xbba90b2f00000001 = agg, *=Standard\n";
        let parsed = parse_profile_spec(spec);
        assert_eq!(
            parsed.map.get(&0x922e1d0ee1e19a85),
            Some(&OptProfile::BalancedSinkRemat)
        );
        assert_eq!(
            parsed.map.get(&0xbba90b2f00000001),
            Some(&OptProfile::Aggressive)
        );
        assert_eq!(parsed.wildcard, Some(OptProfile::Standard));
    }
}

// Whiskey f0df676 (GPL-3.0): see SUN_TILE_PACK.
#[cfg(test)]
mod sun_tile_pack_words {
    use super::SUN_TILE_PACK;

    #[test]
    fn packed_tile_writes_are_single_word_scalar_edits() {
        let mut bytes = Vec::new();
        for (patch, offset) in SUN_TILE_PACK.iter().zip([0x1330, 0x1354]) {
            assert_eq!((patch.len, patch.fnv), (7424, 0x7c6d_ae8c_1b0c_607b));
            assert_eq!((patch.from, patch.to, patch.words.len()), (offset, offset + 4, 1));
            bytes.extend(patch.words[0].to_le_bytes());
        }
        bytes.extend(0xbf81_0000u32.to_le_bytes());
        let ins = crate::gfx10::decode(&bytes).unwrap();
        assert_eq!(ins[0].name(), Some("s_and_b32"));
        assert_eq!(ins[1].name(), Some("s_lshl4_add_u32"));
        assert_eq!(ins[2].name(), Some("s_endpgm"));
    }

    #[test]
    fn material_bits_cannot_set_unrelated_shadow_flags() {
        let [mask, pack] = SUN_TILE_PACK else { panic!("expected two edits") };
        // SOP2 destination and two scalar source encodings.
        let regs = |w: u32| ((w >> 16) & 127, w & 255, (w >> 8) & 255);
        let (dst, src, literal) = regs(mask.words[0]);
        let (out, high, low) = regs(pack.words[0]);
        assert_eq!((dst, src, literal), (9, 20, 128 + 15));
        assert_eq!((out, high, low), (46, dst, 8));
        for any in 0..=255u32 {
            for all in 0..=15 {
                let packed = ((any & (literal - 128)) << 4) + all;
                assert_eq!(packed.min(255), ((any << 4) | all) & 255);
                assert_eq!(packed & 2, all & 2);
            }
        }
    }
}

#[cfg(test)]
mod local_wave_body_tests {
    use super::*;

    /// The three `CS_GenerateShadowMasks*` `WaveWide` programs keep their shadow-sampling body
    /// wave-local on Wave32 while preserving full 64-lane `WaveWide` epilogues (PR #1850).
    #[test]
    fn local_wave_body_names_the_three_shadow_mask_programs_only() {
        let expected = [
            (0x0a5ecfee6b79e13b, 0x1138, 0x7040),
            (0xbc76_c37f_9fa3_672b, 0x1108, 0x7010),
            (0x12b0_005a_30bc_18a9, 0x12a0, 0x6fb0),
        ];
        assert_eq!(LOCAL_WAVE_BODY.len(), expected.len());
        for (h, from, to) in expected {
            assert!(from < to && from % 4 == 0 && to % 4 == 0, "{h:016x}");
            assert_eq!(rule_of(h), Some(Rule::WaveWide), "{h:016x}");
            assert_eq!(lowering_of(h).local_wave_body, Some((from, to)), "{h:016x}");
        }
        assert_eq!(lowering_of(0x0a5ecfee6b79e13c).local_wave_body, None);
    }
}

// Ported from larp-more-better v0.6.3 (GPL-3.0-or-later): the native fix of the four tiled
// shadow classifiers in [`CODE`].
#[cfg(test)]
mod shadow_classifier_tests {
    use super::*;

    struct Classifier {
        hash: u64,
        len: usize,
        fnv: u64,
        endpgm: usize,
        wave_end: usize,
        clear_done: usize,
        sums_skip: usize,
        counts: bool,
    }

    const CLASSIFIERS: [Classifier; 4] = [
        Classifier {
            hash: 0xeae3498e6553afa8,
            len: 4864,
            fnv: 0x42c4_d6d2_d42c_eca5,
            endpgm: 0x1240,
            wave_end: 0x138,
            clear_done: 0xf30,
            sums_skip: 0x1240,
            counts: true,
        },
        Classifier {
            hash: 0x67353810417f6c19,
            len: 4800,
            fnv: 0xf674_d57a_15df_1e2c,
            endpgm: 0x1230,
            wave_end: 0x138,
            clear_done: 0xf20,
            sums_skip: 0x1230,
            counts: true,
        },
        Classifier {
            hash: 0xb8f3f7979d6bbc50,
            len: 4544,
            fnv: 0xd906_e19b_df67_973c,
            endpgm: 0x1110,
            wave_end: 0x134,
            clear_done: 0xf2c,
            sums_skip: 0x1054,
            counts: false,
        },
        Classifier {
            hash: 0x4e9b58cc637d9272,
            len: 4544,
            fnv: 0x4fdb_e2f0_c8d3_ea21,
            endpgm: 0x1100,
            wave_end: 0x134,
            clear_done: 0xf1c,
            sums_skip: 0x1044,
            counts: false,
        },
    ];

    /// The classifier's patched stretches over a program of `s_nop`s that ends where the
    /// title's does, as text.
    fn patched_text(c: &Classifier) -> Vec<(usize, String)> {
        let mut code: Vec<u8> = std::iter::repeat_n(S_NOP.to_le_bytes(), c.len / 4).flatten().collect();
        code[c.endpgm..c.endpgm + 4].copy_from_slice(&0xBF81_0000u32.to_le_bytes());
        let rules: Vec<&Code> = CODE.iter().filter(|r| r.len == c.len && r.fnv == c.fnv).collect();
        assert!(!rules.is_empty(), "{:016x}", c.hash);
        for rule in rules {
            assert!(rule.every_host, "{:016x}", c.hash);
            assert!(rule.to <= c.endpgm && 4 * rule.words.len() <= rule.to - rule.from);
            let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
            for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
                code[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        crate::gfx10::decode(&code).unwrap().iter().map(|i| (i.offset, i.text(true))).collect()
    }

    fn has_run(text: &[(usize, String)], run: &[&str]) -> bool {
        text.windows(run.len()).any(|w| w.iter().zip(run).all(|((_, t), want)| t == want))
    }

    #[test]
    fn shadow_classifiers_read_tile_flags_through_u32_views_when_asked() {
        for c in &CLASSIFIERS {
            assert_eq!(classifier_flags(c.hash, true), Some((4, 480)), "{:016x}", c.hash);
            assert_eq!(classifier_flags(c.hash, false), None, "{:016x}", c.hash);
        }
        assert_eq!(classifier_flags(0x6d7fe7745ab9c6d8, true), None);
    }

    #[test]
    fn the_classifier_patches_keep_to_their_programs_and_do_not_overlap() {
        for c in &CLASSIFIERS {
            let rules: Vec<&Code> = CODE.iter().filter(|r| r.len == c.len && r.fnv == c.fnv).collect();
            let mut occupied = vec![false; c.len];
            for r in &rules {
                assert_eq!((r.from % 4, r.to % 4), (0, 0), "{:016x}", c.hash);
                // (`words`, then `s_nop` up to `to`: at most one word of padding here)
                let room = (r.to - r.from) / 4;
                assert!(r.words.len() <= room && room <= r.words.len() + 1, "{:016x} {:#x}", c.hash, r.from);
                assert!(!occupied[r.from..r.to].contains(&true), "{:016x} {:#x}", c.hash, r.from);
                occupied[r.from..r.to].fill(true);
            }
            // (no other program of the same length takes them)
            assert_eq!(code_rules_for(c.len, c.fnv ^ 1).count(), 0, "{:016x}", c.hash);
            assert_eq!(code_rules_for(c.len, c.fnv).count(), rules.len(), "{:016x}", c.hash);
        }
    }

    #[test]
    fn shadow_classifier_thread_zero_is_chosen_from_every_lane_and_dead_waves_stay() {
        for c in &CLASSIFIERS {
            let text = patched_text(c);
            let at = |o: usize| text.iter().find(|(off, _)| *off == o).map(|(_, t)| t.as_str());
            assert_eq!(at(c.wave_end), Some("s_nop 0x0000"), "{:016x}", c.hash);
            let clear = format!("s_cbranch_execz label_{:04X}", c.clear_done);
            let select = ["s_or_saveexec_b64 s[0:1], -1", "v_cmp_eq_u32 vcc, 0, v0", "s_mov_b64 exec, vcc", &clear];
            assert!(has_run(&text, &select), "{:016x}", c.hash);
            let sums = format!("s_cbranch_execz label_{:04X}", c.sums_skip);
            let saved = if c.counts { "s_mov_b64 s[0:1], exec" } else { "s_mov_b64 s[4:5], exec" };
            assert!(has_run(&text, &[saved, "s_mov_b64 exec, vcc", &sums]), "{:016x}", c.hash);
            let masks = text.iter().filter(|(_, t)| t.contains("_saveexec_b64")).count();
            assert_eq!(masks, 1, "{:016x}", c.hash);
        }
    }

    #[test]
    fn shadow_count_kernels_store_only_for_groups_with_a_live_lane() {
        const FLAG: u32 = 784;
        assert!((0..25u32).all(|c| (0..16u32).all(|w| c * 32 + w != FLAG)) && FLAG < 800);
        assert_eq!((64 + 3072, 96 + 3040), (FLAG * 4, FLAG * 4));
        for c in &CLASSIFIERS {
            let text = patched_text(c);
            let end = format!("s_cbranch_execz label_{:04X}", c.endpgm);
            let mark = text.iter().any(|(_, t)| t == "ds_write_b32 v4, v4 offset:3072")
                && text.iter().any(|(_, t)| t == "v_mov_b32 v4, 64");
            let gate = has_run(
                &text,
                &["ds_read_b32 v0, v1 offset:3040", "s_waitcnt lgkmcnt(0)", "v_cmpx_ne_u32 exec, 0, v0", &end],
            );
            assert_eq!((mark, gate), (c.counts, c.counts), "{:016x}", c.hash);
        }
    }

    #[test]
    fn the_classifiers_stay_on_their_lowering_lists() {
        for h in [0xeae3498e6553afa8, 0xb8f3f7979d6bbc50] {
            assert!(stripped_gone_of(h), "{h:016x}");
        }
        for h in [0xeae3498e6553afa8, 0x67353810417f6c19] {
            assert!(idle_lds_reads_of(h), "{h:016x}");
        }
    }
}

/// `LARP_RR_RT_BLEND` and the ray-tile sorts' LDS bounds (larp-more-better v0.6.3,
/// GPL-3.0-or-later).
#[cfg(test)]
mod wave5_tests {
    use super::*;

    #[test]
    fn rr_rt_blend_parses_raw_caps_and_off() {
        for off in [None, Some(""), Some("  "), Some("off"), Some("OFF"), Some("1"), Some("1.0"), Some("x"), Some("nan"), Some("inf")] {
            assert_eq!(parse_rr_rt_blend(off), None, "{off:?}");
        }
        for raw in ["0", "0.0", " raw ", "Bypass", "-3"] {
            assert_eq!(parse_rr_rt_blend(Some(raw)), Some(0.0), "{raw:?}");
        }
        assert_eq!(parse_rr_rt_blend(Some("0.5")), Some(0.5));
        assert_eq!(parse_rr_rt_blend(Some("0.75")), Some(0.75));
        assert_eq!(parse_rr_rt_blend(Some("0.995")), Some(0.99));
    }

    #[test]
    fn rr_rt_blend_needs_ray_reconstruction_and_applies_to_the_temporal_resolve_alone() {
        assert_eq!(rr_rt_blend_for(Some(0.5), false), None, "TAA: the title's denoiser as it is");
        assert_eq!(rr_rt_blend_for(Some(0.5), true), Some(0.5));
        assert_eq!(rr_rt_blend_for(None, true), None);
        assert_eq!(RT_OPAQUE_TEMPORAL_RESOLVE, 0x7188_3e40_620a_567a);
        assert_eq!(RT_OPAQUE_SPATIAL_FILTER_STD, 0x6338_1c32_50b2_87fa);
        assert_eq!(RT_OPAQUE_SPATIAL_FILTER, 0xff6f_df23_ce0b_9048);
        if rt_opaque_enabled() {
            assert_eq!(rt_temporal_blend_cap_for(RT_OPAQUE_TEMPORAL_RESOLVE, Some(0.25)), Some(0.25));
            assert!(rt_spatial_filter_bypass_for(RT_OPAQUE_SPATIAL_FILTER, Some(0.0)));
            assert!(rt_spatial_filter_bypass_for(RT_OPAQUE_SPATIAL_FILTER_STD, Some(0.0)));
        }
        assert_eq!(rt_temporal_blend_cap_for(RT_OPAQUE_TEMPORAL_RESOLVE, None), None);
        for h in [RT_OPAQUE_SPATIAL_FILTER, RT_OPAQUE_SPATIAL_FILTER_STD, SORT_RAY_TILES[0], 0] {
            assert_eq!(rt_temporal_blend_cap_for(h, Some(0.0)), None, "{h:016x}");
        }
        assert!(!rt_spatial_filter_bypass_for(RT_OPAQUE_SPATIAL_FILTER, Some(0.5)));
        assert!(!rt_spatial_filter_bypass_for(RT_OPAQUE_TEMPORAL_RESOLVE, Some(0.0)));
    }

    #[test]
    fn rr_rt_blend_excludes_the_temporal_resolves_replacement_only_when_set() {
        assert!(rr_rt_blend_excluded_hashes_for(None).is_empty());
        assert_eq!(rr_rt_blend_excluded_hashes_for(Some(0.5)), &["71883e40620a567a"]);
        assert_eq!(rr_rt_blend_excluded_hashes_for(Some(0.0)), &["71883e40620a567a"]);
        assert_eq!(RT_OPAQUE_HEX, ["71883e40620a567a", "63381c3250b287fa", "ff6fdf23ce0b9048"]);
    }

    fn digest(h: u64, cap: Option<f32>) -> Option<[u8; 32]> {
        let mut f = Feed(blake3::Hasher::new());
        feed_rr_rt_blend(h, cap, &mut f).then(|| *f.0.finalize().as_bytes())
    }

    #[test]
    fn rr_rt_blend_keys_only_the_temporal_resolve_and_each_cap_apart() {
        for h in [RT_OPAQUE_SPATIAL_FILTER, RT_OPAQUE_SPATIAL_FILTER_STD, SORT_RAY_TILES[1], 0x8bbc_bda6_008e_aa37] {
            for cap in [None, Some(0.0), Some(0.5)] {
                assert_eq!(digest(h, cap), None, "{h:016x} {cap:?}");
            }
        }
        assert_eq!(digest(RT_OPAQUE_TEMPORAL_RESOLVE, None), None, "unset: the key stays as it was");
        if rt_opaque_enabled() {
            let (raw, half) = (digest(RT_OPAQUE_TEMPORAL_RESOLVE, Some(0.0)), digest(RT_OPAQUE_TEMPORAL_RESOLVE, Some(0.5)));
            assert!(raw.is_some() && half.is_some());
            assert_ne!(raw, half);
        }
    }

    #[test]
    fn the_sorts_title_bounds_join_their_lowering_rules() {
        for h in SORT_RAY_TILES {
            let l = lowering_of(h);
            assert!(l.lds_title_bounds);
            assert_ne!(l, Lowering::default(), "fed into the sorts' rules_for");
        }
        assert_eq!(LDS_TITLE_BOUNDS_TAG, u64::from_le_bytes(*b"lds_titl"));
        assert_ne!(LDS_TITLE_BOUNDS_TAG, LOOPS_OPEN_TAG);
        assert_ne!(RR_TEMPORAL_TAG, LOOPS_OPEN_TAG);
    }

    #[test]
    fn the_rr_gate_is_off_until_latched() {
        // (the process-wide gate is latched once by the host; tests never latch it)
        assert!(!rr_shader_gate());
    }
}

#[cfg(test)]
mod tuned_host_tests {
    use super::{OptProfile, TEST_TUNED_HOST, opt_profile_of, tuned_host_from};

    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_TUNED_HOST.set(self.0);
        }
    }

    #[test]
    fn tables_apply_only_on_nvidia_wave32() {
        assert!(tuned_host_from(true, true));
        assert!(!tuned_host_from(true, false), "NVIDIA lowered for Wave64 (lane pairs)");
        assert!(!tuned_host_from(false, true), "Intel Arc / RDNA forced to Wave32");
        assert!(!tuned_host_from(false, false), "AMD RDNA Wave64");
    }

    #[test]
    fn off_nvidia_wave32_profiles_fall_back_to_auto() {
        if std::env::var_os("LARP_SHADER_PROFILES").is_some() {
            return; // an explicit override wins on any host
        }
        let _restore = Restore(TEST_TUNED_HOST.replace(Some(true)));
        let profiled = super::PROFILES.first().map(|e| e.0).expect("PROFILES is not empty");
        assert_ne!(opt_profile_of(profiled), OptProfile::Auto, "{profiled:016x}");

        TEST_TUNED_HOST.set(Some(false));
        assert_eq!(opt_profile_of(profiled), OptProfile::Auto, "{profiled:016x}");
        for e in super::LMB_PROFILES {
            assert_eq!(opt_profile_of(e.0), OptProfile::Auto, "{:016x}", e.0);
        }
    }
}
