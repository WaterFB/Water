use super::*;

// Older runtimes accept these Full and Fast spellings too. Balanced needs
// a newer runtime and must never silently run a different preparation mode.
pub(super) fn prepare_args(mode: &str) -> &'static [&'static str] {
    match mode {
        "fast" => &[],
        "balanced" => &["--prepare-mode", "balanced"],
        _ => &["--pipelines"],
    }
}

pub(super) fn append_action_args(
    child: &mut Command,
    config: &Config,
    kind: Kind,
    translate: bool,
) {
    match kind {
        Kind::Play => {} // Already built by prepare_command.
        Kind::Shaders => {
            crate::platform::prepare(child, config, translate);
            child.args(prepare_args(&config.launch.prepare_mode));
        }
        Kind::Profile => {
            child.arg("nvprofile");
        }
    }
}

pub(super) fn unsupported_preparation(lower: &str) -> bool {
    (lower.contains("--prepare-mode") && lower.contains("unexpected argument"))
        || (lower.contains("prepare-shaders")
            && (lower.contains("unrecognized subcommand")
                || lower.contains("unknown command")
                || lower.contains("unexpected argument")
                || lower.contains("unknown subcommand")))
}

// A portable config may have been created on an RTX machine. Only
// change this launch, preserving the saved choices for that PC.
pub(super) fn configure_for_vendor(
    config: &mut Config,
    kind: Kind,
    vendor_id: Option<u32>,
) -> Result<bool> {
    let nvidia = vendor_id == Some(0x10de);
    ensure!(
        kind != Kind::Profile || nvidia,
        "NVIDIA profile requires an NVIDIA GPU."
    );
    if !nvidia {
        config.launch.use_mfg_unlocker = false;
        config.launch.dlss_int8 = "off".into();
        config.launch.dlss_preset = DEFAULT.into();
    }
    Ok(nvidia)
}

/// Dedicated memory under which a card is below the title's 8 GB minimum
/// (8 GB cards report a little under 8 GiB; 6 GB cards about 5.8 GiB).
const LOW_VRAM_BYTES: usize = 7_500 << 20;
/// The most Water asks the title's streaming categories to keep on such a
/// card: a fifth of its memory, never more than 1 GiB. The engine's own
/// automatic target is a third of the card budget (about 1.7 GB on a 6 GB card).
/// Do not go lower: the target scales the title's streamed texture and geometry
/// category budgets, so a lower one lowers their detail level caps.
const LOW_VRAM_STREAM_BUDGET_MOST: u64 = 1024 << 20;
/// Top block size in MiB for the placed-texture allocator on such a card. The
/// engine picks 32 MiB on tight budgets; each size pool can keep one spare
/// block and compaction waits for two to three blocks of slack, so smaller
/// blocks strand less free space in the texture heaps without changing mips.
/// 8 MiB is the smallest block the engine accepts.
pub(super) const LOW_VRAM_TEX_BLOCK_MB: &str = "8";
/// Room copies leave under four fifths of the card budget
/// (`LARP_COPY_ADMIT_RESERVE_MB`). The old Water low-VRAM launcher used
/// 1600 MB on 6 GB cards: title memory copies go to PC memory sooner, leaving
/// card memory for textures and targets.
pub(super) const LOW_VRAM_COPY_ADMIT_RESERVE_MB: &str = "1600";
/// Emptied shared ray-tracing slabs kept for reuse (`LARP_RT_SPARE_SLABS`).
/// On a 6 GB card keep none, so idle slabs return to the budget at once.
pub(super) const LOW_VRAM_RT_SPARE_SLABS: &str = "0";
/// Upscaler sharpening strength for a low-VRAM Play launch when the player did
/// not choose one. It runs on the upscaled picture (AMD RCAS), takes no extra
/// video memory, and offsets the softer look of coarser streamed textures and
/// the lower render size. A player's own choice in settings.ini always wins.
pub(super) const LOW_VRAM_SHARPENING: &str = "0.3";
/// List translator scheduling for a low-VRAM Play launch, matching VODKA
/// 0.8.0's list defaults: demand-driven priority instead of steady
/// above-normal, early priority for required work, largest-first dispatch and
/// yielding at one-chunk boundaries. These cut `thin_wait` on CPU-bound CPUs
/// without changing picture quality.
pub(super) const LOW_VRAM_THIN_PRIORITY: &str = "demand";
pub(super) const LOW_VRAM_THIN_EARLY_PRIORITY: &str = "1";
pub(super) const LOW_VRAM_THIN_LARGEST_FIRST: &str = "1";
pub(super) const LOW_VRAM_THIN_QUANTUM: &str = "1";
/// Engine switches for a low-VRAM Play launch: title queue submission runs on
/// the layer's submit thread, the job-system CPU hooks stay on with mods
/// loaded, and mip host textures are made on the detiling worker. These cut
/// main-thread waits without changing picture quality.
pub(super) const LOW_VRAM_SUBMIT_AHEAD: &str = "1";
pub(super) const LOW_VRAM_MODS_KEEP_JOB_HOOKS: &str = "1";
pub(super) const LOW_VRAM_MIPS_PRECREATE: &str = "1";
/// Thread placement for a low-VRAM Play launch: full soft CPU-set placement
/// gives the title's serial tick and render threads separate physical cores
/// and keeps background workers off them, reducing contention on 6-core CPUs.
/// It changes no picture setting and no video memory use.
pub(super) const LOW_VRAM_SMT_POLICY: &str = "full";
/// True when the card's dedicated memory is known and below the title's 8 GB
/// minimum.
pub(super) fn low_vram_card(vram_bytes: Option<usize>) -> bool {
    vram_bytes.is_some_and(|bytes| bytes > 0 && bytes < LOW_VRAM_BYTES)
}

/// Water: lowers the engine's streaming category target on cards below the
/// title's 8 GB minimum, unless the player set a stream budget. The title
/// then lowers the level caps of its streamed texture and geometry categories,
/// which lowers the `Streamed` and `Geometry` pools on the card. The native
/// total pool stays, so required loads and map screens still fit. Only this
/// launch changes; the saved settings stay as the player chose. Returns the
/// target in MB when it applied.
pub(super) fn tune_low_vram(
    config: &mut Config,
    kind: Kind,
    vram_bytes: Option<usize>,
) -> Option<u64> {
    if kind != Kind::Play || config.launch.stream_budget.is_some() {
        return None;
    }
    if !low_vram_card(vram_bytes) {
        return None;
    }
    let vram = vram_bytes? as u64;
    let target = (vram / 5).min(LOW_VRAM_STREAM_BUDGET_MOST) & !0xFFFF;
    let mb = target >> 20;
    if mb == 0 {
        return None;
    }
    config.launch.stream_budget = Some(mb);
    Some(mb)
}

/// Water: the extra engine settings of a Play launch on a low-VRAM card that
/// do not lower texture or geometry detail: smaller texture heap blocks,
/// tighter copy placement, no spare ray-tracing slabs, list translator
/// scheduling, queue submission on the layer's submit thread, keeping the
/// job-system CPU hooks with mods loaded, mip textures made on the detiling
/// worker, full thread placement, and a little more upscaler sharpening when
/// the player has not set a strength.
/// They do not depend on whether `tune_low_vram` set the stream budget, so a
/// player's own stream budget still gets them. Returns true when the
/// sharpening setting was applied.
pub(super) fn apply_low_vram_env(child: &mut Command, kind: Kind, config: &Config) -> bool {
    if kind != Kind::Play {
        return false;
    }
    child.env("LARP_TEX_BLOCK_MB", LOW_VRAM_TEX_BLOCK_MB);
    child.env("LARP_COPY_ADMIT_RESERVE_MB", LOW_VRAM_COPY_ADMIT_RESERVE_MB);
    child.env("LARP_RT_SPARE_SLABS", LOW_VRAM_RT_SPARE_SLABS);
    child.env("LARP_THIN_PRIORITY", LOW_VRAM_THIN_PRIORITY);
    child.env("LARP_THIN_EARLY_PRIORITY", LOW_VRAM_THIN_EARLY_PRIORITY);
    child.env("LARP_THIN_LARGEST_FIRST", LOW_VRAM_THIN_LARGEST_FIRST);
    child.env("LARP_THIN_QUANTUM", LOW_VRAM_THIN_QUANTUM);
    child.env("LARP_SUBMIT_AHEAD", LOW_VRAM_SUBMIT_AHEAD);
    child.env("LARP_MODS_KEEP_JOB_HOOKS", LOW_VRAM_MODS_KEEP_JOB_HOOKS);
    child.env("LARP_MIPS_PRECREATE", LOW_VRAM_MIPS_PRECREATE);
    child.env("LARP_SMT_POLICY", LOW_VRAM_SMT_POLICY);
    let chosen = config.paths.data_dir.is_absolute()
        && settings::load(&config.paths.data_dir)
            .is_ok_and(|saved| saved.contains_key("upscaler_sharpening"));
    if chosen {
        return false;
    }
    child.env("LARP_SHARPENING", LOW_VRAM_SHARPENING);
    true
}

pub(super) fn planned(
    ctx: &LaunchContext,
    config: &Config,
    root: &Path,
    kind: Kind,
    translate: bool,
) -> Result<Command> {
    planned_with_writes(ctx, config, root, kind, translate, true)
}

fn planned_with_writes(
    ctx: &LaunchContext,
    config: &Config,
    root: &Path,
    kind: Kind,
    translate: bool,
    write: bool,
) -> Result<Command> {
    let warp = ctx.warp();
    let create = |write| -> Result<Command> {
        let mut child = build(ctx, config, root, kind, warp.as_deref(), write)?;
        append_action_args(&mut child, config, kind, translate);
        Ok(child)
    };
    if crate::platform::WRAPPED {
        let dry = create(false)?;
        ctx.preflight(&dry, false)?;
        if kind == Kind::Shaders {
            return Ok(dry);
        }
    }
    create(write)
}

#[cfg(windows)]
pub(super) fn playtest_command(
    mut config: Config,
    kind: Kind,
    vendor: u32,
    vram_bytes: Option<usize>,
) -> Result<Command> {
    // Match Config::load's Windows launch migrations without saving the preview.
    // Validation below rejects unsupported languages instead of guessing a fallback.
    let exe = std::env::current_exe()?;
    crate::platform::migrate_core(&mut config.paths, exe.parent());
    let workers = &mut config.launch.subrender_workers;
    if *workers != 0 {
        *workers = (*workers).clamp(5, 8);
    }
    config.launch.rt = "hardware".into();
    config.validate()?;
    if kind == Kind::Shaders {
        config.launch.prepare_mode = "full".into();
    }
    let ctx = LaunchContext::new(&mut config, kind)?;
    let root = runtime_dir(&config.paths.larp_exe)?;
    configure_for_vendor(&mut config, kind, Some(vendor))?;
    tune_low_vram(&mut config, kind, vram_bytes);
    let mut child = planned_with_writes(&ctx, &config, &root, kind, false, false)?;
    if low_vram_card(vram_bytes) {
        apply_low_vram_env(&mut child, kind, &config);
    }
    Ok(child)
}

// Read the saved configuration without settings writes or UI startup.
// Command::get_envs includes explicit removals and never enumerates inherited values.
#[cfg(windows)]
pub(crate) fn export_playtest_plan() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    ensure!(args.len() == 1, "Expected a launcher settings directory");
    let config = Config::read_saved(Path::new(&args[0]))?.context("No saved settings")?;
    let hardware = crate::hardware::detect();
    let vendor = hardware.vendor_id.context("Unknown graphics adapter")?;
    ensure!(matches!(vendor, 0x10de | 0x1002), "Unsupported vendor");
    let command = |kind| -> Result<_> {
        let cmd = playtest_command(config.clone(), kind, vendor, hardware.vram_bytes)?;
        let utf8 = |s: &std::ffi::OsStr| s.to_str().map(str::to_owned).context("Non-UTF8 plan");
        let mut env = std::collections::BTreeMap::new();
        for (key, value) in cmd.get_envs() {
            env.insert(utf8(key)?, value.map(utf8).transpose()?);
        }
        Ok(serde_json::json!({
            "program": utf8(cmd.get_program())?,
            "cwd": cmd.get_current_dir().context("No working directory")?,
            "args": cmd.get_args().map(utf8).collect::<Result<Vec<_>>>()?,
            "env": env
        }))
    };
    let plan = serde_json::json!({
        "adapter": hardware.gpu.context("Missing adapter name")?,
        "prepare": command(Kind::Shaders)?,
        "localWarm": command(Kind::Play)?
    });
    serde_json::to_writer(std::io::stdout().lock(), &plan)?;
    Ok(())
}
