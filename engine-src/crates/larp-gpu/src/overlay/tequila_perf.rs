//! Tequila Glassmorphism F9 Performance & Diagnostic Telemetry HUD.
//!
//! Renders a modern, low-footprint corner telemetry overlay matching the
//! Tequila F10 Glassmorphism Bento aesthetic (deep translucent midnight glass,
//! Chrome-Pink-Cobalt-Amber top Horizon Beam, specular glass borders, embedded
//! Chrome Tequila script logo, antialiased frame-time curve, single-colour
//! VRAM bar with its pool breakdown, and full bug-clip / benchmark diagnostic
//! metadata). The simple panel shows only the essentials: FPS, frame time,
//! the frame-time graph, GPU load, VRAM and the 1% low.
//!
//! ## Zero-Impact Performance Architecture
//! - Always rasterized off-present on the `larp-perf-overlay` background worker
//!   thread (`overlay::perf`), never on the swap-chain Present thread.
//! - Static glass shell + drop shadow + ambient radial glows + Horizon Beam +
//!   bilinearly downscaled Chrome Tequila logo are cached in a 2-slot
//!   [`PERF_BACKDROP_CACHE`] keyed by `(w, h, scale, mode, theme)` so each 2 Hz
//!   refresh only clones the compact corner canvas (~0.4–2.1 MB) and paints
//!   fresh text, sparkline, and meters in ~0.4–1.2 ms off-thread.
//! - Outputs premultiplied RGBA pixels uploaded once per dirty tick into a
//!   GPU-local `D3D12_HEAP_TYPE_DEFAULT` VRAM buffer; hardware alpha-blending
//!   un-premultiplies in the pixel shader and supports SDR, scRGB, and HDR10.
//! - Performs zero CPU/GPU work and releases cached backdrop memory when F9 is
//!   hidden (`Size::Off`).

use std::sync::{Mutex, OnceLock};

use super::advisor::Diagnosis;
use super::canvas::{Canvas, FontStyle, Rect, TextAlign};
use super::theme::{GlassTheme, blend, metrics, rgba};
use crate::framewarp::{OverlayStats as FrameWarpStats, WarpState};
use crate::hostmem::Pool;

/// Embedded high-DPI Chrome Tequila script logo (`320×156` premultiplied RGBA,
/// zlib-compressed from `launcher/src/assets/tequila-logo.png`).
const TEQUILA_LOGO_W: u32 = 320;
const TEQUILA_LOGO_H: u32 = 156;
static TEQUILA_LOGO_ZLIB: &[u8] = include_bytes!("tequila_logo.rgba.zlib");

fn tequila_logo_pixels() -> &'static [[u8; 4]] {
    static PIXELS: OnceLock<Vec<[u8; 4]>> = OnceLock::new();
    PIXELS.get_or_init(|| {
        let count = (TEQUILA_LOGO_W as usize) * (TEQUILA_LOGO_H as usize);
        let mut raw = vec![0u8; count * 4];
        let (out, rc) = zlib_rs::decompress_slice(
            &mut raw,
            TEQUILA_LOGO_ZLIB,
            zlib_rs::InflateConfig::default(),
        );
        if rc != zlib_rs::ReturnCode::Ok || out.len() != count * 4 {
            return vec![[0, 0, 0, 0]; count];
        }
        raw.chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect()
    })
}

/// Logical widths (before outer drop-shadow padding and DPI/panel scaling).
pub(crate) const SIMPLE_W: f32 = 360.0;
pub(crate) const FULL_W: f32 = 416.0;
/// The compact F9 view keeps its content but is drawn smaller than the Full
/// view so it covers less of the game.
pub(crate) const SIMPLE_SIZE: f32 = 0.8;
/// Soft drop-shadow margin around the floating glass shell (logical px).
const SHADOW_PAD: f32 = 10.0;
/// Desired visual clearance from the top-left output edge (logical px).
const CORNER_MARGIN: f32 = 16.0;
/// Maximum recent frame samples shown on the frame-time graph.
const GRAPH_SLOTS: usize = 120;
/// Threshold at which untracked VRAM (`NoPool`) is visually flagged.
const NO_POOL_WARN_BYTES: u64 = 1_536 << 20; // 1.5 GiB
const NO_POOL_WARN_SHARE: f64 = 0.20;

/// F9 display mode mirrored from [`super::perf::Size`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HudMode {
    Simple,
    Full,
}

/// Severity classification for the Limiter & Bottleneck banner/pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LimiterSeverity {
    Neutral,
    Ok,
    Info,
    Warn,
    Danger,
}

/// Structured performance-advisor limiter state for the F9 HUD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LimiterInfo {
    pub(crate) tag: &'static str,
    pub(crate) compact_pill: String,
    pub(crate) headline: String,
    pub(crate) tip: Option<String>,
    pub(crate) severity: LimiterSeverity,
    pub(crate) is_memory: bool,
}

impl LimiterInfo {
    pub(crate) fn from_diagnosis(d: &Diagnosis) -> Self {
        let (tag, compact_pill, severity) = match *d {
            Diagnosis::Measuring => ("LIVE", "LIVE".to_owned(), LimiterSeverity::Neutral),
            Diagnosis::VramFull { .. } => ("VRAM FULL", "VRAM FULL".to_owned(), LimiterSeverity::Danger),
            Diagnosis::LowMemory { shared: true, .. } => {
                ("SHARED FULL", "SHARED FULL".to_owned(), LimiterSeverity::Danger)
            }
            Diagnosis::LowMemory { shared: false, .. } => {
                ("LOW RAM", "LOW RAM".to_owned(), LimiterSeverity::Danger)
            }
            Diagnosis::CompilingShaders { left } => (
                "SHADERS",
                format!("PSO {}", left.min(9_999)),
                LimiterSeverity::Warn,
            ),
            Diagnosis::FrameCap { cap } => ("FPS CAP", format!("CAP {cap}"), LimiterSeverity::Ok),
            Diagnosis::GpuBound { busy, .. } => (
                "GPU BOUND",
                format!("GPU {:.0}%", busy),
                LimiterSeverity::Info,
            ),
            Diagnosis::CpuBound { .. } => ("CPU BOUND", "CPU BOUND".to_owned(), LimiterSeverity::Warn),
        };
        Self {
            tag,
            compact_pill,
            headline: d.short(),
            tip: d.tip().map(str::to_owned),
            severity,
            is_memory: d.is_memory(),
        }
    }
}

/// One pool item inside the VRAM breakdown card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VramPoolEntry {
    pub(crate) name: String,
    pub(crate) bytes: u64,
    pub(crate) color: [u8; 3],
    pub(crate) is_no_pool: bool,
}

/// Complete VRAM usage, target, budget, shared spillover, and pool breakdown.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VramInfo {
    pub(crate) used_bytes: u64,
    pub(crate) target_bytes: Option<u64>,
    pub(crate) budget_bytes: u64,
    pub(crate) shared_used_bytes: u64,
    pub(crate) shared_budget_bytes: u64,
    pub(crate) no_pool_bytes: u64,
    pub(crate) pools: Vec<VramPoolEntry>,
    pub(crate) bar_segments: Vec<(f32, [u8; 3])>,
    pub(crate) budget_mark_frac: Option<f32>,
    pub(crate) target_mark_frac: Option<f32>,
}

impl VramInfo {
    /// Builds a [`VramInfo`] from live DXGI memory group readings and `hostmem` pool counts.
    pub(crate) fn from_live(
        used_bytes: u64,
        target_bytes: Option<u64>,
        budget_bytes: u64,
        shared_used_bytes: u64,
        shared_budget_bytes: u64,
        pool_bytes: Vec<(Pool, u64)>,
        heaps_free_bytes: u64,
        named_total_bytes: u64,
    ) -> Self {
        let no_pool_bytes = used_bytes.saturating_sub(named_total_bytes);
        let no_pool_elevated = is_no_pool_elevated(no_pool_bytes, used_bytes);
        let no_pool_color = if no_pool_elevated {
            [0xfb, 0x92, 0x3c] // Elevated warning amber-peach
        } else {
            [0x64, 0x7b, 0xa2] // Calm slate
        };
        let free_color = [0x47, 0x62, 0x94];
        let other_color = [0x7e, 0x93, 0xb8];

        let mut raw_parts: Vec<(String, u64, [u8; 3], bool)> = pool_bytes
            .into_iter()
            .filter(|&(_, b)| b > 0)
            .map(|(p, b)| (pool_short_name(p).to_owned(), b, pool_color(p), false))
            .collect();

        if heaps_free_bytes > 0 {
            raw_parts.push(("Heap Free".to_owned(), heaps_free_bytes, free_color, false));
        }
        raw_parts.sort_by_key(|p| std::cmp::Reverse(p.1));

        let scale = budget_bytes.max(used_bytes).max(named_total_bytes).max(1) as f64;
        let mut bar_segments: Vec<(f32, [u8; 3])> = raw_parts
            .iter()
            .map(|(_, b, c, _)| ((*b as f64 / scale) as f32, *c))
            .collect();
        if no_pool_bytes > 0 {
            bar_segments.push(((no_pool_bytes as f64 / scale) as f32, no_pool_color));
            let at = raw_parts
                .iter()
                .position(|p| p.1 < no_pool_bytes)
                .unwrap_or(raw_parts.len());
            raw_parts.insert(at, ("NoPool".to_owned(), no_pool_bytes, no_pool_color, true));
        }

        // Keep significant pools (>= 64 MiB), always retain elevated NoPool, and
        // cap displayed legend cells to 8 (4 rows × 2 cols) by rolling tail into "Other".
        const MIN_ROW_BYTES: u64 = 64 << 20;
        let mut kept: Vec<VramPoolEntry> = Vec::with_capacity(8);
        let mut other_bytes = 0u64;
        for (name, bytes, color, is_no_pool) in raw_parts {
            if bytes >= MIN_ROW_BYTES || (is_no_pool && no_pool_elevated) {
                kept.push(VramPoolEntry {
                    name,
                    bytes,
                    color,
                    is_no_pool,
                });
            } else {
                other_bytes = other_bytes.saturating_add(bytes);
            }
        }
        if kept.len() > 8 || (kept.len() == 8 && other_bytes > 0) {
            // Preserve NoPool if elevated when trimming tail beyond 7 entries.
            let mut trimmed = Vec::with_capacity(8);
            let mut overflow = other_bytes;
            let elevated_np_idx = kept
                .iter()
                .position(|e| e.is_no_pool && is_no_pool_elevated(e.bytes, used_bytes));
            for (idx, entry) in kept.into_iter().enumerate() {
                if trimmed.len() < 7 {
                    trimmed.push(entry);
                } else if Some(idx) == elevated_np_idx {
                    if let Some(evicted) = trimmed.pop() {
                        overflow = overflow.saturating_add(evicted.bytes);
                    }
                    trimmed.push(entry);
                } else {
                    overflow = overflow.saturating_add(entry.bytes);
                }
            }
            kept = trimmed;
            other_bytes = overflow;
        }
        if other_bytes > 0 {
            kept.push(VramPoolEntry {
                name: "Other".to_owned(),
                bytes: other_bytes,
                color: other_color,
                is_no_pool: false,
            });
        }

        let budget_mark_frac = if budget_bytes > 0 && used_bytes > budget_bytes {
            Some((budget_bytes as f64 / scale).clamp(0.02, 0.99) as f32)
        } else {
            None
        };
        let target_mark_frac = target_bytes
            .filter(|&t| t > 0 && (t as f64 / scale) < 0.985)
            .map(|t| (t as f64 / scale).clamp(0.02, 0.98) as f32);

        Self {
            used_bytes,
            target_bytes,
            budget_bytes,
            shared_used_bytes,
            shared_budget_bytes,
            no_pool_bytes,
            pools: kept,
            bar_segments,
            budget_mark_frac,
            target_mark_frac,
        }
    }

    pub(crate) fn no_pool_elevated(&self) -> bool {
        is_no_pool_elevated(self.no_pool_bytes, self.used_bytes)
    }
}

fn is_no_pool_elevated(no_pool_bytes: u64, used_bytes: u64) -> bool {
    no_pool_bytes >= NO_POOL_WARN_BYTES
        || (used_bytes >= (2 << 30)
            && no_pool_bytes >= (512 << 20)
            && (no_pool_bytes as f64 / used_bytes as f64) >= NO_POOL_WARN_SHARE)
}

/// Concise, unmistakable short name for each `hostmem::Pool`.
pub(crate) fn pool_short_name(pool: Pool) -> &'static str {
    match pool {
        Pool::Streamed => "Streamed",
        Pool::Textures => "Textures",
        Pool::Copies => "Copies",
        Pool::FedHeap => "FedHeap",
        Pool::Geometry => "Geometry",
        Pool::RayTracing => "RayTracing",
        Pool::Bind => "Bind",
        Pool::FrameGen => "FrameGen",
        Pool::Sharpen => "Sharpen",
        Pool::RayReconstruction => "RayRecon",
        Pool::Upload => "Upload",
        Pool::ReadBack => "ReadBack",
        Pool::Diagnostics => "Diag",
        Pool::AliasPool => "AliasPool",
    }
}

/// Tequila-harmonized high-contrast colour per VRAM pool.
pub(crate) fn pool_color(pool: Pool) -> [u8; 3] {
    match pool {
        Pool::Streamed => [0x60, 0xa5, 0xfa],          // Tequila Sky
        Pool::Textures => [0xff, 0xb3, 0x47],          // Tequila Warm Amber
        Pool::Copies => [0x5e, 0xea, 0xd4],            // Mint Teal
        Pool::FedHeap => [0x38, 0xbd, 0xf8],           // Electric Cyan
        Pool::Geometry => [0xc0, 0x84, 0xfc],          // Soft Violet
        Pool::RayTracing => [0xfb, 0x71, 0x85],        // Coral Rose
        Pool::Bind => [0x2d, 0xd4, 0xbf],              // Deep Teal
        Pool::FrameGen => [0xff, 0x74, 0xbe],          // Vice Sunset Pink
        Pool::Sharpen => [0x86, 0xef, 0xac],           // Pastel Mint
        Pool::RayReconstruction => [0x81, 0x8c, 0xf8], // Periwinkle
        Pool::Upload => [0xa3, 0xe6, 0x35],            // Crisp Lime
        Pool::ReadBack => [0xd6, 0xb2, 0x8a],          // Warm Sand
        Pool::Diagnostics => [0xa8, 0x9f, 0x96],       // Warm Stone
        Pool::AliasPool => [0xfd, 0xe0, 0x47],         // Bright Gold
    }
}

/// Reflex 2 Frame Warp telemetry summary for Full Mode.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FrameWarpInfo {
    pub(crate) active: bool,
    pub(crate) ok: bool,
    pub(crate) status_label: String,
    pub(crate) detail: Option<String>,
}

impl FrameWarpInfo {
    pub(crate) fn from_stats(fw: FrameWarpStats) -> Self {
        match fw.state {
            WarpState::Active => Self {
                active: true,
                ok: true,
                status_label: "Reflex 2".to_owned(),
                detail: Some(format!(
                    "Age {:.1}ms · {:.2}ms · {:.1}°",
                    fw.age_ms,
                    fw.gpu_us as f64 / 1000.0,
                    fw.warp_deg
                )),
            },
            WarpState::Ready => Self {
                active: false,
                ok: true,
                status_label: "Reflex 2 Ready".to_owned(),
                detail: None,
            },
            WarpState::CalibratingMouse => Self {
                active: false,
                ok: false,
                status_label: "Calibrating mouse".to_owned(),
                detail: None,
            },
            WarpState::BlockedByFg if !fw.with_fg => Self {
                active: false,
                ok: false,
                status_label: "Off with FG".to_owned(),
                detail: None,
            },
            WarpState::BlockedByFg => Self {
                active: false,
                ok: false,
                status_label: "FG unsupported".to_owned(),
                detail: None,
            },
            WarpState::MissingDll => Self {
                active: false,
                ok: false,
                status_label: "No latewarp DLL".to_owned(),
                detail: None,
            },
            WarpState::NgxFailed => Self {
                active: false,
                ok: false,
                status_label: "NGX failed".to_owned(),
                detail: None,
            },
            WarpState::FieldRefused => Self {
                active: false,
                ok: false,
                status_label: "Field refused".to_owned(),
                detail: None,
            },
            WarpState::Stretched => Self {
                active: false,
                ok: false,
                status_label: "Off (stretched)".to_owned(),
                detail: None,
            },
        }
    }
}

/// Complete, renderer-ready snapshot of all live F9 metrics for one tick.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PerfSnapshot {
    pub(crate) mode: HudMode,
    // Headline frame pacing
    pub(crate) fps: Option<f32>,
    pub(crate) frame_ms: Option<f32>,
    pub(crate) jitter_ms: Option<f32>,
    pub(crate) fg_shown_fps: Option<f32>,
    pub(crate) fg_backend: Option<String>,
    pub(crate) fg_multiplier: Option<f32>,
    // Recent per-frame times in ms (oldest first)
    pub(crate) frame_times_ms: Vec<f32>,
    // 1-minute gameplay lows (StallFilter excluded loads/pauses)
    pub(crate) low_1pct_ms: Option<f32>,
    pub(crate) low_01pct_ms: Option<f32>,
    pub(crate) longest_ms: Option<f32>,
    // Resolution & config stamp for bug/benchmark clips
    pub(crate) render_size: Option<(u32, u32)>,
    pub(crate) output_size: Option<(u32, u32)>,
    pub(crate) upscaler: Option<String>,
    pub(crate) upscaler_preset: Option<String>,
    pub(crate) ray_reconstruction: bool,
    pub(crate) neural_rendering: bool,
    pub(crate) rt_active: bool,
    pub(crate) hdr_active: bool,
    pub(crate) reflex_label: Option<String>,
    pub(crate) console_profile: &'static str,
    pub(crate) build_version: &'static str,
    // Limiter / Performance Advisor
    pub(crate) limiter: Option<LimiterInfo>,
    // GPU telemetry
    pub(crate) gpu_busy_pct: Option<f32>,
    pub(crate) gpu_copied_mb: Option<f32>,
    pub(crate) gpu_clock_mhz: Option<u32>,
    pub(crate) gpu_power_w: Option<u32>,
    pub(crate) gpu_temp_c: Option<u32>,
    // CPU telemetry
    pub(crate) cpu_game_pct: Option<f32>,
    pub(crate) cpu_pc_pct: Option<f32>,
    pub(crate) cpu_busiest_pct: Option<f32>,
    // System RAM
    pub(crate) ram_used_gb: Option<f32>,
    pub(crate) ram_free_gb: Option<f32>,
    // VRAM & pools
    pub(crate) vram: Option<VramInfo>,
    // Host pipelines
    pub(crate) pipelines_total: u64,
    pub(crate) pipelines_making: u64,
    pub(crate) pipelines_queued: u64,
    // Optional Reflex 2 Frame Warp
    pub(crate) framewarp: Option<FrameWarpInfo>,
}

impl Default for PerfSnapshot {
    fn default() -> Self {
        Self {
            mode: HudMode::Simple,
            fps: None,
            frame_ms: None,
            jitter_ms: None,
            fg_shown_fps: None,
            fg_backend: None,
            fg_multiplier: None,
            frame_times_ms: Vec::new(),
            low_1pct_ms: None,
            low_01pct_ms: None,
            longest_ms: None,
            render_size: None,
            output_size: None,
            upscaler: None,
            upscaler_preset: None,
            ray_reconstruction: false,
            neural_rendering: false,
            rt_active: false,
            hdr_active: false,
            reflex_label: None,
            console_profile: "XSX",
            build_version: env!("CARGO_PKG_VERSION"),
            limiter: None,
            gpu_busy_pct: None,
            gpu_copied_mb: None,
            gpu_clock_mhz: None,
            gpu_power_w: None,
            gpu_temp_c: None,
            cpu_game_pct: None,
            cpu_pc_pct: None,
            cpu_busiest_pct: None,
            ram_used_gb: None,
            ram_free_gb: None,
            vram: None,
            pipelines_total: 0,
            pipelines_making: 0,
            pipelines_queued: 0,
            framewarp: None,
        }
    }
}

/// Computes mean frame-to-frame absolute jitter (ms) over up to the last 60 frames.
pub(crate) fn compute_jitter_ms(times: &[f32]) -> Option<f32> {
    let take = times.len().min(60);
    if take < 4 {
        return None;
    }
    let slice = &times[times.len() - take..];
    let mut sum = 0.0f64;
    let mut count = 0u32;
    for w in slice.windows(2) {
        if w[0].is_finite() && w[1].is_finite() {
            sum += f64::from((w[1] - w[0]).abs());
            count += 1;
        }
    }
    (count > 0).then(|| (sum / f64::from(count)) as f32)
}

// ============================================================================
// Responsive Layout & Scaling
// ============================================================================

#[derive(Debug, Clone)]
struct ChipSpec {
    label: String,
    dot_rgb: [u8; 3],
    tinted: bool,
    width: f32,
}

#[derive(Debug, Clone)]
pub(crate) struct HudLayout {
    pub(crate) mode: HudMode,
    pub(crate) scale: f32,
    pub(crate) inset: u32,
    pub(crate) canvas_w: u32,
    pub(crate) canvas_h: u32,
    pub(crate) shell: Rect,
    pub(crate) header: Rect,
    // Simple & Full shared sections
    chip_rows: Vec<Vec<(Rect, ChipSpec)>>,
    pub(crate) hero_card: Rect,
    pub(crate) plot_rect: Rect,
    pub(crate) low_tiles: [Rect; 3],
    // Simple footer
    pub(crate) simple_footer: Rect,
    // Full sections
    pub(crate) limiter_card: Rect,
    pub(crate) limiter_two_line: bool,
    pub(crate) gpu_tile: Rect,
    pub(crate) cpu_tile: Rect,
    pub(crate) ram_tile: Rect,
    pub(crate) pso_tile: Rect,
    pub(crate) vram_card: Option<Rect>,
    pub(crate) vram_bar: Option<Rect>,
    pub(crate) vram_grid_top: f32,
    pub(crate) vram_shared_y: Option<f32>,
    pub(crate) fw_card: Option<Rect>,
}

/// Computes the natural DPI + resolution-aware scale factor for the Tequila F9
/// HUD, then clamps smoothly so the full canvas + corner inset always fits
/// inside `(out_w, out_h)`.
pub(crate) fn compute_scale(
    logical_w: f32,
    logical_h: f32,
    out_w: u32,
    out_h: u32,
    dpi: u32,
    client_height: u32,
    panel_percent: u32,
) -> Option<(f32, u32)> {
    if out_w < 480 || out_h < 270 {
        return None;
    }
    let stretch = if client_height > 0 {
        out_h as f32 / client_height as f32
    } else {
        1.0
    };
    let dpi_scale = (dpi.max(72) as f32 / 96.0) * stretch;
    let res_scale = (out_h as f32 / 1080.0).clamp(0.75, 1.50);
    let base = if out_h < 900 {
        dpi_scale.min(res_scale)
    } else {
        dpi_scale.max(res_scale).min(1.625)
    };
    let percent = panel_percent.clamp(75, 200) as f32 / 100.0;
    let asked = (base * percent).clamp(0.5625, 2.25);

    let total_logical_w = logical_w + 2.0 * CORNER_MARGIN;
    let total_logical_h = logical_h + 2.0 * CORNER_MARGIN;
    let max_fit_w = out_w as f32 / total_logical_w;
    let max_fit_h = out_h as f32 / total_logical_h;
    let max_fit = max_fit_w.min(max_fit_h);

    let mut scale = asked.min(max_fit);
    // Quantize cleanly to 1/16th steps for razor-sharp TrueType hinting & cache hits.
    scale = (scale * 16.0).floor() / 16.0;
    if scale < 0.5 {
        return None;
    }

    let shadow = (SHADOW_PAD * scale).round();
    let desired_margin = (CORNER_MARGIN * scale).round();
    let inset = (desired_margin - shadow).max(2.0).round() as u32;
    let cw = ((logical_w * scale).round() + 2.0 * shadow) as u32;
    let ch = ((logical_h * scale).round() + 2.0 * shadow) as u32;
    if cw + inset > out_w || ch + inset > out_h {
        return None;
    }
    Some((scale, inset))
}

fn build_full_chips(snap: &PerfSnapshot, theme: &GlassTheme) -> Vec<ChipSpec> {
    let p = &theme.palette;
    let mut chips = Vec::with_capacity(8);

    // 1. Resolution stamp (exact render -> output for bug clips).
    let res_text = match (snap.render_size, snap.output_size) {
        (Some((rw, rh)), Some((ow, oh))) if rw > 0 && rh > 0 && ow > 0 && oh > 0 => {
            if rw == ow && rh == oh {
                format!("{ow}\u{00D7}{oh} Native")
            } else {
                format!("{rw}\u{00D7}{rh} \u{2192} {ow}\u{00D7}{oh}")
            }
        }
        (_, Some((ow, oh))) if ow > 0 && oh > 0 => format!("{ow}\u{00D7}{oh}"),
        _ => String::new(),
    };
    if !res_text.is_empty() {
        chips.push(ChipSpec {
            label: res_text,
            dot_rgb: theme.accent_cool,
            tinted: false,
            width: 0.0,
        });
    }

    // 2. Upscaler + preset (e.g. DLSS K, FSR 3.1, XeSS).
    if let Some(up) = &snap.upscaler
        && !up.is_empty()
    {
        let label = match &snap.upscaler_preset {
            Some(pr) if !pr.is_empty() => format!("{up} {pr}"),
            _ => up.clone(),
        };
        chips.push(ChipSpec {
            label,
            dot_rgb: theme.accent_primary,
            tinted: false,
            width: 0.0,
        });
    }

    // 3. Active rendering / latency feature pills.
    if snap.rt_active {
        chips.push(ChipSpec {
            label: "RT".to_owned(),
            dot_rgb: p.danger,
            tinted: true,
            width: 0.0,
        });
    }
    if snap.ray_reconstruction {
        chips.push(ChipSpec {
            label: "RR".to_owned(),
            dot_rgb: p.ok,
            tinted: true,
            width: 0.0,
        });
    }
    if snap.neural_rendering {
        chips.push(ChipSpec {
            label: "NR".to_owned(),
            dot_rgb: [0xc0, 0x84, 0xfc],
            tinted: true,
            width: 0.0,
        });
    }
    if let Some(mult) = snap.fg_multiplier
        && mult >= 1.2
    {
        let fg_lbl = match &snap.fg_backend {
            Some(b) if !b.is_empty() => format!("{b} FG {mult:.0}\u{00D7}"),
            _ => format!("FG {mult:.0}\u{00D7}"),
        };
        chips.push(ChipSpec {
            label: fg_lbl,
            dot_rgb: p.ok,
            tinted: true,
            width: 0.0,
        });
    }
    if snap.hdr_active {
        chips.push(ChipSpec {
            label: "HDR10".to_owned(),
            dot_rgb: theme.accent_warm,
            tinted: true,
            width: 0.0,
        });
    }
    if let Some(ref rx) = snap.reflex_label
        && !rx.is_empty()
    {
        chips.push(ChipSpec {
            label: rx.clone(),
            dot_rgb: theme.accent_cool,
            tinted: false,
            width: 0.0,
        });
    }
    if let Some(ref fw) = snap.framewarp {
        chips.push(ChipSpec {
            label: if fw.active { "FW ON".to_owned() } else { "FW".to_owned() },
            dot_rgb: if fw.ok { p.ok } else { p.warn },
            tinted: fw.active,
            width: 0.0,
        });
    }

    chips
}

/// Packs chips into 1–2 tidy rows inside `max_w` (at logical scale `1.0`).
fn pack_chip_rows(mut chips: Vec<ChipSpec>, max_w: f32, font_px: f32, gap: f32) -> Vec<Vec<ChipSpec>> {
    if chips.is_empty() {
        return Vec::new();
    }
    for c in &mut chips {
        let (tw, _) = Canvas::measure_text(FontStyle::Numeric, font_px, &c.label);
        // left pad 7 + dot 4.5 + gap 5 + text + right pad 8
        c.width = (tw + 24.5).min(max_w);
    }
    let mut rows: Vec<Vec<ChipSpec>> = vec![Vec::new()];
    let mut row_w = 0.0f32;
    for c in chips {
        let need = if rows.last().unwrap().is_empty() {
            c.width
        } else {
            gap + c.width
        };
        if row_w + need <= max_w + 0.5 || rows.last().unwrap().is_empty() {
            row_w += need;
            rows.last_mut().unwrap().push(c);
        } else if rows.len() < 2 {
            row_w = c.width;
            rows.push(vec![c]);
        } else {
            // Stay cleanly capped at 2 rows to keep HUD height compact.
            break;
        }
    }
    rows
}

fn estimate_logical_height(
    snap: &PerfSnapshot,
    theme: &GlassTheme,
    chip_row_count: usize,
    limiter_two_line: bool,
) -> f32 {
    if snap.mode == HudMode::Simple {
        // Header(32) + gap(8) + Hero+Graph(88) + gap(8) + Tiles(42)
        // + [gap(8) + memory alert(26)] + bottom pad(12)
        let alert = if simple_shows_alert(snap) { 8.0 + 26.0 } else { 0.0 };
        return 32.0 + 8.0 + 88.0 + 8.0 + 42.0 + alert + 12.0;
    }

    let _ = theme;
    let mut h = 36.0; // Header
    if chip_row_count > 0 {
        h += 7.0 + chip_row_count as f32 * 20.0 + (chip_row_count.saturating_sub(1)) as f32 * 5.0;
    }
    h += 8.0 + 139.0; // Hero FPS + Graph + 3-col Lows
    h += 7.0 + if limiter_two_line { 44.0 } else { 32.0 }; // Limiter Banner
    h += 7.0 + 54.0 + 6.0 + 46.0; // 2x2 Hardware Bento Grid (GPU/CPU + RAM/Pipelines)

    if let Some(ref vram) = snap.vram {
        let pool_rows = vram.pools.len().div_ceil(2).clamp(1, 4);
        let shared_extra = if vram.shared_used_bytes >= (512 << 20) { 21.0 } else { 0.0 };
        // top pad(10) + header(20) + gap(5) + bar(10) + gap(9) + rows(pool_rows * 17) + shared + bot(9)
        let vram_h = 63.0 + pool_rows as f32 * 17.0 + shared_extra;
        h += 7.0 + vram_h;
    }

    if snap.framewarp.is_some() {
        h += 7.0 + 26.0;
    }

    h + 10.0
}

/// The simple panel keeps only the essentials; its limiter line appears only
/// for a memory problem (the full panel always shows the advisor banner).
fn simple_shows_alert(snap: &PerfSnapshot) -> bool {
    snap.limiter.as_ref().is_some_and(|l| l.is_memory)
}

fn limiter_needs_two_lines(limiter: Option<&LimiterInfo>, inner_w: f32) -> bool {
    let Some(lim) = limiter else {
        return false;
    };
    let Some(ref tip) = lim.tip else {
        return false;
    };
    if tip.is_empty() {
        return false;
    }
    let (tag_w, _) = Canvas::measure_text(FontStyle::Numeric, 9.5, lim.tag);
    let (head_w, _) = Canvas::measure_text(FontStyle::UiSemi, 11.5, &lim.headline);
    let (tip_w, _) = Canvas::measure_text(FontStyle::Ui, 10.5, tip);
    let badge_w = tag_w + 16.0;
    let total_one_line = 12.0 + badge_w + 8.0 + head_w + 14.0 + tip_w + 10.0;
    total_one_line > inner_w
}

impl HudLayout {
    pub(crate) fn compute(
        snap: &PerfSnapshot,
        out_w: u32,
        out_h: u32,
        dpi: u32,
        client_height: u32,
        panel_percent: u32,
        theme: &GlassTheme,
    ) -> Option<Self> {
        let logical_w = match snap.mode {
            HudMode::Simple => SIMPLE_W,
            HudMode::Full => FULL_W,
        };
        let inner_logical_w = logical_w - 24.0;

        let logical_chips = if snap.mode == HudMode::Full {
            pack_chip_rows(build_full_chips(snap, theme), inner_logical_w, 10.0, 5.0)
        } else {
            Vec::new()
        };
        let limiter_two_line = snap.mode == HudMode::Full
            && limiter_needs_two_lines(snap.limiter.as_ref(), inner_logical_w);
        let logical_h = estimate_logical_height(snap, theme, logical_chips.len(), limiter_two_line);

        let (mut scale, mut inset) =
            compute_scale(logical_w, logical_h, out_w, out_h, dpi, client_height, panel_percent)?;
        if snap.mode == HudMode::Simple {
            // Same 1/16 quantization as compute_scale; never below its 0.5 floor.
            scale = (((scale * SIMPLE_SIZE) * 16.0).floor() / 16.0).max(0.5).min(scale);
            let shadow = (SHADOW_PAD * scale).round();
            inset = ((CORNER_MARGIN * scale).round() - shadow).max(2.0) as u32;
        }
        let s = |v: f32| v * scale;

        let pad = (SHADOW_PAD * scale).round();
        let sw = (logical_w * scale).round();
        let sh = (logical_h * scale).round();
        let canvas_w = ((sw + 2.0 * pad).round() as u32).min(out_w);
        let canvas_h = ((sh + 2.0 * pad).round() as u32).min(out_h);

        let shell = Rect::new(pad, pad, sw, sh);
        let pad_x = s(metrics::PAD);
        let inner_x = shell.x + pad_x;
        let inner_w = shell.w - 2.0 * pad_x;

        if snap.mode == HudMode::Simple {
            let gap = s(metrics::GAP);
            let header = Rect::new(shell.x, shell.y, shell.w, s(32.0));
            let hero_card = Rect::new(inner_x, header.bottom() + gap, inner_w, s(88.0));
            let plot_rect = Rect::new(
                hero_card.x + s(10.0),
                hero_card.y + s(46.0),
                hero_card.w - s(20.0),
                s(32.0),
            );
            // Essentials row: GPU load, VRAM, 1% low.
            let tiles_y = hero_card.bottom() + gap;
            let tiles_h = s(42.0);
            let tile_w = (inner_w - 2.0 * gap) / 3.0;
            let low_tiles = [
                Rect::new(inner_x, tiles_y, tile_w, tiles_h),
                Rect::new(inner_x + tile_w + gap, tiles_y, tile_w, tiles_h),
                Rect::new(inner_x + 2.0 * (tile_w + gap), tiles_y, tile_w, tiles_h),
            ];
            // Collapsed (zero height) unless a memory problem must be shown.
            let footer_h = if simple_shows_alert(snap) { s(26.0) } else { 0.0 };
            let simple_footer = Rect::new(inner_x, tiles_y + tiles_h + gap, inner_w, footer_h);

            return Some(Self {
                mode: HudMode::Simple,
                scale,
                inset,
                canvas_w,
                canvas_h,
                shell,
                header,
                chip_rows: Vec::new(),
                hero_card,
                plot_rect,
                low_tiles,
                simple_footer,
                limiter_card: Rect::default(),
                limiter_two_line: false,
                gpu_tile: Rect::default(),
                cpu_tile: Rect::default(),
                ram_tile: Rect::default(),
                pso_tile: Rect::default(),
                vram_card: None,
                vram_bar: None,
                vram_grid_top: 0.0,
                vram_shared_y: None,
                fw_card: None,
            });
        }

        // Full Diagnostic Mode geometry.
        let header = Rect::new(shell.x, shell.y, shell.w, s(36.0));
        let mut y = header.bottom();

        let mut chip_rows = Vec::with_capacity(logical_chips.len());
        if !logical_chips.is_empty() {
            y += s(7.0);
            let chip_h = s(20.0);
            let chip_gap = s(5.0);
            for row in logical_chips {
                let mut cx = inner_x;
                let mut positioned = Vec::with_capacity(row.len());
                for mut spec in row {
                    // Re-measure at exact pixel scale so text never clips.
                    let (tw, _) = Canvas::measure_text(FontStyle::Numeric, s(10.0), &spec.label);
                    let w = (tw + s(24.0)).min((inner_x + inner_w - cx).max(s(24.0)));
                    spec.width = w;
                    let r = Rect::new(cx, y, w, chip_h);
                    positioned.push((r, spec));
                    cx += w + chip_gap;
                }
                chip_rows.push(positioned);
                y += chip_h + chip_gap;
            }
            y -= chip_gap;
        }

        y += s(8.0);
        let hero_card = Rect::new(inner_x, y, inner_w, s(139.0));
        let plot_rect = Rect::new(
            hero_card.x + s(10.0),
            hero_card.y + s(46.0),
            hero_card.w - s(20.0),
            s(46.0),
        );
        let lows_y = plot_rect.bottom() + s(6.0);
        let lows_h = s(33.0);
        let lows_gap = s(6.0);
        let lows_inner_w = hero_card.w - s(20.0);
        let low_w = (lows_inner_w - 2.0 * lows_gap) / 3.0;
        let low_tiles = [
            Rect::new(hero_card.x + s(10.0), lows_y, low_w, lows_h),
            Rect::new(hero_card.x + s(10.0) + low_w + lows_gap, lows_y, low_w, lows_h),
            Rect::new(
                hero_card.x + s(10.0) + 2.0 * (low_w + lows_gap),
                lows_y,
                low_w,
                lows_h,
            ),
        ];

        y = hero_card.bottom() + s(7.0);
        let limiter_h = s(if limiter_two_line { 44.0 } else { 32.0 });
        let limiter_card = Rect::new(inner_x, y, inner_w, limiter_h);

        y = limiter_card.bottom() + s(7.0);
        let col_gap = s(8.0);
        let half_w = (inner_w - col_gap) * 0.5;
        let row1_h = s(54.0);
        let gpu_tile = Rect::new(inner_x, y, half_w, row1_h);
        let cpu_tile = Rect::new(inner_x + half_w + col_gap, y, half_w, row1_h);

        y += row1_h + s(6.0);
        let row2_h = s(46.0);
        let ram_tile = Rect::new(inner_x, y, half_w, row2_h);
        let pso_tile = Rect::new(inner_x + half_w + col_gap, y, half_w, row2_h);
        y += row2_h;

        let (vram_card, vram_bar, vram_grid_top, vram_shared_y) = if let Some(ref vram) = snap.vram {
            y += s(7.0);
            let pool_rows = vram.pools.len().div_ceil(2).clamp(1, 4);
            let has_shared = vram.shared_used_bytes >= (512 << 20);
            let shared_extra = if has_shared { s(21.0) } else { 0.0 };
            let vram_h = s(63.0) + pool_rows as f32 * s(17.0) + shared_extra;
            let card = Rect::new(inner_x, y, inner_w, vram_h);
            let bar = Rect::new(card.x + s(11.0), card.y + s(35.0), card.w - s(22.0), s(10.0));
            let grid_top = bar.bottom() + s(9.0);
            let shared_y = has_shared.then(|| grid_top + pool_rows as f32 * s(17.0) + s(4.0));
            y = card.bottom();
            (Some(card), Some(bar), grid_top, shared_y)
        } else {
            (None, None, 0.0, None)
        };

        let fw_card = if snap.framewarp.is_some() {
            y += s(7.0);
            let card = Rect::new(inner_x, y, inner_w, s(26.0));
            Some(card)
        } else {
            None
        };

        Some(Self {
            mode: HudMode::Full,
            scale,
            inset,
            canvas_w,
            canvas_h,
            shell,
            header,
            chip_rows,
            hero_card,
            plot_rect,
            low_tiles,
            simple_footer: Rect::default(),
            limiter_card,
            limiter_two_line,
            gpu_tile,
            cpu_tile,
            ram_tile,
            pso_tile,
            vram_card,
            vram_bar,
            vram_grid_top,
            vram_shared_y,
            fw_card,
        })
    }
}

// ============================================================================
// 2-Slot Static Glass Shell Backdrop Cache (Zero Re-SDF / Zero Logo Resample)
// ============================================================================

#[derive(Clone)]
struct PerfBackdropEntry {
    canvas_w: u32,
    canvas_h: u32,
    scale_bits: u32,
    mode: HudMode,
    theme_name: &'static str,
    canvas: Canvas,
}

static PERF_BACKDROP_CACHE: Mutex<Vec<PerfBackdropEntry>> = Mutex::new(Vec::new());

/// Releases cached backdrop canvases when F9 is closed (`Size::Off`).
pub(crate) fn clear_backdrop_cache() {
    PERF_BACKDROP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn backdrop_canvas(layout: &HudLayout, theme: &GlassTheme) -> Canvas {
    let scale_bits = layout.scale.to_bits();
    let theme_name = theme.palette.name;
    {
        let guard = PERF_BACKDROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.iter().find(|e| {
            e.canvas_w == layout.canvas_w
                && e.canvas_h == layout.canvas_h
                && e.scale_bits == scale_bits
                && e.mode == layout.mode
                && e.theme_name == theme_name
        }) {
            return hit.canvas.clone();
        }
    }

    let mut canvas = Canvas::new(layout.canvas_w, layout.canvas_h);
    let s = layout.scale;
    let p = &theme.palette;
    let shell = layout.shell;
    let shell_r = metrics::RADIUS_SHELL * s;

    // 1. Soft analytical drop shadow.
    canvas.drop_shadow_rounded_rect(
        shell,
        shell_r,
        10.0 * s,
        3.0 * s,
        theme.shadow_rgb,
        (theme.shadow_alpha * 0.85).min(0.65),
    );

    // 2. Deep translucent Glassmorphism shell body + signature Tequila ambient glows.
    canvas.fill_rounded_rect_grad_v(shell, shell_r, theme.shell_top, theme.shell_bottom);
    canvas.fill_radial_glow(
        shell.x + 48.0 * s,
        shell.y + 24.0 * s,
        210.0 * s,
        130.0 * s,
        theme.glow_tl,
        shell,
        shell_r,
    );
    canvas.fill_radial_glow(
        shell.right() - 60.0 * s,
        shell.y + 36.0 * s,
        170.0 * s,
        115.0 * s,
        theme.glow_tr,
        shell,
        shell_r,
    );
    canvas.fill_radial_glow(
        shell.right() - 70.0 * s,
        shell.bottom() - 50.0 * s,
        220.0 * s,
        140.0 * s,
        theme.glow_br,
        shell,
        shell_r,
    );

    // 3. Header glass tint clipped to upper shell.
    canvas.push_clip(Rect::new(shell.x, shell.y, shell.w, layout.header.h));
    canvas.fill_rounded_rect_grad_h(shell, shell_r, theme.header_top, theme.header_bottom);
    canvas.pop_clip();

    // 4. Signature 2.4px Tequila Chrome-Pink-Cobalt-Amber Horizon Beam along top edge.
    let beam_h = (2.4 * s).max(2.0);
    let beam_rect = Rect::new(shell.x + 10.0 * s, shell.y, shell.w - 20.0 * s, beam_h);
    canvas.push_clip(beam_rect);
    canvas.fill_rounded_rect_stops_h(beam_rect, beam_h * 0.5, &theme.horizon_stops);
    canvas.pop_clip();

    // 5. Crisp outer specular glass rim + header hairline divider.
    canvas.stroke_glass_rect(
        shell,
        shell_r,
        (1.1 * s).max(1.0),
        theme.border_outer,
        theme.top_sheen,
    );
    canvas.fill_hline(
        shell.x + 1.0,
        layout.header.bottom(),
        shell.w - 2.0,
        1.0,
        theme.divider,
    );

    // 6. Embedded Chrome Tequila script logo + F9 pill (cached once in backdrop!).
    let logo_h = (if layout.mode == HudMode::Simple { 20.0 } else { 22.0 }) * s;
    let logo_w = logo_h * (TEQUILA_LOGO_W as f32 / TEQUILA_LOGO_H as f32);
    let head_cy = layout.header.center_y() + 0.5 * s;
    let logo_rect = Rect::new(shell.x + 11.0 * s, head_cy - logo_h * 0.5, logo_w, logo_h);
    canvas.draw_premul_rgba_bilinear(
        logo_rect,
        TEQUILA_LOGO_W,
        TEQUILA_LOGO_H,
        tequila_logo_pixels(),
    );

    let badge_txt = if layout.mode == HudMode::Simple { "F9" } else { "F9 FULL" };
    let badge_font = 9.0 * s;
    let (btw, bth) = Canvas::measure_text(FontStyle::Numeric, badge_font, badge_txt);
    let badge_w = btw + 11.0 * s;
    let badge_h = 16.0 * s;
    let badge_rect = Rect::new(
        logo_rect.right() + 7.0 * s,
        head_cy - badge_h * 0.5,
        badge_w,
        badge_h,
    );
    canvas.fill_rounded_rect(
        badge_rect,
        badge_h * 0.5,
        rgba(theme.accent_primary, if theme.is_light { 24 } else { 42 }),
    );
    canvas.stroke_rounded_rect(
        badge_rect,
        badge_h * 0.5,
        1.0,
        rgba(theme.accent_primary, if theme.is_light { 120 } else { 132 }),
    );
    canvas.draw_text(
        badge_rect.x + badge_rect.w * 0.5,
        badge_rect.center_y() - bth * 0.5,
        FontStyle::Numeric,
        badge_font,
        rgba(
            if theme.is_light {
                p.fg
            } else {
                blend(p.fg, theme.accent_primary, 0.25)
            },
            255,
        ),
        TextAlign::Center,
        badge_txt,
    );

    let mut guard = PERF_BACKDROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 2 {
        guard.remove(0);
    }
    guard.push(PerfBackdropEntry {
        canvas_w: layout.canvas_w,
        canvas_h: layout.canvas_h,
        scale_bits,
        mode: layout.mode,
        theme_name,
        canvas: canvas.clone(),
    });
    canvas
}

// ============================================================================
// Main Renderer Entry Points
// ============================================================================

/// Renders the Tequila Glassmorphism F9 HUD sized cleanly for a live D3D12
/// output `(out_w, out_h)` respecting monitor DPI, stretch, and `LARP_PANEL_SCALE`.
pub(crate) fn render_perf_hud_for_output(
    snap: &PerfSnapshot,
    out_w: u32,
    out_h: u32,
    dpi: u32,
    client_height: u32,
    panel_percent: u32,
    theme: &GlassTheme,
) -> Option<(Canvas, u32)> {
    let layout = HudLayout::compute(snap, out_w, out_h, dpi, client_height, panel_percent, theme)?;
    let canvas = paint_hud(snap, &layout, theme);
    Some((canvas, layout.inset))
}

/// Renders the Tequila Glassmorphism F9 HUD and returns both the premultiplied
/// [`Canvas`] and its computed [`HudLayout`] (used by layout/visual tests).
#[cfg(test)]
pub(crate) fn render_perf_hud_with_layout(
    snap: &PerfSnapshot,
    out_w: u32,
    out_h: u32,
    dpi: u32,
    client_height: u32,
    panel_percent: u32,
    theme: &GlassTheme,
) -> Option<(Canvas, HudLayout)> {
    let layout = HudLayout::compute(snap, out_w, out_h, dpi, client_height, panel_percent, theme)?;
    let canvas = paint_hud(snap, &layout, theme);
    Some((canvas, layout))
}

fn paint_hud(snap: &PerfSnapshot, layout: &HudLayout, theme: &GlassTheme) -> Canvas {
    let mut canvas = backdrop_canvas(layout, theme);
    paint_header_right(&mut canvas, snap, layout, theme);

    match layout.mode {
        HudMode::Simple => {
            paint_hero_card(&mut canvas, snap, layout, theme, false);
            paint_simple_tiles(&mut canvas, snap, layout, theme);
            if layout.simple_footer.h > 0.0 {
                paint_simple_footer(&mut canvas, snap, layout, theme);
            }
        }
        HudMode::Full => {
            paint_config_chips(&mut canvas, layout, theme);
            paint_hero_card(&mut canvas, snap, layout, theme, true);
            paint_low_tiles(&mut canvas, snap, layout, theme, true);
            paint_limiter_banner(&mut canvas, snap, layout, theme);
            paint_hardware_grid(&mut canvas, snap, layout, theme);
            if let Some(ref vram) = snap.vram {
                paint_vram_card(&mut canvas, vram, layout, theme);
            }
            if let Some(ref fw) = snap.framewarp {
                paint_framewarp_card(&mut canvas, fw, layout, theme);
            }
        }
    }

    canvas
}

fn draw_bento_card(canvas: &mut Canvas, rect: Rect, radius: f32, theme: &GlassTheme) {
    canvas.fill_rounded_rect_grad_v(rect, radius, theme.card_top, theme.card_bottom);
    canvas.stroke_glass_rect(rect, radius, 1.0, theme.border_card, theme.top_sheen);
}

/// Slim single-colour usage meter (GPU load, VRAM): one blue fill on a
/// recessed track, never recoloured by value.
fn draw_metric_meter(canvas: &mut Canvas, rect: Rect, fraction: f32, theme: &GlassTheme) {
    canvas.draw_progress_bar(rect, fraction, theme.metric, theme.metric, theme.meter_track);
}

fn paint_header_right(
    canvas: &mut Canvas,
    snap: &PerfSnapshot,
    layout: &HudLayout,
    theme: &GlassTheme,
) {
    let s = layout.scale;
    let p = &theme.palette;
    let head_cy = layout.header.center_y() + 0.5 * s;

    // Reserve left space cleanly past logo + F9 badge so header text never collides.
    let left_clear = layout.shell.x + (if layout.mode == HudMode::Simple { 104.0 } else { 134.0 }) * s;
    let right_edge = layout.shell.right() - 12.0 * s;
    let avail_w = (right_edge - left_clear).max(20.0);

    let stamp = if layout.mode == HudMode::Simple {
        build_compact_config_stamp(snap)
    } else {
        format!("v{} · {}", snap.build_version, snap.console_profile)
    };
    let font = (if layout.mode == HudMode::Simple { 10.0 } else { 10.0 }) * s;
    let (tw, th) = Canvas::measure_text(FontStyle::Numeric, font, &stamp);
    if tw <= avail_w {
        canvas.draw_text(
            right_edge,
            head_cy - th * 0.5,
            FontStyle::Numeric,
            font,
            rgba(p.fg_muted, 240),
            TextAlign::Right,
            &stamp,
        );
    } else {
        canvas.draw_text_ellipsis(
            left_clear,
            head_cy - th * 0.5,
            avail_w,
            FontStyle::Numeric,
            font,
            rgba(p.fg_muted, 240),
            &stamp,
        );
    }
}

fn build_compact_config_stamp(snap: &PerfSnapshot) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if let Some((ow, oh)) = snap.output_size
        && ow > 0
        && oh > 0
    {
        match snap.render_size {
            Some((rw, rh)) if rw > 0 && rh > 0 && (rw != ow || rh != oh) => {
                parts.push(format!("{} \u{2192} {}", short_res(rw, rh), short_res(ow, oh)));
            }
            _ => parts.push(format!("{} Native", short_res(ow, oh))),
        }
    }
    if let Some(ref up) = snap.upscaler
        && !up.is_empty()
    {
        match &snap.upscaler_preset {
            Some(pr) if !pr.is_empty() => parts.push(format!("{up} {pr}")),
            _ => parts.push(up.clone()),
        }
    }
    if snap.rt_active {
        parts.push("RT".to_owned());
    }
    if let Some(mult) = snap.fg_multiplier
        && mult >= 1.2
    {
        parts.push(format!("FG {mult:.0}\u{00D7}"));
    }
    if parts.is_empty() {
        format!("v{} · {}", snap.build_version, snap.console_profile)
    } else {
        parts.join(" · ")
    }
}

fn paint_config_chips(canvas: &mut Canvas, layout: &HudLayout, theme: &GlassTheme) {
    let s = layout.scale;
    let font = 10.0 * s;
    for row in &layout.chip_rows {
        for (rect, spec) in row {
            let r = rect.h * 0.5;
            let fill = if spec.tinted {
                rgba(spec.dot_rgb, if theme.is_light { 26 } else { 38 })
            } else {
                theme.pill_bg
            };
            let border = if spec.tinted {
                rgba(spec.dot_rgb, if theme.is_light { 125 } else { 118 })
            } else {
                theme.border_card
            };
            canvas.fill_rounded_rect(*rect, r, fill);
            canvas.stroke_rounded_rect(*rect, r, 1.0, border);
            let dot_x = rect.x + 8.5 * s;
            canvas.fill_circle(dot_x, rect.center_y(), 2.3 * s, rgba(spec.dot_rgb, 255));
            let fg = if spec.tinted && !theme.is_light {
                blend(theme.palette.fg, spec.dot_rgb, 0.25)
            } else {
                theme.palette.fg
            };
            let (_, th) = Canvas::measure_text(FontStyle::Numeric, font, &spec.label);
            let max_w = (rect.w - 19.0 * s).max(8.0);
            canvas.draw_text_ellipsis(
                dot_x + 6.5 * s,
                rect.center_y() - th * 0.5,
                max_w,
                FontStyle::Numeric,
                font,
                rgba(fg, 255),
                &spec.label,
            );
        }
    }
}

fn paint_hero_card(
    canvas: &mut Canvas,
    snap: &PerfSnapshot,
    layout: &HudLayout,
    theme: &GlassTheme,
    is_full: bool,
) {
    let s = layout.scale;
    let p = &theme.palette;
    let card = layout.hero_card;
    draw_bento_card(canvas, card, metrics::RADIUS_CARD * s, theme);

    let pad_x = 12.0 * s;
    let top_h = 44.0 * s;
    let top_cy = card.y + top_h * 0.5 + 1.0 * s;

    // Right side: frame time (ms) + jitter or build tag.
    let right_x = card.right() - pad_x;
    let ms_text = snap
        .frame_ms
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or_else(|| "--.- ms".to_owned(), |ms| format!("{} ms", fmt_ms(ms)));
    let ms_font = 15.0 * s;
    let (ms_w, ms_h) = Canvas::measure_text(FontStyle::Numeric, ms_font, &ms_text);
    let ms_y = card.y + 9.0 * s;
    canvas.draw_text(
        right_x,
        ms_y,
        FontStyle::Numeric,
        ms_font,
        rgba(p.fg, 255),
        TextAlign::Right,
        &ms_text,
    );

    // Caption under the frame time: jitter in the full panel, a plain label
    // in the simple one (no value-based colouring either way).
    let (sub_txt, sub_rgb) = match snap.jitter_ms {
        Some(jit) if is_full => (format!("±{jit:.1} ms jitter"), p.fg_muted),
        _ => ("FRAME TIME".to_owned(), p.fg_subtle),
    };
    let sub_font = 9.5 * s;
    let (sub_w, _) = Canvas::measure_text(FontStyle::Numeric, sub_font, &sub_txt);
    canvas.draw_text(
        right_x,
        ms_y + ms_h + 1.5 * s,
        FontStyle::Numeric,
        sub_font,
        rgba(sub_rgb, 235),
        TextAlign::Right,
        &sub_txt,
    );
    let right_block_left = right_x - ms_w.max(sub_w) - 10.0 * s;

    // Left side: Big bold Hero FPS + "FPS" unit + optional FG output pill.
    let fps_font = (if is_full { 30.0 } else { 28.0 }) * s;
    // FPS is always drawn in the single metric blue, whatever its value.
    let (fps_txt, fps_rgb) = match snap.fps.filter(|v| v.is_finite() && *v > 0.0) {
        Some(fps) => (fmt_fps(fps), theme.metric),
        None => ("---".to_owned(), p.fg_muted),
    };
    let (fw, fh) = Canvas::measure_text(FontStyle::Numeric, fps_font, &fps_txt);
    let fps_x = card.x + pad_x;
    let fps_y = top_cy - fh * 0.5;
    canvas.draw_text(
        fps_x,
        fps_y,
        FontStyle::Numeric,
        fps_font,
        rgba(fps_rgb, 255),
        TextAlign::Left,
        &fps_txt,
    );

    let unit_font = 10.5 * s;
    let (uw, uh) = Canvas::measure_text(FontStyle::UiBold, unit_font, "FPS");
    let unit_x = fps_x + fw + 5.0 * s;
    let unit_y = fps_y + fh - uh - 6.0 * s;
    canvas.draw_text(
        unit_x,
        unit_y,
        FontStyle::UiBold,
        unit_font,
        rgba(p.fg_muted, 240),
        TextAlign::Left,
        "FPS",
    );

    // Optional Frame Gen presented FPS pill right beside Hero FPS.
    if let Some(fg_fps) = snap.fg_shown_fps.filter(|v| v.is_finite() && *v > 0.0) {
        let pill_x = unit_x + uw + 8.0 * s;
        let avail = right_block_left - pill_x;
        let fg_label = match snap.fg_multiplier {
            Some(m) if is_full && m >= 1.2 => format!("FG {m:.1}\u{00D7} · {fg_fps:.0}"),
            _ => format!("FG {fg_fps:.0}"),
        };
        let fg_font = 10.5 * s;
        let (gtw, gth) = Canvas::measure_text(FontStyle::Numeric, fg_font, &fg_label);
        let pill_w = gtw + 16.0 * s;
        let pill_h = 20.0 * s;
        if pill_w <= avail {
            let pill = Rect::new(pill_x, top_cy - pill_h * 0.5, pill_w, pill_h);
            canvas.fill_rounded_rect(
                pill,
                pill_h * 0.5,
                rgba(theme.metric, if theme.is_light { 28 } else { 36 }),
            );
            canvas.stroke_rounded_rect(pill, pill_h * 0.5, 1.0, rgba(theme.metric, 120));
            canvas.draw_text(
                pill.x + pill.w * 0.5,
                pill.center_y() - gth * 0.5,
                FontStyle::Numeric,
                fg_font,
                rgba(if theme.is_light { p.fg } else { blend(p.fg, theme.metric, 0.30) }, 255),
                TextAlign::Center,
                &fg_label,
            );
        }
    }

    // Antialiased Frame-Time Graph well.
    let plot = layout.plot_rect;
    let plot_r = metrics::RADIUS_INNER * s;
    canvas.fill_rounded_rect(plot, plot_r, theme.pill_rail_bg);

    // Monochrome frame-time curve: steady frames in the metric blue, hitches
    // simply brighten towards white (no red / orange coding).
    let (top_ms, median_ms) = graph_scale_and_median(&snap.frame_times_ms);
    let guide = rgba(p.fg_subtle, if theme.is_light { 110 } else { 70 });
    let guides = [(16.667, guide), (33.333, guide)];
    let hitch = blend(theme.metric, p.fg, 0.55);
    canvas.draw_frametime_graph(
        plot,
        plot_r,
        &snap.frame_times_ms,
        GRAPH_SLOTS,
        top_ms,
        median_ms,
        &guides,
        (1.6 * s).max(1.2),
        theme.metric,
        theme.metric,
        hitch,
        p.fg,
    );
    canvas.stroke_rounded_rect(plot, plot_r, 1.0, theme.border_card);

    // Subtle scale reference micro-labels with frosted dark backing so they
    // remain crisp even when the live frame-time curve crosses the left edge.
    let g_font = 8.0 * s;
    let pill_bg = rgba(theme.palette.bg, if theme.is_light { 190 } else { 180 });
    let draw_plot_tag = |canvas: &mut Canvas, tx: f32, ty: f32, txt: &str, rgb: [u8; 3], a: u8| {
        let (tw, th) = Canvas::measure_text(FontStyle::Numeric, g_font, txt);
        let pad_x = 3.0 * s;
        let pad_y = 1.0 * s;
        let tag_r = Rect::new(tx - pad_x, ty - pad_y, tw + 2.0 * pad_x, th + 2.0 * pad_y);
        canvas.fill_rounded_rect(tag_r, 3.0 * s, pill_bg);
        canvas.draw_text(tx, ty, FontStyle::Numeric, g_font, rgba(rgb, a), TextAlign::Left, txt);
    };

    let top_lbl = format!("{top_ms:.0}ms");
    let (_, top_h) = Canvas::measure_text(FontStyle::Numeric, g_font, &top_lbl);
    let top_tag_y = plot.y + 3.0 * s;
    draw_plot_tag(canvas, plot.x + 6.0 * s, top_tag_y, &top_lbl, p.fg_subtle, 225);
    let mut min_free_y = top_tag_y + top_h + 2.5 * s;

    if 33.333 < top_ms * 0.88 {
        let frac = (33.333 / top_ms).clamp(0.0, 1.0);
        let y33 = (plot.bottom() - 2.0) - frac * (plot.h - 5.0);
        let (_, lh) = Canvas::measure_text(FontStyle::Numeric, g_font, "33.3");
        let ty = y33 - lh - 2.0 * s;
        if ty >= min_free_y {
            draw_plot_tag(canvas, plot.x + 6.0 * s, ty, "33.3", p.fg_subtle, 215);
            min_free_y = ty + lh + 2.0 * s;
        }
    }
    if 16.667 < top_ms * 0.88 {
        let frac = (16.667 / top_ms).clamp(0.0, 1.0);
        let y16 = (plot.bottom() - 2.0) - frac * (plot.h - 5.0);
        let (_, lh) = Canvas::measure_text(FontStyle::Numeric, g_font, "16.7");
        let ty = y16 - lh - 2.0 * s;
        if ty >= min_free_y && ty + lh < plot.bottom() - 2.0 * s {
            draw_plot_tag(canvas, plot.x + 6.0 * s, ty, "16.7", p.fg_subtle, 215);
        }
    }
}

fn graph_scale_and_median(samples: &[f32]) -> (f32, f32) {
    if samples.is_empty() {
        return (33.333, 16.667);
    }
    let take = samples.len().min(GRAPH_SLOTS);
    let slice = &samples[samples.len() - take..];
    let mut sorted: Vec<f32> = slice.iter().copied().filter(|v| v.is_finite() && *v >= 0.0).collect();
    if sorted.is_empty() {
        return (33.333, 16.667);
    }
    sorted.sort_by(f32::total_cmp);
    let median = sorted[sorted.len() / 2];
    let peak = *sorted.last().unwrap_or(&33.333);
    // Keep chart vertical scale steady in crisp human milestones (33 / 50 / 75 / 100 / ceil).
    let top = if peak <= 32.0 {
        33.333
    } else if peak <= 48.0 {
        50.0
    } else if peak <= 72.0 {
        75.0
    } else if peak <= 96.0 {
        100.0
    } else {
        (peak * 1.08).min(250.0)
    };
    (top, median)
}

fn paint_low_tiles(
    canvas: &mut Canvas,
    snap: &PerfSnapshot,
    layout: &HudLayout,
    theme: &GlassTheme,
    is_full: bool,
) {
    let s = layout.scale;
    let p = &theme.palette;
    let items: [(&str, Option<f32>, bool); 3] = [
        ("1% LOW", snap.low_1pct_ms, false),
        ("0.1% LOW", snap.low_01pct_ms, false),
        ("MAX FRAME", snap.longest_ms, true),
    ];

    for (idx, (label, ms_opt, ms_primary)) in items.into_iter().enumerate() {
        let rect = layout.low_tiles[idx];
        let r = metrics::RADIUS_TILE * s;
        if is_full {
            canvas.fill_rounded_rect(rect, r, theme.pill_rail_bg);
            canvas.stroke_rounded_rect(rect, r, 1.0, theme.border_card);
        } else {
            draw_bento_card(canvas, rect, r, theme);
        }

        let pad_x = 8.0 * s;
        let eye_font = 8.0 * s;
        let primary_font = 11.0 * s;
        let sec_font = 9.0 * s;
        canvas.draw_text(
            rect.x + pad_x,
            rect.y + 4.5 * s,
            FontStyle::UiBold,
            eye_font,
            rgba(p.fg_subtle, 240),
            TextAlign::Left,
            label,
        );

        let (primary_txt, sec_txt, val_rgb) = match ms_opt.filter(|v| v.is_finite() && *v > 0.0) {
            Some(ms) => {
                let fps = 1000.0 / ms.max(0.001);
                let rgb = p.fg;
                if ms_primary {
                    (format!("{} ms", fmt_ms(ms)), format!("{fps:.0} fps"), rgb)
                } else {
                    (format!("{fps:.0} fps"), format!("{} ms", fmt_ms(ms)), rgb)
                }
            }
            None => ("---".to_owned(), String::new(), p.fg_subtle),
        };
        let (pw, ph) = Canvas::measure_text(FontStyle::Numeric, primary_font, &primary_txt);
        let base_y = rect.bottom() - ph - 4.5 * s;
        let avail_w = (rect.w - 2.0 * pad_x).max(10.0);
        if !sec_txt.is_empty() {
            let (sw, sh) = Canvas::measure_text(FontStyle::Numeric, sec_font, &sec_txt);
            if pw + sw + 5.0 * s <= avail_w {
                canvas.draw_text(
                    rect.x + pad_x,
                    base_y,
                    FontStyle::Numeric,
                    primary_font,
                    rgba(val_rgb, 255),
                    TextAlign::Left,
                    &primary_txt,
                );
                canvas.draw_text(
                    rect.right() - pad_x,
                    base_y + (ph - sh) * 0.5 + 0.5 * s,
                    FontStyle::Numeric,
                    sec_font,
                    rgba(p.fg_muted, 230),
                    TextAlign::Right,
                    &sec_txt,
                );
            } else {
                canvas.draw_text_ellipsis(
                    rect.x + pad_x,
                    base_y,
                    avail_w,
                    FontStyle::Numeric,
                    primary_font,
                    rgba(val_rgb, 255),
                    &primary_txt,
                );
            }
        } else {
            canvas.draw_text_ellipsis(
                rect.x + pad_x,
                base_y,
                avail_w,
                FontStyle::Numeric,
                primary_font,
                rgba(val_rgb, 255),
                &primary_txt,
            );
        }
    }
}

/// The simple panel's essentials row: GPU load, VRAM use (both with a slim
/// blue meter) and the 1% low.
fn paint_simple_tiles(
    canvas: &mut Canvas,
    snap: &PerfSnapshot,
    layout: &HudLayout,
    theme: &GlassTheme,
) {
    let s = layout.scale;
    let p = &theme.palette;
    let r = metrics::RADIUS_TILE * s;
    let pad_x = 9.0 * s;
    let eye_font = 8.5 * s;
    let val_font = 12.5 * s;
    let sub_font = 9.5 * s;
    let meter_h = (metrics::METER_H * s * 0.8).max(3.0);

    let gpu = snap.gpu_busy_pct.filter(|v| v.is_finite());
    let vram = snap.vram.as_ref();
    let low = snap.low_1pct_ms.filter(|v| v.is_finite() && *v > 0.0);

    let tiles: [(&str, String, Option<String>, Option<f32>); 3] = [
        (
            "GPU",
            gpu.map_or_else(|| "---".to_owned(), |g| format!("{g:.0}%")),
            None,
            Some(gpu.map_or(0.0, |g| (g / 100.0).clamp(0.0, 1.0))),
        ),
        (
            "VRAM",
            vram.map_or_else(
                || "---".to_owned(),
                |v| format!("{:.1} / {:.0} GB", gb(v.used_bytes), gb(v.budget_bytes)),
            ),
            None,
            Some(vram.map_or(0.0, |v| {
                if v.budget_bytes > 0 {
                    (v.used_bytes as f64 / v.budget_bytes as f64).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                }
            })),
        ),
        (
            "1% LOW",
            low.map_or_else(|| "---".to_owned(), |ms| format!("{:.0} fps", 1000.0 / ms.max(0.001))),
            low.map(|ms| format!("{} ms", fmt_ms(ms))),
            None,
        ),
    ];

    for (idx, (label, value, sub, meter)) in tiles.into_iter().enumerate() {
        let rect = layout.low_tiles[idx];
        draw_bento_card(canvas, rect, r, theme);
        let avail_w = (rect.w - 2.0 * pad_x).max(10.0);

        canvas.draw_text(
            rect.x + pad_x,
            rect.y + 6.0 * s,
            FontStyle::UiBold,
            eye_font,
            rgba(p.fg_subtle, 240),
            TextAlign::Left,
            label,
        );

        let (vw, vh) = Canvas::measure_text(FontStyle::Numeric, val_font, &value);
        let value_cy = rect.y + 23.5 * s;
        let value_rgb = if value == "---" { p.fg_subtle } else { p.fg };
        canvas.draw_text_ellipsis(
            rect.x + pad_x,
            value_cy - vh * 0.5,
            avail_w,
            FontStyle::Numeric,
            val_font,
            rgba(value_rgb, 255),
            &value,
        );

        if let Some(sub) = sub {
            let (sw, sh) = Canvas::measure_text(FontStyle::Numeric, sub_font, &sub);
            if vw + sw + 6.0 * s <= avail_w {
                canvas.draw_text(
                    rect.right() - pad_x,
                    value_cy - sh * 0.5 + 0.5 * s,
                    FontStyle::Numeric,
                    sub_font,
                    rgba(p.fg_muted, 230),
                    TextAlign::Right,
                    &sub,
                );
            }
        }

        if let Some(frac) = meter {
            let meter_rect = Rect::new(
                rect.x + pad_x,
                rect.bottom() - 7.0 * s - meter_h,
                avail_w,
                meter_h,
            );
            draw_metric_meter(canvas, meter_rect, frac, theme);
        }
    }
}

/// The simple panel's alert line, shown only for a memory problem.
fn paint_simple_footer(
    canvas: &mut Canvas,
    snap: &PerfSnapshot,
    layout: &HudLayout,
    theme: &GlassTheme,
) {
    let Some(lim) = snap.limiter.as_ref() else {
        return;
    };
    let s = layout.scale;
    let p = &theme.palette;
    let foot = layout.simple_footer;
    let r = metrics::RADIUS_TILE * s;
    let rgb = severity_rgb(lim.severity, theme);

    canvas.fill_rounded_rect(foot, r, rgba(rgb, if theme.is_light { 24 } else { 34 }));
    canvas.stroke_rounded_rect(foot, r, 1.0, rgba(rgb, 140));

    // Tag pill on the left, headline beside it.
    let pill_font = 9.0 * s;
    let (pw, ph) = Canvas::measure_text(FontStyle::Numeric, pill_font, &lim.compact_pill);
    let pill_h = 18.0 * s;
    let pill = Rect::new(foot.x + 4.0 * s, foot.center_y() - pill_h * 0.5, pw + 16.0 * s, pill_h);
    canvas.fill_rounded_rect(pill, pill_h * 0.5, rgba(rgb, if theme.is_light { 30 } else { 48 }));
    canvas.fill_circle(pill.x + 7.0 * s, pill.center_y(), 2.2 * s, rgba(rgb, 255));
    canvas.draw_text(
        pill.x + 12.0 * s,
        pill.center_y() - ph * 0.5,
        FontStyle::Numeric,
        pill_font,
        rgba(if theme.is_light { p.fg } else { blend(p.fg, rgb, 0.25) }, 255),
        TextAlign::Left,
        &lim.compact_pill,
    );

    let text = lim.tip.as_deref().unwrap_or(lim.headline.as_str());
    let font = 10.0 * s;
    let (_, th) = Canvas::measure_text(FontStyle::Ui, font, text);
    let left_x = pill.right() + 8.0 * s;
    canvas.draw_text_ellipsis(
        left_x,
        foot.center_y() - th * 0.5,
        (foot.right() - 8.0 * s - left_x).max(16.0),
        FontStyle::Ui,
        font,
        rgba(p.fg, 240),
        text,
    );
}

fn severity_rgb(sev: LimiterSeverity, theme: &GlassTheme) -> [u8; 3] {
    let p = &theme.palette;
    match sev {
        LimiterSeverity::Neutral => p.fg_muted,
        LimiterSeverity::Ok => p.ok,
        LimiterSeverity::Info => theme.accent_primary,
        LimiterSeverity::Warn => p.warn,
        LimiterSeverity::Danger => p.danger,
    }
}

fn paint_limiter_banner(
    canvas: &mut Canvas,
    snap: &PerfSnapshot,
    layout: &HudLayout,
    theme: &GlassTheme,
) {
    let s = layout.scale;
    let p = &theme.palette;
    let card = layout.limiter_card;
    let r = metrics::RADIUS_TILE * s;

    let (tag, headline, tip, sev) = match &snap.limiter {
        Some(l) => (
            l.tag,
            l.headline.as_str(),
            l.tip.as_deref(),
            l.severity,
        ),
        None => ("ADVISOR", "Measuring frame pacing...", None, LimiterSeverity::Neutral),
    };
    let rgb = severity_rgb(sev, theme);

    canvas.fill_rounded_rect(
        card,
        r,
        rgba(rgb, if theme.is_light { 22 } else { 28 }),
    );
    canvas.stroke_rounded_rect(card, r, 1.0, rgba(rgb, if theme.is_light { 120 } else { 108 }));

    // Left vertical severity accent bar.
    canvas.fill_rounded_rect(
        Rect::new(card.x + 1.5 * s, card.y + 6.0 * s, 3.0 * s, card.h - 12.0 * s),
        1.5 * s,
        rgba(rgb, 245),
    );

    let row1_cy = if layout.limiter_two_line {
        card.y + 13.5 * s
    } else {
        card.center_y()
    };

    // Severity tag chip.
    let tag_font = 9.0 * s;
    let (tw, th) = Canvas::measure_text(FontStyle::Numeric, tag_font, tag);
    let badge_w = tw + 13.0 * s;
    let badge_h = 17.5 * s;
    let badge = Rect::new(card.x + 10.0 * s, row1_cy - badge_h * 0.5, badge_w, badge_h);
    canvas.fill_rounded_rect(
        badge,
        badge_h * 0.5,
        rgba(rgb, if theme.is_light { 34 } else { 52 }),
    );
    canvas.stroke_rounded_rect(badge, badge_h * 0.5, 1.0, rgba(rgb, 150));
    canvas.draw_text(
        badge.x + badge.w * 0.5,
        badge.center_y() - th * 0.5,
        FontStyle::Numeric,
        tag_font,
        rgba(if theme.is_light { p.fg } else { blend(p.fg, rgb, 0.25) }, 255),
        TextAlign::Center,
        tag,
    );

    // Headline text beside tag chip.
    let head_font = 11.0 * s;
    let (_, hh) = Canvas::measure_text(FontStyle::UiSemi, head_font, headline);
    let head_x = badge.right() + 8.0 * s;
    let right_limit = card.right() - 10.0 * s;

    if layout.limiter_two_line {
        canvas.draw_text_ellipsis(
            head_x,
            row1_cy - hh * 0.5,
            (right_limit - head_x).max(20.0),
            FontStyle::UiSemi,
            head_font,
            rgba(p.fg, 255),
            headline,
        );
        if let Some(tip) = tip {
            let tip_font = 10.0 * s;
            let (_, tip_h) = Canvas::measure_text(FontStyle::Ui, tip_font, tip);
            let row2_cy = card.bottom() - 10.5 * s;
            canvas.draw_text_ellipsis(
                card.x + 11.0 * s,
                row2_cy - tip_h * 0.5,
                (right_limit - (card.x + 11.0 * s)).max(20.0),
                FontStyle::Ui,
                tip_font,
                rgba(p.fg_muted, 240),
                tip,
            );
        }
    } else if let Some(tip) = tip {
        let tip_font = 10.0 * s;
        let (tip_w, tip_h) = Canvas::measure_text(FontStyle::Ui, tip_font, tip);
        let head_max = (right_limit - tip_w - 10.0 * s - head_x).max(40.0);
        canvas.draw_text_ellipsis(
            head_x,
            row1_cy - hh * 0.5,
            head_max,
            FontStyle::UiSemi,
            head_font,
            rgba(p.fg, 255),
            headline,
        );
        canvas.draw_text(
            right_limit,
            row1_cy - tip_h * 0.5,
            FontStyle::Ui,
            tip_font,
            rgba(p.fg_muted, 235),
            TextAlign::Right,
            tip,
        );
    } else {
        canvas.draw_text_ellipsis(
            head_x,
            row1_cy - hh * 0.5,
            (right_limit - head_x).max(20.0),
            FontStyle::UiSemi,
            head_font,
            rgba(p.fg, 255),
            headline,
        );
    }
}

fn paint_hardware_grid(
    canvas: &mut Canvas,
    snap: &PerfSnapshot,
    layout: &HudLayout,
    theme: &GlassTheme,
) {
    let s = layout.scale;
    let p = &theme.palette;
    let r = metrics::RADIUS_TILE * s;
    let pad_x = 10.0 * s;
    let eye_font = 9.0 * s;
    let (_, eh) = Canvas::measure_text(FontStyle::UiBold, eye_font, "GPU");

    // ---- Tile 1: GPU ----
    let gpu = layout.gpu_tile;
    draw_bento_card(canvas, gpu, r, theme);
    let gpu_top_cy = gpu.y + 13.5 * s;
    canvas.draw_text(
        gpu.x + pad_x,
        gpu_top_cy - eh * 0.5,
        FontStyle::UiBold,
        eye_font,
        rgba(p.fg_subtle, 245),
        TextAlign::Left,
        "GPU",
    );
    let (gpu_pct_txt, gpu_frac, gpu_rgb) = match snap.gpu_busy_pct.filter(|v| v.is_finite()) {
        Some(pct) => (format!("{pct:.0}%"), (pct / 100.0).clamp(0.0, 1.0), p.fg),
        None => ("---".to_owned(), 0.0, p.fg_subtle),
    };
    let (_, gvh) = Canvas::measure_text(FontStyle::Numeric, 14.0 * s, &gpu_pct_txt);
    canvas.draw_text(
        gpu.right() - pad_x,
        gpu_top_cy - gvh * 0.5,
        FontStyle::Numeric,
        14.0 * s,
        rgba(gpu_rgb, 255),
        TextAlign::Right,
        &gpu_pct_txt,
    );
    draw_metric_meter(
        canvas,
        Rect::new(gpu.x + pad_x, gpu.y + 25.5 * s, gpu.w - 2.0 * pad_x, 4.5 * s),
        gpu_frac,
        theme,
    );
    let gpu_sub_left = if snap.gpu_clock_mhz.is_some() || snap.gpu_temp_c.is_some() {
        let mut parts = Vec::with_capacity(3);
        if let Some(clk) = snap.gpu_clock_mhz {
            parts.push(format!("{clk}MHz"));
        }
        if let Some(w) = snap.gpu_power_w {
            parts.push(format!("{w}W"));
        }
        if let Some(t) = snap.gpu_temp_c {
            parts.push(format!("{t}°C"));
        }
        parts.join(" · ")
    } else {
        "Bus Copy".to_owned()
    };
    let bus_txt = snap
        .gpu_copied_mb
        .filter(|v| v.is_finite())
        .map_or_else(|| "---".to_owned(), |mb| format!("{mb:.0} MB/fr"));
    let sub_font = 9.5 * s;
    let (bw, bh) = Canvas::measure_text(FontStyle::Numeric, sub_font, &bus_txt);
    let (_, slh) = Canvas::measure_text(FontStyle::Ui, sub_font, &gpu_sub_left);
    let gpu_sub_cy = gpu.bottom() - 12.0 * s;
    canvas.draw_text_ellipsis(
        gpu.x + pad_x,
        gpu_sub_cy - slh * 0.5,
        (gpu.w - 2.0 * pad_x - bw - 6.0 * s).max(20.0),
        FontStyle::Ui,
        sub_font,
        rgba(p.fg_muted, 230),
        &gpu_sub_left,
    );
    canvas.draw_text(
        gpu.right() - pad_x,
        gpu_sub_cy - bh * 0.5,
        FontStyle::Numeric,
        sub_font,
        rgba(p.fg, 245),
        TextAlign::Right,
        &bus_txt,
    );

    // ---- Tile 2: CPU ----
    let cpu = layout.cpu_tile;
    draw_bento_card(canvas, cpu, r, theme);
    let cpu_top_cy = cpu.y + 13.5 * s;
    canvas.draw_text(
        cpu.x + pad_x,
        cpu_top_cy - eh * 0.5,
        FontStyle::UiBold,
        eye_font,
        rgba(p.fg_subtle, 245),
        TextAlign::Left,
        "CPU",
    );
    let (cpu_top_txt, cpu_top_rgb) = match (
        snap.cpu_game_pct.filter(|v| v.is_finite()),
        snap.cpu_pc_pct.filter(|v| v.is_finite()),
    ) {
        (Some(own), Some(pc)) => {
            let rgb = if pc >= 90.0 { p.warn } else { p.fg };
            (format!("{own:.0}% · PC {pc:.0}%"), rgb)
        }
        (Some(own), None) => (format!("{own:.0}%"), p.fg),
        _ => ("---".to_owned(), p.fg_subtle),
    };
    let (_, cvh) = Canvas::measure_text(FontStyle::Numeric, 11.5 * s, &cpu_top_txt);
    canvas.draw_text(
        cpu.right() - pad_x,
        cpu_top_cy - cvh * 0.5,
        FontStyle::Numeric,
        11.5 * s,
        rgba(cpu_top_rgb, 255),
        TextAlign::Right,
        &cpu_top_txt,
    );
    let (busiest_txt, busiest_frac, busiest_rgb) = match snap.cpu_busiest_pct.filter(|v| v.is_finite()) {
        Some(b) => (
            format!("{b:.0}%"),
            (b / 100.0).clamp(0.0, 1.0),
            if b >= 90.0 { p.warn } else { p.fg },
        ),
        None => ("---".to_owned(), 0.0, p.fg_subtle),
    };
    draw_metric_meter(
        canvas,
        Rect::new(cpu.x + pad_x, cpu.y + 25.5 * s, cpu.w - 2.0 * pad_x, 4.5 * s),
        busiest_frac,
        theme,
    );
    let (_, cslh) = Canvas::measure_text(FontStyle::Ui, sub_font, "Busiest Thread");
    let (_, bth) = Canvas::measure_text(FontStyle::Numeric, 10.5 * s, &busiest_txt);
    let cpu_sub_cy = cpu.bottom() - 12.0 * s;
    canvas.draw_text(
        cpu.x + pad_x,
        cpu_sub_cy - cslh * 0.5,
        FontStyle::Ui,
        sub_font,
        rgba(p.fg_muted, 230),
        TextAlign::Left,
        "Busiest Thread",
    );
    canvas.draw_text(
        cpu.right() - pad_x,
        cpu_sub_cy - bth * 0.5,
        FontStyle::Numeric,
        10.5 * s,
        rgba(busiest_rgb, 255),
        TextAlign::Right,
        &busiest_txt,
    );

    // ---- Tile 3: RAM ----
    let ram = layout.ram_tile;
    draw_bento_card(canvas, ram, r, theme);
    let ram_top_cy = ram.y + 13.5 * s;
    canvas.draw_text(
        ram.x + pad_x,
        ram_top_cy - eh * 0.5,
        FontStyle::UiBold,
        eye_font,
        rgba(p.fg_subtle, 245),
        TextAlign::Left,
        "RAM",
    );
    let ram_used_txt = snap
        .ram_used_gb
        .filter(|v| v.is_finite())
        .map_or_else(|| "---".to_owned(), |g| format!("{g:.1} GB"));
    let (_, rvh) = Canvas::measure_text(FontStyle::Numeric, 13.0 * s, &ram_used_txt);
    canvas.draw_text(
        ram.right() - pad_x,
        ram_top_cy - rvh * 0.5,
        FontStyle::Numeric,
        13.0 * s,
        rgba(p.fg, 255),
        TextAlign::Right,
        &ram_used_txt,
    );
    let (free_txt, free_rgb) = match snap.ram_free_gb.filter(|v| v.is_finite()) {
        Some(f) => {
            let rgb = if f < 2.0 {
                p.danger
            } else if f < 4.0 {
                p.warn
            } else {
                p.fg_muted
            };
            (format!("{f:.1} GB"), rgb)
        }
        None => ("---".to_owned(), p.fg_subtle),
    };
    let (_, rslh) = Canvas::measure_text(FontStyle::Ui, sub_font, "System Free");
    let (_, rfh) = Canvas::measure_text(FontStyle::Numeric, sub_font, &free_txt);
    let ram_sub_cy = ram.bottom() - 12.0 * s;
    canvas.draw_text(
        ram.x + pad_x,
        ram_sub_cy - rslh * 0.5,
        FontStyle::Ui,
        sub_font,
        rgba(p.fg_muted, 230),
        TextAlign::Left,
        "System Free",
    );
    canvas.draw_text(
        ram.right() - pad_x,
        ram_sub_cy - rfh * 0.5,
        FontStyle::Numeric,
        sub_font,
        rgba(free_rgb, 245),
        TextAlign::Right,
        &free_txt,
    );

    // ---- Tile 4: Pipelines ----
    let pso = layout.pso_tile;
    draw_bento_card(canvas, pso, r, theme);
    let pso_top_cy = pso.y + 13.5 * s;
    canvas.draw_text(
        pso.x + pad_x,
        pso_top_cy - eh * 0.5,
        FontStyle::UiBold,
        eye_font,
        rgba(p.fg_subtle, 245),
        TextAlign::Left,
        "PIPELINES",
    );
    let pso_count = fmt_count(snap.pipelines_total);
    let (_, pvh) = Canvas::measure_text(FontStyle::Numeric, 13.0 * s, &pso_count);
    canvas.draw_text(
        pso.right() - pad_x,
        pso_top_cy - pvh * 0.5,
        FontStyle::Numeric,
        13.0 * s,
        rgba(p.fg, 255),
        TextAlign::Right,
        &pso_count,
    );
    let compiling = snap.pipelines_making > 0 || snap.pipelines_queued > 0;
    let (pso_dot, pso_status, pso_rgb) = if compiling {
        (
            p.warn,
            format!("{} making · {} queued", snap.pipelines_making, snap.pipelines_queued),
            p.warn,
        )
    } else {
        (p.ok, "Ready · 0 queued".to_owned(), p.fg_muted)
    };
    let pso_style = if compiling { FontStyle::Numeric } else { FontStyle::Ui };
    let (_, psh) = Canvas::measure_text(pso_style, sub_font, &pso_status);
    let pso_sub_cy = pso.bottom() - 12.0 * s;
    canvas.fill_circle(
        pso.x + pad_x + 3.0 * s,
        pso_sub_cy,
        2.5 * s,
        rgba(pso_dot, 255),
    );
    canvas.draw_text_ellipsis(
        pso.x + pad_x + 9.5 * s,
        pso_sub_cy - psh * 0.5,
        (pso.w - 2.0 * pad_x - 10.0 * s).max(20.0),
        pso_style,
        sub_font,
        rgba(pso_rgb, 245),
        &pso_status,
    );
}

fn paint_vram_card(
    canvas: &mut Canvas,
    vram: &VramInfo,
    layout: &HudLayout,
    theme: &GlassTheme,
) {
    let Some(card) = layout.vram_card else {
        return;
    };
    let Some(bar) = layout.vram_bar else {
        return;
    };
    let s = layout.scale;
    let p = &theme.palette;
    draw_bento_card(canvas, card, metrics::RADIUS_CARD * s, theme);

    let pad_x = 11.0 * s;
    let head_cy = card.y + 18.0 * s;

    // Header left: "VRAM" + optional "Target X.X G" micro-pill on shared center line.
    let eye_font = 9.5 * s;
    let (ew, eh) = Canvas::measure_text(FontStyle::UiBold, eye_font, "VRAM");
    canvas.draw_text(
        card.x + pad_x,
        head_cy - eh * 0.5,
        FontStyle::UiBold,
        eye_font,
        rgba(p.fg_subtle, 245),
        TextAlign::Left,
        "VRAM",
    );

    if let Some(target) = vram.target_bytes
        && target > 0
    {
        let t_txt = format!("Target {:.1}G", gb(target));
        let t_font = 9.0 * s;
        let (tw, th) = Canvas::measure_text(FontStyle::Numeric, t_font, &t_txt);
        let pill_w = tw + 11.0 * s;
        let pill_h = 16.0 * s;
        let pill = Rect::new(
            card.x + pad_x + ew + 7.0 * s,
            head_cy - pill_h * 0.5,
            pill_w,
            pill_h,
        );
        canvas.fill_rounded_rect(pill, pill_h * 0.5, theme.pill_rail_bg);
        canvas.stroke_rounded_rect(pill, pill_h * 0.5, 1.0, theme.border_card);
        canvas.draw_text(
            pill.x + pill.w * 0.5,
            pill.center_y() - th * 0.5,
            FontStyle::Numeric,
            t_font,
            rgba(p.fg_muted, 240),
            TextAlign::Center,
            &t_txt,
        );
    }

    // Header right: Used / Budget GB.
    let used_gb = gb(vram.used_bytes);
    let budget_gb = gb(vram.budget_bytes);
    let vram_rgb = p.fg;
    let usage_txt = format!("{used_gb:.1} / {budget_gb:.1} GB");
    let (_, uh) = Canvas::measure_text(FontStyle::Numeric, 12.5 * s, &usage_txt);
    canvas.draw_text(
        card.right() - pad_x,
        head_cy - uh * 0.5,
        FontStyle::Numeric,
        12.5 * s,
        rgba(vram_rgb, 255),
        TextAlign::Right,
        &usage_txt,
    );

    // Single-colour VRAM bar (total of the pool segments, in the metric blue)
    // with neutral Target & DXGI Budget tick markers.
    let used_frac: f32 = vram.bar_segments.iter().map(|&(f, _)| f.max(0.0)).sum();
    let fill = [(used_frac.clamp(0.0, 1.0), theme.metric)];
    let target_mark = vram.target_mark_frac.map(|f| (f, rgba(p.fg_muted, 220)));
    let budget_mark = vram.budget_mark_frac.map(|f| (f, rgba(p.fg, 245)));
    canvas.draw_segmented_bar(
        bar,
        &fill,
        theme.meter_track,
        theme.border_card,
        target_mark,
        budget_mark,
    );

    // 2-column compact pool legend grid (max 8 entries = 4 rows × 2 cols).
    let col_gap = 14.0 * s;
    let col_w = (card.w - 2.0 * pad_x - col_gap) * 0.5;
    let row_h = 17.0 * s;
    let name_font = 9.8 * s;
    let val_font = 9.8 * s;
    let elevated_np = vram.no_pool_elevated();

    for (idx, entry) in vram.pools.iter().take(8).enumerate() {
        let col = idx % 2;
        let row = idx / 2;
        let x0 = card.x + pad_x + col as f32 * (col_w + col_gap);
        let y0 = layout.vram_grid_top + row as f32 * row_h;
        let cy = y0 + row_h * 0.5;

        let warn_np = entry.is_no_pool && elevated_np;
        canvas.fill_circle(x0 + 3.2 * s, cy, 2.6 * s, rgba(theme.metric, 235));

        let size_txt = fmt_size_bytes(entry.bytes);
        let (sw, sh) = Canvas::measure_text(FontStyle::Numeric, val_font, &size_txt);
        canvas.draw_text(
            x0 + col_w,
            cy - sh * 0.5,
            FontStyle::Numeric,
            val_font,
            rgba(p.fg, 250),
            TextAlign::Right,
            &size_txt,
        );

        let label = if warn_np { "NoPool !" } else { entry.name.as_str() };
        let label_rgb = if warn_np {
            p.fg
        } else if entry.is_no_pool {
            p.fg_muted
        } else {
            p.text()
        };
        let (_, lh) = Canvas::measure_text(FontStyle::UiSemi, name_font, label);
        let name_x = x0 + 9.5 * s;
        let max_name_w = (col_w - 9.5 * s - sw - 6.0 * s).max(16.0);
        canvas.draw_text_ellipsis(
            name_x,
            cy - lh * 0.5,
            max_name_w,
            if warn_np { FontStyle::UiBold } else { FontStyle::UiSemi },
            name_font,
            rgba(label_rgb, 245),
            label,
        );
    }

    // Optional Shared GPU Memory spillover line.
    if let Some(sy) = layout.vram_shared_y {
        let div_y = sy - 3.0 * s;
        canvas.fill_hline(card.x + pad_x, div_y, card.w - 2.0 * pad_x, 1.0, theme.divider);
        let shared_rgb = p.fg_muted;
        let sh_font = 9.5 * s;
        let sh_txt = format!(
            "{:.1} / {:.1} GB",
            gb(vram.shared_used_bytes),
            gb(vram.shared_budget_bytes)
        );
        let (_, slh) = Canvas::measure_text(FontStyle::UiSemi, sh_font, "Shared GPU Memory");
        let (_, svh) = Canvas::measure_text(FontStyle::Numeric, sh_font, &sh_txt);
        let sh_cy = div_y + (card.bottom() - div_y) * 0.5;
        canvas.draw_text(
            card.x + pad_x,
            sh_cy - slh * 0.5,
            FontStyle::UiSemi,
            sh_font,
            rgba(shared_rgb, 245),
            TextAlign::Left,
            "Shared GPU Memory",
        );
        canvas.draw_text(
            card.right() - pad_x,
            sh_cy - svh * 0.5,
            FontStyle::Numeric,
            sh_font,
            rgba(p.fg, 255),
            TextAlign::Right,
            &sh_txt,
        );
    }
}

fn paint_framewarp_card(
    canvas: &mut Canvas,
    fw: &FrameWarpInfo,
    layout: &HudLayout,
    theme: &GlassTheme,
) {
    let Some(card) = layout.fw_card else {
        return;
    };
    let s = layout.scale;
    let p = &theme.palette;
    draw_bento_card(canvas, card, metrics::RADIUS_TILE * s, theme);

    let pad_x = 10.0 * s;
    let dot_rgb = if fw.active {
        p.ok
    } else if fw.ok {
        theme.accent_cool
    } else {
        p.warn
    };
    canvas.fill_circle(card.x + pad_x + 3.0 * s, card.center_y(), 2.6 * s, rgba(dot_rgb, 255));

    let font = 9.5 * s;
    let left_txt = format!("FRAME WARP · {}", fw.status_label);
    let (_, lh) = Canvas::measure_text(FontStyle::UiSemi, font, &left_txt);
    let right_limit = if let Some(ref detail) = fw.detail {
        let (dw, dh) = Canvas::measure_text(FontStyle::Numeric, font, detail);
        canvas.draw_text(
            card.right() - pad_x,
            card.center_y() - dh * 0.5,
            FontStyle::Numeric,
            font,
            rgba(p.fg, 245),
            TextAlign::Right,
            detail,
        );
        card.right() - pad_x - dw - 8.0 * s
    } else {
        card.right() - pad_x
    };

    let lx = card.x + pad_x + 9.5 * s;
    canvas.draw_text_ellipsis(
        lx,
        card.center_y() - lh * 0.5,
        (right_limit - lx).max(20.0),
        FontStyle::UiSemi,
        font,
        rgba(if fw.active { p.fg } else { p.fg_muted }, 245),
        &left_txt,
    );
}

// ============================================================================
// Formatting Helpers
// ============================================================================

fn gb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

fn fmt_size_bytes(bytes: u64) -> String {
    if bytes >= (1 << 30) {
        format!("{:.1} GB", gb(bytes))
    } else {
        format!("{} MB", bytes >> 20)
    }
}

fn fmt_fps(fps: f32) -> String {
    if fps >= 99.95 {
        format!("{fps:.0}")
    } else {
        format!("{fps:.1}")
    }
}

fn fmt_ms(ms: f32) -> String {
    if ms < 99.95 {
        format!("{ms:.1}")
    } else {
        format!("{ms:.0}")
    }
}

fn short_res(w: u32, h: u32) -> String {
    match (w, h) {
        (3840, 2160) => "4K".to_owned(),
        (2560, 1440) => "1440p".to_owned(),
        (3440, 1440) => "3440\u{00D7}1440".to_owned(),
        (1920, 1080) => "1080p".to_owned(),
        (1280, 720) => "720p".to_owned(),
        _ => format!("{w}\u{00D7}{h}"),
    }
}

fn fmt_count(n: u64) -> String {
    let raw = n.to_string();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (i, ch) in raw.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

// ============================================================================
// Tequila Glassmorphism Pipeline Compilation Progress HUD (Place::Top)
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PipelineProgress {
    pub(crate) made: u64,
    pub(crate) total: u64,
    pub(crate) fraction: f32,
    pub(crate) pressure: Option<String>,
}

/// Recognises the `pipeline::make::progress_panel` layout pushed to `Place::Top`.
pub(crate) fn is_pipeline_progress_panel(panel: &super::Panel) -> bool {
    parse_pipeline_progress(panel).is_some()
}

fn parse_pipeline_progress(panel: &super::Panel) -> Option<PipelineProgress> {
    let first = panel.rows.first()?;
    let title = first.spans.first()?.text.trim();
    if !title.eq_ignore_ascii_case("Compiling pipelines") {
        return None;
    }
    let count_str = first.spans.get(1)?.text.trim();
    let (made_s, total_s) = count_str.split_once('/')?;
    let made: u64 = made_s.trim().parse().ok()?;
    let total: u64 = total_s.trim().parse().ok()?;
    let fraction = if let Some(meter_row) = panel.rows.get(1)
        && let super::Band::Meter { parts, .. } = &meter_row.band
        && let Some(&(filled, _)) = parts.first()
    {
        (f32::from(filled) / f32::from(u16::MAX)).clamp(0.0, 1.0)
    } else if total == 0 {
        1.0
    } else {
        (made as f32 / total as f32).clamp(0.0, 1.0)
    };
    let pressure = panel
        .rows
        .get(2)
        .and_then(|r| r.spans.first())
        .map(|s| s.text.trim().to_owned())
        .filter(|s| !s.is_empty());
    Some(PipelineProgress { made, total, fraction, pressure })
}

#[derive(Clone)]
struct PipelineBackdropEntry {
    canvas_w: u32,
    canvas_h: u32,
    scale_bits: u32,
    has_pressure: bool,
    theme_name: &'static str,
    canvas: Canvas,
}

static PIPELINE_BACKDROP_CACHE: Mutex<Option<PipelineBackdropEntry>> = Mutex::new(None);

/// Releases cached pipeline-progress backdrop memory once warming hides.
pub(crate) fn clear_pipeline_backdrop_cache() {
    *PIPELINE_BACKDROP_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Renders the Tequila Glassmorphism pipeline compilation progress card for `Place::Top`.
pub(crate) fn render_pipeline_progress_for_output(
    panel: &super::Panel,
    out_w: u32,
    out_h: u32,
    dpi: u32,
    client_height: u32,
    theme: &GlassTheme,
) -> Option<(Canvas, u32)> {
    let prog = parse_pipeline_progress(panel)?;
    let has_pressure = prog.pressure.is_some();
    const PIPE_W: f32 = 436.0;
    let logical_h = if has_pressure { 98.0 } else { 74.0 };
    let (scale, inset) = compute_scale(PIPE_W, logical_h, out_w, out_h, dpi, client_height, 100)?;
    let s = |v: f32| v * scale;

    let pad = (SHADOW_PAD * scale).round();
    let sw = (PIPE_W * scale).round();
    let sh = (logical_h * scale).round();
    let canvas_w = ((sw + 2.0 * pad).round() as u32).min(out_w);
    let canvas_h = ((sh + 2.0 * pad).round() as u32).min(out_h);
    if canvas_w < 64 || canvas_h < 32 {
        return None;
    }

    let shell = Rect::new(pad, pad, sw, sh);
    let shell_r = 14.0 * scale;
    let scale_bits = scale.to_bits();
    let theme_name = theme.palette.name;

    // 1. Reuse or paint the static glass shell + Horizon Beam + Chrome Tequila logo + badge.
    let mut canvas = {
        let guard = PIPELINE_BACKDROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|e| {
                e.canvas_w == canvas_w
                    && e.canvas_h == canvas_h
                    && e.scale_bits == scale_bits
                    && e.has_pressure == has_pressure
                    && e.theme_name == theme_name
            })
            .map(|e| e.canvas.clone())
    }
    .unwrap_or_else(|| {
        let mut c = Canvas::new(canvas_w, canvas_h);
        let p = &theme.palette;

        c.drop_shadow_rounded_rect(
            shell,
            shell_r,
            10.0 * scale,
            3.0 * scale,
            theme.shadow_rgb,
            (theme.shadow_alpha * 0.85).min(0.65),
        );
        c.fill_rounded_rect_grad_v(shell, shell_r, theme.shell_top, theme.shell_bottom);
        c.fill_radial_glow(
            shell.x + 56.0 * scale,
            shell.y + 20.0 * scale,
            190.0 * scale,
            95.0 * scale,
            theme.glow_tl,
            shell,
            shell_r,
        );
        c.fill_radial_glow(
            shell.right() - 56.0 * scale,
            shell.y + 24.0 * scale,
            180.0 * scale,
            95.0 * scale,
            theme.glow_tr,
            shell,
            shell_r,
        );

        // Signature Tequila Chrome-Pink-Cobalt-Amber Horizon Beam along top edge.
        let beam_h = (2.4 * scale).max(2.0);
        let beam_rect = Rect::new(shell.x + 12.0 * scale, shell.y, shell.w - 24.0 * scale, beam_h);
        c.push_clip(beam_rect);
        c.fill_rounded_rect_stops_h(beam_rect, beam_h * 0.5, &theme.horizon_stops);
        c.pop_clip();

        // Crisp outer specular glass rim.
        c.stroke_glass_rect(
            shell,
            shell_r,
            (1.1 * scale).max(1.0),
            theme.border_outer,
            theme.top_sheen,
        );

        // Compact Chrome Tequila script logo + PIPELINES pill.
        let header_cy = shell.y + s(24.0);
        let logo_h = s(20.0);
        let logo_w = logo_h * (TEQUILA_LOGO_W as f32 / TEQUILA_LOGO_H as f32);
        let logo_rect = Rect::new(shell.x + s(13.0), header_cy - logo_h * 0.5, logo_w, logo_h);
        c.draw_premul_rgba_bilinear(
            logo_rect,
            TEQUILA_LOGO_W,
            TEQUILA_LOGO_H,
            tequila_logo_pixels(),
        );

        let tag_txt = "PIPELINES";
        let tag_font = s(9.0);
        let (ttw, tth) = Canvas::measure_text(FontStyle::Numeric, tag_font, tag_txt);
        let tag_w = ttw + s(12.0);
        let tag_h = s(16.0);
        let tag_rect = Rect::new(logo_rect.right() + s(8.0), header_cy - tag_h * 0.5, tag_w, tag_h);
        c.fill_rounded_rect(
            tag_rect,
            tag_h * 0.5,
            rgba(theme.accent_primary, if theme.is_light { 24 } else { 42 }),
        );
        c.stroke_rounded_rect(
            tag_rect,
            tag_h * 0.5,
            1.0,
            rgba(theme.accent_primary, if theme.is_light { 120 } else { 132 }),
        );
        c.draw_text(
            tag_rect.x + tag_rect.w * 0.5,
            tag_rect.center_y() - tth * 0.5,
            FontStyle::Numeric,
            tag_font,
            rgba(
                if theme.is_light { p.fg } else { blend(p.fg, theme.accent_primary, 0.25) },
                255,
            ),
            TextAlign::Center,
            tag_txt,
        );

        *PIPELINE_BACKDROP_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(PipelineBackdropEntry {
            canvas_w,
            canvas_h,
            scale_bits,
            has_pressure,
            theme_name,
            canvas: c.clone(),
        });
        c
    });

    // 2. Dynamic header readout: tabular `made / total` + right-aligned percentage pill.
    let p = &theme.palette;
    let header_cy = shell.y + s(24.0);
    let pct = (prog.fraction * 100.0).round().clamp(0.0, 100.0) as u32;
    let pct_txt = format!("{pct}%");
    let pct_font = s(10.5);
    let (ptw, pth) = Canvas::measure_text(FontStyle::Numeric, pct_font, &pct_txt);
    let pct_w = ptw + s(14.0);
    let pct_h = s(19.0);
    let pct_rect = Rect::new(shell.right() - s(13.0) - pct_w, header_cy - pct_h * 0.5, pct_w, pct_h);
    let pct_color = if has_pressure { p.warn } else { p.ok };
    canvas.fill_rounded_rect(
        pct_rect,
        pct_h * 0.5,
        rgba(pct_color, if theme.is_light { 28 } else { 42 }),
    );
    canvas.stroke_rounded_rect(
        pct_rect,
        pct_h * 0.5,
        1.0,
        rgba(pct_color, if theme.is_light { 130 } else { 145 }),
    );
    canvas.draw_text(
        pct_rect.x + pct_rect.w * 0.5,
        pct_rect.center_y() - pth * 0.5,
        FontStyle::Numeric,
        pct_font,
        rgba(if theme.is_light { p.fg } else { blend(p.fg, pct_color, 0.35) }, 255),
        TextAlign::Center,
        &pct_txt,
    );

    let count_txt = format!("{} / {}", fmt_count(prog.made), fmt_count(prog.total));
    let count_font = s(11.5);
    let (_, cth) = Canvas::measure_text(FontStyle::Numeric, count_font, &count_txt);
    canvas.draw_text(
        pct_rect.x - s(9.0),
        header_cy - cth * 0.5,
        FontStyle::Numeric,
        count_font,
        rgba(p.fg, 245),
        TextAlign::Right,
        &count_txt,
    );

    // 3. Sleek rounded Horizon-gradient progress bar.
    let bar_x = shell.x + s(13.0);
    let bar_w = shell.w - s(26.0);
    let bar_y = shell.y + s(46.0);
    let bar_h = s(10.0).max(5.0);
    let bar_rect = Rect::new(bar_x, bar_y, bar_w, bar_h);
    let bar_r = bar_h * 0.5;
    canvas.fill_rounded_rect(
        bar_rect,
        bar_r,
        rgba(if theme.is_light { p.border } else { p.bg }, if theme.is_light { 90 } else { 185 }),
    );
    canvas.stroke_rounded_rect(bar_rect, bar_r, 1.0, theme.border_outer);

    let fill_w = (bar_w * prog.fraction).round();
    if fill_w >= 2.0 {
        let clip_rect = Rect::new(bar_x, bar_y, fill_w.min(bar_w), bar_h);
        canvas.push_clip(clip_rect);
        canvas.fill_rounded_rect_stops_h(bar_rect, bar_r, &theme.horizon_stops);
        // Subtle specular sheen across the upper half of the filled bar.
        let sheen = Rect::new(bar_x, bar_y, fill_w.min(bar_w), (bar_h * 0.45).max(1.0));
        canvas.fill_rounded_rect(sheen, bar_r, rgba([255, 255, 255], 44));
        canvas.pop_clip();
    }

    // 4. Optional amber warning pill when memory pressure throttles compile workers.
    if let Some(ref msg) = prog.pressure {
        let warn_rect = Rect::new(bar_x, bar_rect.bottom() + s(8.0), bar_w, s(22.0));
        canvas.fill_rounded_rect(
            warn_rect,
            s(6.0),
            rgba(p.warn, if theme.is_light { 26 } else { 36 }),
        );
        canvas.stroke_rounded_rect(
            warn_rect,
            s(6.0),
            1.0,
            rgba(p.warn, if theme.is_light { 120 } else { 130 }),
        );
        let wf = s(10.0);
        let (_, wh) = Canvas::measure_text(FontStyle::UiSemi, wf, msg);
        canvas.draw_text(
            warn_rect.x + s(9.0),
            warn_rect.center_y() - wh * 0.5,
            FontStyle::UiSemi,
            wf,
            rgba(if theme.is_light { p.fg } else { blend(p.fg, p.warn, 0.35) }, 255),
            TextAlign::Left,
            msg,
        );
    }

    Some((canvas, inset))
}

// ============================================================================
// Unit Tests & Side-by-Side Visual Preview Generator
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::advisor::{GpuFix, Usage, VramFix};
    use crate::overlay::theme::OverlayPalette;

    fn synthetic_frametimes(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let base = 16.4 + ((i as f32 * 0.27).sin() * 1.1) + ((i as f32 * 0.71).cos() * 0.6);
                match i {
                    28 => 38.5,
                    29 => 24.0,
                    67 => 54.2,
                    68 => 27.5,
                    96 => 35.8,
                    _ => base,
                }
            })
            .collect()
    }

    fn sample_snapshot(mode: HudMode) -> PerfSnapshot {
        let pools = vec![
            (Pool::Streamed, 4_617 << 20),
            (Pool::Textures, 2_458 << 20),
            (Pool::AliasPool, 1_536 << 20),
            (Pool::RayTracing, 1_229 << 20),
            (Pool::Copies, 922 << 20),
            (Pool::Geometry, 614 << 20),
            (Pool::FedHeap, 180 << 20),
            (Pool::FrameGen, 410 << 20),
            (Pool::Bind, 42 << 20),
        ];
        let named_total: u64 = pools.iter().map(|&(_, b)| b).sum::<u64>() + (320 << 20);
        let used = named_total + (840 << 20);
        let vram = VramInfo::from_live(
            used,
            Some(13_824 << 20),
            16_384 << 20,
            0,
            16_384 << 20,
            pools,
            320 << 20,
            named_total,
        );
        let times = synthetic_frametimes(120);
        PerfSnapshot {
            mode,
            fps: Some(58.6),
            frame_ms: Some(17.1),
            jitter_ms: compute_jitter_ms(&times),
            fg_shown_fps: Some(117.2),
            fg_backend: Some("DLSS".to_owned()),
            fg_multiplier: Some(2.0),
            frame_times_ms: times,
            low_1pct_ms: Some(21.4),
            low_01pct_ms: Some(27.8),
            longest_ms: Some(54.2),
            render_size: Some((2560, 1440)),
            output_size: Some((3840, 2160)),
            upscaler: Some("DLSS".to_owned()),
            upscaler_preset: Some("K".to_owned()),
            ray_reconstruction: true,
            neural_rendering: false,
            rt_active: true,
            hdr_active: true,
            reflex_label: Some("Reflex".to_owned()),
            console_profile: "XSX",
            build_version: "0.3.0",
            limiter: Some(LimiterInfo::from_diagnosis(&Diagnosis::GpuBound {
                busy: 96.0,
                fix: GpuFix::Resolution,
            })),
            gpu_busy_pct: Some(96.0),
            gpu_copied_mb: Some(14.0),
            gpu_clock_mhz: None,
            gpu_power_w: None,
            gpu_temp_c: None,
            cpu_game_pct: Some(34.0),
            cpu_pc_pct: Some(46.0),
            cpu_busiest_pct: Some(84.0),
            ram_used_gb: Some(9.4),
            ram_free_gb: Some(18.2),
            vram: Some(vram),
            pipelines_total: 4_821,
            pipelines_making: 0,
            pipelines_queued: 0,
            framewarp: Some(FrameWarpInfo::from_stats(FrameWarpStats {
                state: WarpState::Active,
                with_fg: true,
                gpu_us: 120,
                age_ms: 18.4,
                warp_deg: 1.4,
            })),
        }
    }

    #[test]
    fn simple_and_full_layouts_fit_all_resolutions_and_scales_without_overlap() {
        let theme = GlassTheme::from_palette(OverlayPalette::SUNSET);
        for mode in [HudMode::Simple, HudMode::Full] {
            let snap = sample_snapshot(mode);
            for (w, h, dpi) in [
                (1280u32, 720u32, 96u32),
                (1920, 1080, 96),
                (2560, 1440, 120),
                (3440, 1440, 120),
                (3840, 2160, 144),
                (3840, 2160, 96),
            ] {
                for percent in [75u32, 100, 125, 150, 200] {
                    let (canvas, layout) =
                        render_perf_hud_with_layout(&snap, w, h, dpi, h, percent, &theme)
                            .unwrap_or_else(|| {
                                panic!("HUD {mode:?} must fit {w}x{h} @ {dpi}dpi {percent}%")
                            });
                    assert!(
                        canvas.width + layout.inset <= w && canvas.height + layout.inset <= h,
                        "{mode:?} {w}x{h} {percent}% overflows: {}x{} + inset {}",
                        canvas.width,
                        canvas.height,
                        layout.inset
                    );
                    // Non-empty painted glass with transparent shadow corner.
                    assert_eq!(canvas.pixels[0][3], 0, "outer corner must stay transparent");
                    let mid = canvas.pixels[((canvas.height / 2) * canvas.width + canvas.width / 2) as usize];
                    assert!(mid[3] > 170, "glass body must maintain rich readability");

                    // Vertical non-overlap invariants.
                    assert!(layout.header.bottom() < layout.hero_card.y);
                    assert!(layout.plot_rect.bottom() <= layout.hero_card.bottom());
                    for pair in layout.low_tiles.windows(2) {
                        assert!(pair[0].right() <= pair[1].x);
                    }
                    if mode == HudMode::Simple {
                        assert!(layout.hero_card.bottom() < layout.low_tiles[0].y);
                        assert!(layout.low_tiles[0].bottom() < layout.simple_footer.y);
                        assert!(layout.simple_footer.bottom() <= layout.shell.bottom());
                    } else {
                        assert!(layout.hero_card.bottom() < layout.limiter_card.y);
                        assert!(layout.limiter_card.bottom() < layout.gpu_tile.y);
                        assert!(layout.gpu_tile.right() < layout.cpu_tile.x);
                        assert!(layout.gpu_tile.bottom() < layout.ram_tile.y);
                        assert!(layout.ram_tile.right() < layout.pso_tile.x);
                        let vram = layout.vram_card.expect("vram card present");
                        assert!(layout.ram_tile.bottom() < vram.y);
                        let fw = layout.fw_card.expect("framewarp card present");
                        assert!(vram.bottom() < fw.y);
                        assert!(fw.bottom() <= layout.shell.bottom());
                    }
                }
            }
        }
        // Impossibly tiny outputs refuse cleanly without panicking.
        assert!(
            render_perf_hud_with_layout(&sample_snapshot(HudMode::Full), 320, 200, 96, 200, 100, &theme)
                .is_none()
        );
    }

    #[test]
    fn renders_cleanly_across_all_theme_presets_and_elevated_no_pool_warning() {
        let mut snap = sample_snapshot(HudMode::Full);
        snap.limiter = Some(LimiterInfo::from_diagnosis(&Diagnosis::VramFull {
            usage: Some(Usage {
                used: 16_800 << 20,
                budget: 16_000 << 20,
            }),
            fix: VramFix::TextureDetail,
        }));
        snap.pipelines_making = 2;
        snap.pipelines_queued = 14;
        let pools = vec![
            (Pool::Streamed, 5_000 << 20),
            (Pool::Textures, 3_000 << 20),
            (Pool::RayTracing, 2_000 << 20),
        ];
        let named = 10_000 << 20;
        let used = 16_800 << 20;
        let vram = VramInfo::from_live(
            used,
            Some(14_000 << 20),
            16_000 << 20,
            1_400 << 20,
            16_000 << 20,
            pools,
            0,
            named,
        );
        assert!(vram.no_pool_elevated(), "6.8 GB NoPool must trigger elevated warning");
        assert!(vram.budget_mark_frac.is_some(), "over-budget must draw DXGI budget tick");
        snap.vram = Some(vram);

        for preset in ["sunset", "ember", "obsidian", "paper", "zinc", "chalk", "ink"] {
            let theme = GlassTheme::from_palette(OverlayPalette::parse(preset));
            let (canvas, _) =
                render_perf_hud_with_layout(&snap, 1920, 1080, 96, 1080, 100, &theme)
                    .unwrap_or_else(|| panic!("preset {preset} failed"));
            assert!(canvas.width > 0 && canvas.height > 0);
        }
    }

    #[test]
    fn backdrop_cache_reuses_and_clears_cleanly() {
        clear_backdrop_cache();
        let theme = GlassTheme::from_palette(OverlayPalette::SUNSET);
        let snap = sample_snapshot(HudMode::Full);
        let (c1, _) = render_perf_hud_with_layout(&snap, 1920, 1080, 96, 1080, 100, &theme).unwrap();
        let (c2, _) = render_perf_hud_with_layout(&snap, 1920, 1080, 96, 1080, 100, &theme).unwrap();
        assert_eq!(c1.width, c2.width);
        assert_eq!(c1.height, c2.height);
        assert_eq!(c1.pixels, c2.pixels);
        {
            let cache = PERF_BACKDROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!cache.is_empty());
        }
        clear_backdrop_cache();
        {
            let cache = PERF_BACKDROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            assert!(cache.is_empty());
        }
    }

    #[test]
    fn buffer_footprint_stays_compact_even_at_4k() {
        let theme = GlassTheme::from_palette(OverlayPalette::SUNSET);
        let (simple_4k, _) = render_perf_hud_with_layout(
            &sample_snapshot(HudMode::Simple),
            3840,
            2160,
            144,
            2160,
            100,
            &theme,
        )
        .unwrap();
        let (full_4k, _) = render_perf_hud_with_layout(
            &sample_snapshot(HudMode::Full),
            3840,
            2160,
            144,
            2160,
            100,
            &theme,
        )
        .unwrap();
        let simple_mb = (simple_4k.pixels.len() * 4) as f64 / (1024.0 * 1024.0);
        let full_mb = (full_4k.pixels.len() * 4) as f64 / (1024.0 * 1024.0);
        assert!(simple_mb < 1.2, "Simple 4K buffer too large: {simple_mb:.2} MB");
        assert!(full_mb < 3.0, "Full 4K buffer too large: {full_mb:.2} MB");
    }

    #[test]
    fn tequila_f9_leaves_clean_room_for_advisor_alerts_and_zero_work_when_off() {
        let theme = GlassTheme::from_palette(OverlayPalette::SUNSET);
        for (w, h, dpi) in [(1280u32, 720u32, 96u32), (1920, 1080, 96), (2560, 1440, 120), (3840, 2160, 144)] {
            for mode in [HudMode::Simple, HudMode::Full] {
                let snap = sample_snapshot(mode);
                let (canvas, layout) =
                    render_perf_hud_with_layout(&snap, w, h, dpi, h, 100, &theme).unwrap();
                let corner_right = layout.inset + canvas.width;
                let corner_bottom = layout.inset + canvas.height;
                // F9 stays compact in the top-left corner (< 35% of screen width at 100% scale),
                // leaving ample horizontal room beside it for Place::Alert banners.
                assert!(
                    corner_right < (w * 35) / 100,
                    "{mode:?} {w}x{h}: corner_right={corner_right} too wide for alerts"
                );
                assert!(
                    corner_bottom < h,
                    "{mode:?} {w}x{h}: corner_bottom={corner_bottom} exceeds screen height {h}"
                );
            }
        }
        // Closing F9 (`Size::Off`) leaves zero work on `perf::panel_open()`.
        assert_eq!(crate::overlay::perf::Size::of(0), crate::overlay::perf::Size::Off);
    }

    fn encode_png_rgb(width: u32, height: u32, rgb: &[[u8; 3]]) -> Vec<u8> {
        let mut raw = Vec::with_capacity((width as usize * 3 + 1) * height as usize);
        for y in 0..height as usize {
            raw.push(0);
            for &[r, g, b] in &rgb[y * width as usize..(y + 1) * width as usize] {
                raw.extend_from_slice(&[r, g, b]);
            }
        }
        let mut compressed = vec![0u8; raw.len() + raw.len() / 100 + 64];
        let (zdata, rc) = zlib_rs::compress_slice(
            &mut compressed,
            &raw,
            zlib_rs::DeflateConfig::default(),
        );
        assert_eq!(rc, zlib_rs::ReturnCode::Ok, "zlib compress failed");
        let zlen = zdata.len();
        compressed.truncate(zlen);

        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if (crc & 1) != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(tag);
            out.extend_from_slice(data);
            let crc = crc32(&out[start..]);
            out.extend_from_slice(&crc.to_be_bytes());
        }

        let mut png = Vec::with_capacity(compressed.len() + 64);
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        push_chunk(&mut png, b"IHDR", &ihdr);
        push_chunk(&mut png, b"IDAT", &compressed);
        push_chunk(&mut png, b"IEND", &[]);
        png
    }

    /// Generates a crisp side-by-side preview PNG (Simple Mode + Full Mode +
    /// VRAM-warning/compiling Full Mode over a Vice-City twilight scene) when
    /// `TEQUILA_F9_PREVIEW_OUT` is set.
    #[test]
    fn render_side_by_side_f9_preview_png_when_requested() {
        let Some(out_path) = std::env::var_os("TEQUILA_F9_PREVIEW_OUT") else {
            return;
        };
        let (w, h) = (1560u32, 780u32);
        let mut scene = Canvas::new(w, h);
        // Moody Vice-City twilight backdrop so glass translucency & shadows pop.
        scene.fill_rounded_rect_grad_v(
            Rect::new(0.0, 0.0, w as f32, h as f32),
            0.0,
            [11, 18, 42, 255],
            [26, 15, 46, 255],
        );
        let full_rect = Rect::new(0.0, 0.0, w as f32, h as f32);
        scene.fill_radial_glow(w as f32 * 0.18, h as f32 * 0.35, 520.0, 260.0, [255, 110, 176, 108], full_rect, 0.0);
        scene.fill_radial_glow(w as f32 * 0.52, h as f32 * 0.72, 560.0, 260.0, [56, 132, 246, 86], full_rect, 0.0);
        scene.fill_radial_glow(w as f32 * 0.84, h as f32 * 0.42, 500.0, 260.0, [255, 168, 76, 94], full_rect, 0.0);

        // Subtle horizon skyline band along the lower third.
        let horizon = 530.0f32;
        scene.fill_rounded_rect_grad_v(
            Rect::new(0.0, horizon, w as f32, h as f32 - horizon),
            0.0,
            [10, 17, 36, 255],
            [5, 8, 18, 255],
        );
        for (bx, bh, bw) in [
            (30.0, 130.0, 74.0),
            (118.0, 195.0, 90.0),
            (460.0, 160.0, 82.0),
            (940.0, 175.0, 86.0),
            (1320.0, 210.0, 96.0),
            (1432.0, 150.0, 88.0),
        ] {
            scene.fill_rounded_rect(Rect::new(bx, horizon - bh, bw, bh), 2.0, [9, 15, 34, 235]);
            scene.fill_hline(bx + 4.0, horizon - bh + 2.0, bw - 8.0, 2.0, [255, 116, 190, 130]);
        }

        let theme = GlassTheme::from_palette(OverlayPalette::SUNSET);

        // Column 1: Simple / Compact Mode (top) + Stress/Native 4K Simple Mode (below).
        let simple_dlss = sample_snapshot(HudMode::Simple);
        let (c_simple, _) =
            render_perf_hud_with_layout(&simple_dlss, 1920, 1080, 96, 1080, 100, &theme).unwrap();

        let mut simple_native = sample_snapshot(HudMode::Simple);
        simple_native.fps = Some(46.2);
        simple_native.frame_ms = Some(21.6);
        simple_native.fg_shown_fps = None;
        simple_native.fg_backend = None;
        simple_native.fg_multiplier = None;
        simple_native.render_size = Some((3840, 2160));
        simple_native.output_size = Some((3840, 2160));
        simple_native.upscaler = None;
        simple_native.upscaler_preset = None;
        simple_native.limiter = Some(LimiterInfo::from_diagnosis(&Diagnosis::CpuBound {
            busy: 74.0,
            frame_generation: false,
        }));
        let (c_simple2, _) =
            render_perf_hud_with_layout(&simple_native, 1920, 1080, 96, 1080, 100, &theme).unwrap();

        // Column 2: Full Diagnostic Mode (healthy DLSS K + FG 2x + RT + RR + HDR10 + FW).
        let full_healthy = sample_snapshot(HudMode::Full);
        let (c_full, _) =
            render_perf_hud_with_layout(&full_healthy, 1920, 1080, 96, 1080, 100, &theme).unwrap();

        // Column 3: Full Diagnostic Mode under heavy VRAM + NoPool! + Shader Compile pressure.
        let mut full_stress = sample_snapshot(HudMode::Full);
        let stress_times: Vec<f32> = (0..120)
            .map(|i| {
                let base = 28.4 + ((i as f32 * 0.31).sin() * 2.4) + ((i as f32 * 0.77).cos() * 1.4);
                match i {
                    22 => 49.5,
                    58 => 68.4,
                    59 => 41.0,
                    91 => 56.2,
                    _ => base,
                }
            })
            .collect();
        full_stress.fps = Some(34.8);
        full_stress.frame_ms = Some(28.7);
        full_stress.jitter_ms = compute_jitter_ms(&stress_times);
        full_stress.frame_times_ms = stress_times;
        full_stress.low_1pct_ms = Some(43.8);
        full_stress.low_01pct_ms = Some(58.6);
        full_stress.longest_ms = Some(68.4);
        full_stress.fg_shown_fps = None;
        full_stress.fg_backend = None;
        full_stress.fg_multiplier = None;
        full_stress.render_size = Some((3840, 2160));
        full_stress.output_size = Some((3840, 2160));
        full_stress.upscaler = Some("DLSS".to_owned());
        full_stress.upscaler_preset = Some("M".to_owned());
        full_stress.ray_reconstruction = false;
        full_stress.neural_rendering = true;
        full_stress.framewarp = None;
        full_stress.cpu_game_pct = Some(48.0);
        full_stress.cpu_pc_pct = Some(62.0);
        full_stress.cpu_busiest_pct = Some(95.0);
        full_stress.gpu_busy_pct = Some(99.0);
        full_stress.gpu_copied_mb = Some(31.0);
        full_stress.pipelines_making = 2;
        full_stress.pipelines_queued = 14;
        full_stress.limiter = Some(LimiterInfo::from_diagnosis(&Diagnosis::VramFull {
            usage: Some(Usage {
                used: 16_700 << 20,
                budget: 16_000 << 20,
            }),
            fix: VramFix::TextureDetail,
        }));
        let stress_pools = vec![
            (Pool::Streamed, 5_100 << 20),
            (Pool::Textures, 2_800 << 20),
            (Pool::AliasPool, 1_750 << 20),
            (Pool::RayTracing, 1_450 << 20),
            (Pool::Copies, 980 << 20),
            (Pool::Geometry, 720 << 20),
        ];
        let stress_named = 13_100 << 20;
        full_stress.vram = Some(VramInfo::from_live(
            16_700 << 20,
            Some(14_200 << 20),
            16_000 << 20,
            1_430 << 20,
            16_000 << 20,
            stress_pools,
            300 << 20,
            stress_named,
        ));
        let (c_stress, _) =
            render_perf_hud_with_layout(&full_stress, 1920, 1080, 96, 1080, 100, &theme).unwrap();

        // Column labels along the top.
        let hdr_color = [215, 228, 250, 235];
        scene.draw_text(52.0, 24.0, FontStyle::UiBold, 13.0, hdr_color, TextAlign::Left, "SIMPLE / COMPACT MODE (DLSS + NATIVE)");
        scene.draw_text(520.0, 24.0, FontStyle::UiBold, 13.0, hdr_color, TextAlign::Left, "FULL DIAGNOSTIC MODE (4K DLSS K · FG 2x · FW)");
        scene.draw_text(1030.0, 24.0, FontStyle::UiBold, 13.0, hdr_color, TextAlign::Left, "FULL MODE · VRAM / NOPOOL / PSO STRESS");

        c_simple.composite_onto(&mut scene, 42, 54);
        c_simple2.composite_onto(&mut scene, 42, 332);
        c_full.composite_onto(&mut scene, 510, 54);
        c_stress.composite_onto(&mut scene, 1020, 54);

        let rgb = scene.composite_over_rgb([0, 0, 0]);
        let png = encode_png_rgb(w, h, &rgb);
        let path = std::path::PathBuf::from(out_path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create preview dir");
        }
        std::fs::write(&path, png).expect("write preview PNG");
        assert!(path.is_file());
    }

    #[test]
    fn pipeline_progress_card_renders_cleanly_with_and_without_pressure() {
        use crate::overlay::{Band, Panel, Row, Span, Tone};

        let make_panel = |made: u64, total: u64, pressure: Option<&str>| {
            let filled = if total == 0 {
                u16::MAX
            } else {
                (made * u64::from(u16::MAX) / total) as u16
            };
            let mut rows = vec![
                Row {
                    band: Band::Plain,
                    spans: vec![
                        Span { column: 0, text: "Compiling pipelines".into(), tone: Tone::Text },
                        Span { column: 28, text: format!("{made} / {total}"), tone: Tone::Value },
                    ],
                },
                Row {
                    band: Band::Meter { parts: vec![(filled, [255, 116, 190])], mark: None, thick: 4 },
                    spans: Vec::new(),
                },
            ];
            if let Some(msg) = pressure {
                rows.push(Row {
                    band: Band::Plain,
                    spans: vec![Span { column: 0, text: msg.into(), tone: Tone::Value }],
                });
            }
            Panel { columns: 40, rows }
        };

        let theme = GlassTheme::from_palette(OverlayPalette::SUNSET);
        let plain = make_panel(1420, 1890, None);
        assert!(is_pipeline_progress_panel(&plain));
        let (c_plain, inset_plain) =
            render_pipeline_progress_for_output(&plain, 1920, 1080, 96, 1080, &theme).unwrap();
        assert!(c_plain.width >= 400 && c_plain.height >= 70 && inset_plain > 0);

        let pressured = make_panel(412, 1890, Some("Low available RAM - up to 2 workers"));
        let (c_warn, _) =
            render_pipeline_progress_for_output(&pressured, 3840, 2160, 144, 2160, &theme).unwrap();
        assert!(c_warn.height > c_plain.height);
        clear_pipeline_backdrop_cache();

        if let Ok(out_path) = std::env::var("TEQUILA_PIPELINE_PREVIEW_PNG") {
            let (w, h) = (1020u32, 320u32);
            let mut scene = Canvas::new(w, h);
            scene.fill_rounded_rect_grad_v(
                Rect::new(0.0, 0.0, w as f32, h as f32),
                0.0,
                [14, 22, 42, 255],
                [8, 13, 26, 255],
            );
            let (c1, _) =
                render_pipeline_progress_for_output(&plain, 1920, 1080, 96, 1080, &theme).unwrap();
            let (c2, _) =
                render_pipeline_progress_for_output(&pressured, 1920, 1080, 96, 1080, &theme).unwrap();
            scene.draw_text(
                36.0,
                18.0,
                FontStyle::UiBold,
                13.0,
                [215, 228, 250, 235],
                TextAlign::Left,
                "TEQUILA GLASSMORPHISM PIPELINE WARMING HUD (NORMAL + MEMORY PRESSURE)",
            );
            c1.composite_onto(&mut scene, 36, 50);
            c2.composite_onto(&mut scene, 36, 168);
            let rgb = scene.composite_over_rgb([0, 0, 0]);
            let png = encode_png_rgb(w, h, &rgb);
            std::fs::write(&out_path, png).expect("write pipeline preview PNG");
        }
    }
}
