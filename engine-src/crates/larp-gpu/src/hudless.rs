//! The colour of a presented frame without the title's interface, for
//! frame generation's UI exclusion (DLSS-G's `DLSSG.HUDLess`, FSR's
//! `hudless`, Reflex 2 Frame Warp's `Latewarp.HudlessColor`): where the
//! interface is drawn into the texture the title presents by one triangle
//! of the interface composite, the texture as it is before that draw is
//! copied into one of our textures in front of it, and the present after
//! the list's submission tags the frame with the copy. Mirrors Streamline
//! hudless capture. Without it the crosshair, minimap and HUD are warped
//! and ghosted by the generated frames.
//!
//! Ported from `larp-more-better v0.6.3` (GPL-3.0-or-later), adapted to
//! this tree: the copy a list recorded is kept here by the list's recording
//! ([`recorded`]) instead of on `crate::host::HostList`.
//!
//! A copy is recorded by [`before_target_draw`], called from
//! `crate::draw` before a draw into a single colour target with no
//! depth, while frame generation or Frame Warp is on ([`wanted`]): the
//! target is one the title presents ([`SHOWN`]) and the draw is the title's
//! interface composite ([`INTERFACE_COMPOSITE`]; `triangle`: one triangle,
//! one instance). One copy a list. A list that recorded one has it taken at
//! its submission ([`list_submitted`] / [`submitted`], from `crate::host`),
//! and the present of its target ([`take_for_frame`] / [`presented`], from
//! `crate::dlssfg`, `crate::fsrfg`, `crate::framewarp`) takes the first copy
//! submitted for it since the target's last present.
//!
//! The copies go to a ring of four textures (six with Frame Warp, which
//! holds one more frame in flight); a texture is free again once no
//! recording, submission or present holds its `Arc`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATES, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// The title's interface composite where the interface is no plane of the
/// present: one triangle that blends the interface target over the
/// frame's colour, the frame's last draw into the texture it presents.
/// The hashes are the shaders' content hashes (`pipeline.rs` `Shader::hash`,
/// blake3's first 16 hex digits).
pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

/// Ring sizes: four copies in flight, six when Frame Warp also reads one.
const RING: usize = 4;
const RING_FRAME_WARP: usize = 6;

static WANTED: AtomicBool = AtomicBool::new(false);

/// The draw path only reads the cached capture state ([`update_wanted`]).
#[inline]
pub(crate) fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// `LARP_FG_HUDLESS=0`: no interface capture at all.
fn switched_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| {
        let off = std::env::var("LARP_FG_HUDLESS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("hudless: LARP_FG_HUDLESS=0, interface capture off");
        }
        off
    })
}

/// Recomputes [`wanted`] from the live frame-generation state: DLSS-G /
/// MFG generating, any frame generation the presenters reported
/// (`crate::perf_flags::fg_active`), XeFG, or Frame Warp. Called at every
/// present ([`presented`]) and wherever frame generation is switched.
pub(crate) fn update_wanted() {
    // Only these infrequent updates take a lock. Read live inputs under it so
    // an older update cannot publish a stale snapshot over a newer one.
    static UPDATE: Mutex<()> = Mutex::new(());
    let _update = lock(&UPDATE);
    let needed = hudless_needed(
        switched_off(),
        crate::dlssfg::generated_each(),
        crate::perf_flags::fg_active() || crate::xefg::on(),
        crate::framewarp::active(),
    );
    if WANTED.swap(needed, Ordering::Relaxed) != needed {
        tracing::info!(on = needed, "hudless: interface capture for frame generation / Frame Warp");
    }
}

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// A copy of a presented texture taken in front of the interface composite.
struct Copied {
    id: u64,
    /// The host texture copied (its address).
    target: usize,
    texture: Arc<ID3D12Resource>,
}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Per list recording (the `HostList`'s address and [`HostList::id`]): the
/// copy it recorded. One copy a list; bounded like [`HUD_PENDING`].
static LIST_COPIES: Mutex<Vec<(usize, u64, u64)>> = Mutex::new(Vec::new());

/// The textures the copies go to in turn (a present reads one while later
/// lists may already be recorded), with their size and format.
struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    textures: Vec<Arc<ID3D12Resource>>,
}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

// Since the last line about it (every ten seconds): copies recorded,
// presents tagged with one, presents with frame generation on that had
// none, composite draws, those after a copy in their list, draws of other
// pipelines into a presented texture, copies with no free texture.
static HUD_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;
const HUD_BUSY: usize = 6;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A list's recording, as [`LIST_COPIES`] keys it.
fn recording(list: &HostList) -> (usize, u64) {
    (std::ptr::from_ref(list) as usize, list.id())
}

/// The copy `list` recorded in this recording (0: none).
pub(crate) fn recorded(list: &HostList) -> u64 {
    let key = recording(list);
    lock(&LIST_COPIES).iter().find(|e| (e.0, e.1) == key).map_or(0, |e| e.2)
}

fn mark_recorded(list: &HostList, id: u64) {
    let (at, list_id) = recording(list);
    let mut copies = lock(&LIST_COPIES);
    // A list reset without submission or discard leaves its entry behind;
    // keep the newest few only.
    copies.retain(|e| e.0 != at && id.saturating_sub(e.2) < 16);
    copies.push((at, list_id, id));
}

fn take_recorded(list: &HostList) -> u64 {
    let key = recording(list);
    let mut copies = lock(&LIST_COPIES);
    copies.iter().position(|e| (e.0, e.1) == key).map_or(0, |i| copies.swap_remove(i).2)
}

/// `list` is submitted: its copy, if it recorded one, goes to the presents
/// ([`submitted`]). From `crate::host` at submission, in submission order.
pub(crate) fn list_submitted(list: &HostList) {
    submitted(take_recorded(list));
}

/// `list` is reset or dropped without submission: its copy is dropped
/// ([`discarded`]).
pub(crate) fn list_discarded(list: &HostList) {
    discarded(take_recorded(list));
}

/// What the card's time in the copy [`before_target_draw`] records goes
/// under (`crate::cardzones`): the draw behind it takes a mark of its own.
pub(crate) const CARD_COPY: &str = "layer: frame generation's copy of the colour without the interface";

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`INTERFACE_COMPOSITE`]; `triangle`:
/// one triangle, one instance), the target as it is now, the frame
/// without the interface, is copied into a texture of ours, recorded into
/// `list` in front of the draw; the present after the list's submission
/// takes it as the colour without the interface. One copy a list. Other
/// pipelines that draw into a presented texture are named in the log once
/// each with their shader hashes: the interface is in the copy if one of
/// them draws it before the composite, and the hashes say whether the
/// composite's are [`INTERFACE_COMPOSITE`]'s.
pub(crate) fn before_target_draw(list: &HostList, target: This, pipeline: &HostPipeline, triangle: bool) {
    if !wanted() {
        return;
    }
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown) {
        return;
    }
    let composite = triangle && is_composite(pipeline.stages.iter().map(|s| s.shader.hash.as_str()));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Ordering::Relaxed);
        name_other_pipeline(list, pipeline, triangle);
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Ordering::Relaxed);
    if recorded(list) != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Ordering::Relaxed);
        return;
    }
    // The target's host copy and the layout it is in at this point of the
    // list's recording: the copy's barriers bracket from and back to it.
    let Some(host_texture) = crate::resource::host_copy(target) else { return };
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    let layout = (desc.MipLevels == 1 && desc.DepthOrArraySize == 1)
        .then(|| list.layout_of_now(&host_texture, 0))
        .flatten();
    let Some(layout) = layout else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "frame generation: the presented texture has more than one subresource or no known layout; no \
                 colour without the interface is copied for it (said once)"
            );
        }
        return;
    };
    let id = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(copy) = hudless_texture(texture, id) else { return };
    crate::cardzones::own(list, CARD_COPY);
    // To a layout that holds the copy's read, the copy, back to the layout
    // the draw's own preparation finds it in.
    let [to, back] =
        crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&to));
    // SAFETY: an open list; the source is in a copy-source layout in it,
    // ours is a copy's destination; same size, one level, formats of one
    // family.
    unsafe { list.list.CopyResource(copy.as_ref(), texture) };
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&back));
    list.hold(Box::new(copy.clone()));
    // The host copy outlives the title's release of its resource until the
    // list has run.
    list.hold(Box::new(host_texture));
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, target: shown, texture: copy });
    drop(pending);
    mark_recorded(list, id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            pipeline = %pipeline.name,
            state = %pipeline.state,
            "frame generation: the colour without the interface is copied in front of the title's \
             interface composite (first time)"
        );
    }
}

/// Whether the shader hashes of a pipeline name both of
/// [`INTERFACE_COMPOSITE`]'s.
fn is_composite<'a>(hashes: impl Iterator<Item = &'a str> + Clone) -> bool {
    INTERFACE_COMPOSITE.iter().all(|want| hashes.clone().any(|h| h == *want))
}

/// Names a pipeline other than the composite that draws into a presented
/// texture, once each, up to 24 of them.
fn name_other_pipeline(list: &HostList, pipeline: &HostPipeline, triangle: bool) {
    static SEEN_FULL: AtomicBool = AtomicBool::new(false);
    if SEEN_FULL.load(Ordering::Relaxed) {
        return;
    }
    static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let key = std::ptr::from_ref(pipeline) as usize;
    let mut seen = lock(&SEEN);
    if seen.len() >= 24 {
        SEEN_FULL.store(true, Ordering::Relaxed);
        return;
    }
    if !seen.contains(&key) {
        seen.push(key);
        let hashes: Vec<&str> = pipeline.stages.iter().map(|s| s.shader.hash.as_str()).collect();
        tracing::info!(
            pipeline = %pipeline.name,
            state = %pipeline.state,
            triangle,
            hashes = ?hashes,
            after_the_copy_in_its_list = recorded(list) != 0,
            "frame generation: this pipeline draws into the texture the title presents (the scene's \
             composite does; an interface drawn here before the interface composite would be in the \
             colour without the interface)"
        );
    }
    if seen.len() >= 24 {
        SEEN_FULL.store(true, Ordering::Relaxed);
    }
}

/// The swap chain formats a presented texture can be copied into: its own
/// family's (`crate::host` `swap_format`).
fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

/// A texture of ours like `desc`, in `state`, counted as frame generation's.
fn make_texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture for the colour without the interface could not be made (said once)"
                );
            }
            None
        }
    }
}

/// How many capture textures the ring holds.
fn ring_len() -> usize {
    if crate::framewarp::active() { RING_FRAME_WARP } else { RING }
}

/// The first of `textures`, from `id` on, that no recording, submission or
/// present holds (its `Arc` is ours alone).
fn free_slot<T>(textures: &[Arc<T>], id: u64) -> Option<usize> {
    let n = textures.len();
    (0..n).map(|i| (id as usize).wrapping_add(i) % n).find(|&pick| Arc::strong_count(&textures[pick]) == 1)
}

/// One of the capture textures the colour without the interface is copied to
/// (the first of them, from `id` on, that no pending or submitted copy
/// still names), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown, or all are in
/// use.
fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<Arc<ID3D12Resource>> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let Some(format) = swap_format(desc.Format).filter(|_| plain) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                levels = desc.MipLevels,
                samples = desc.SampleDesc.Count,
                "frame generation: the presented texture cannot be copied for the colour without the \
                 interface; none is tagged (said once)"
            );
        }
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let count = ring_len();
    let mut slot = lock(&HUD_TEXTURES);
    if slot.as_ref().is_none_or(|t| t.size != size || t.format != format.0 || t.textures.len() != count) {
        let mut ours = desc;
        ours.Format = format;
        ours.Flags = D3D12_RESOURCE_FLAG_NONE;
        ours.Alignment = 0;
        let textures = (0..count)
            .map(|_| make_texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST).map(Arc::new))
            .collect::<Option<Vec<_>>>()?;
        // Textures of the old ring still leased stay alive through their Arcs.
        *slot = Some(HudlessTextures { size, format: format.0, textures });
    }
    let textures = &slot.as_ref()?.textures;
    // Recording, GPU submission, and tagging each keep a lease on the slot.
    if let Some(pick) = free_slot(textures, id) {
        return Some(textures[pick].clone());
    }
    HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
    None
}

/// A list that recorded copy `id` was reset without submission.
pub(crate) fn discarded(id: u64) {
    if id != 0 {
        lock(&HUD_PENDING).retain(|copy| copy.id != id);
    }
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn submitted(id: u64) {
    if id == 0 {
        return;
    }
    let copied = {
        let mut pending = lock(&HUD_PENDING);
        let at = pending.iter().position(|c| c.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&HUD_SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// The newest copy submitted and not yet presented, whichever texture it
/// is of, without taking it: for a consumer that only peeks (an overlay,
/// diagnostics). The lease lasts as long as the returned `Arc`.
pub(crate) fn latest() -> Option<Arc<ID3D12Resource>> {
    lock(&HUD_SUBMITTED).last().map(|c| c.texture.clone())
}

/// [`presented`] under the name the frame-generation presenters use: the
/// colour without the interface for the frame presenting `shown`, taken.
pub(crate) fn take_for_frame(shown: &ID3D12Resource) -> Option<Arc<ID3D12Resource>> {
    presented(shown)
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface. Called for every
/// present, frame generation or not: a copy is never left for a later
/// frame's present to take.
pub(crate) fn presented(shown: &ID3D12Resource) -> Option<Arc<ID3D12Resource>> {
    update_wanted();
    if !wanted() {
        // Leases of copies no one will take go back to the ring.
        lock(&HUD_SUBMITTED).clear();
        return None;
    }
    let shown_addr = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown_addr) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()].store(shown_addr, Ordering::Relaxed);
    }
    let first = {
        let mut submitted = lock(&HUD_SUBMITTED);
        let first = submitted.iter().position(|c| c.target == shown_addr).map(|i| submitted.remove(i));
        submitted.retain(|c| c.target != shown_addr);
        first
    };
    HUD_COUNTS[if first.is_some() { HUD_TAGGED } else { HUD_MISSING }].fetch_add(1, Ordering::Relaxed);
    report();
    first.map(|c| c.texture)
}

/// Every ten seconds: where the copies stand.
fn report() {
    static REPORT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = lock(&REPORT);
    let now = std::time::Instant::now();
    if last.is_some_and(|last| now.duration_since(last) < std::time::Duration::from_secs(10)) {
        return;
    }
    *last = Some(now);
    drop(last);
    let take = |n: usize| HUD_COUNTS[n].swap(0, Ordering::Relaxed);
    let (copies, tagged, missing) = (take(HUD_COPIES), take(HUD_TAGGED), take(HUD_MISSING));
    let (composites, again, others, busy) = (take(HUD_COMPOSITES), take(HUD_AGAIN), take(HUD_OTHERS), take(HUD_BUSY));
    tracing::debug!(
        copies,
        tagged,
        missing,
        composites,
        again,
        others,
        busy,
        "frame generation: hudless copies, last ten seconds"
    );
}

/// Whether interface capture runs: not switched off, and frame generation
/// generates (`generated_each`), runs by another path (`fg_on`), or Frame
/// Warp is on.
#[inline]
fn hudless_needed(off: bool, generated_each: u32, fg_on: bool, framewarp: bool) -> bool {
    !off && (generated_each != 0 || fg_on || framewarp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hudless_needed_follows_fg_and_frame_warp_and_respects_off() {
        assert!(!hudless_needed(false, 0, false, false), "native without FG captures nothing");
        assert!(hudless_needed(false, 1, false, false));
        assert!(hudless_needed(false, 0, true, false));
        assert!(hudless_needed(false, 0, false, true), "Frame Warp alone captures");
        assert!(!hudless_needed(true, 2, true, true), "LARP_FG_HUDLESS=0 always wins");
    }

    #[test]
    fn interface_composite_needs_both_hashes() {
        let [a, b] = INTERFACE_COMPOSITE;
        assert!(is_composite([a, b].into_iter()));
        assert!(is_composite(["ffff000011112222", b, a].into_iter()));
        assert!(!is_composite([a].into_iter()));
        assert!(!is_composite([b, "0602c2384acbb3b3"].into_iter()));
        assert!(!is_composite(std::iter::empty()));
    }

    #[test]
    fn swap_formats_map_to_their_family() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        assert_eq!(swap_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB), Some(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert_eq!(swap_format(DXGI_FORMAT_B8G8R8A8_TYPELESS), Some(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert_eq!(swap_format(DXGI_FORMAT_R10G10B10A2_TYPELESS), Some(DXGI_FORMAT_R10G10B10A2_UNORM));
        assert_eq!(swap_format(DXGI_FORMAT_R16G16B16A16_FLOAT), Some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert_eq!(swap_format(DXGI_FORMAT_D32_FLOAT), None);
    }

    #[test]
    fn ring_slots_are_leased_by_arc_and_rotate_from_the_id() {
        let ring: Vec<Arc<u8>> = (0..RING as u8).map(Arc::new).collect();
        assert_eq!(free_slot(&ring, 0), Some(0));
        assert_eq!(free_slot(&ring, 5), Some(1));
        let held: Vec<_> = ring.iter().take(3).cloned().collect();
        assert_eq!(free_slot(&ring, 0), Some(3), "leased slots are skipped");
        let last = ring[3].clone();
        assert_eq!(free_slot(&ring, 0), None, "all leased: busy");
        drop(held);
        drop(last);
        assert_eq!(free_slot(&ring, 2), Some(2));
        assert_eq!(RING_FRAME_WARP, 6);
    }
}
