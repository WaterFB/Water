//! Which switches turn it on, what is kept of the rays, and its three programs on the card.
use super::super::rr::View;
use super::super::testgpu::{Gpu, committed};
use super::*;

const PITCH: u32 = 256;

#[test]
fn thirty_minutes_of_raw_rays_with_menus_cutscenes_and_missing_inputs() {
    let backoff = rr::Backoff::new(MOST);
    let mut opaque = 0;
    let mut resolved = 0;
    // Roughly the reported frame rate, including a long gap around frame 82,500.
    for frame in 1..=30 * 60 * 48 {
        let ms = frame * 1000 / 48;
        let menu = (82_500..83_200).contains(&frame) || frame % 4800 < 240;
        let cutscene = frame % 7200 < 360;
        if !menu {
            opaque = frame;
        }
        if menu {
            // GOES is still true. Other lists can report errors without new opaque rays.
            assert_eq!(count_failure(&backoff, Some(frame), opaque, ms, true), None);
        } else if cutscene {
            // Exposure is absent even though reflection dispatches continue.
            assert_eq!(count_failure(&backoff, None, opaque, ms, true), None);
        } else if frame % 241 < 3 {
            for _ in 0..5 {
                assert_eq!(count_failure(&backoff, Some(frame), opaque, ms, true), None);
            }
        } else {
            assert!(!backoff.reset(Some(frame)));
            resolved += 1;
            assert_eq!(backoff.failed(), 0);
        }
        // A phone camera can have a view but no trace for its depth.
        if frame % 3600 < 300 && expects_distance(frame, opaque, true) {
            assert_eq!(count_failure(&backoff, None, opaque, ms, true), None);
        }
        assert!(backoff.failed() <= 3);
        assert!(!backoff.waiting(|| ms));
    }
    assert!(resolved > 70_000);
    assert!(!backoff.permanent());
}

#[test]
fn gaps_break_a_streak_even_when_no_solid_resolve_runs_between_misses() {
    let backoff = rr::Backoff::new(MOST);
    let mut frame = 0;
    for _ in 0..5 {
        for bad in 1..MOST {
            frame += 1;
            assert_eq!(count_failure(&backoff, Some(frame), frame, frame * 16, true), None);
            assert_eq!(backoff.failed(), bad);
        }
        // One frame without opaque rays, still within FRESH for reading guides.
        frame += 1;
        assert_eq!(count_failure(&backoff, Some(frame), frame - 1, frame * 16, true), None);
        assert_eq!(count_failure(&backoff, None, frame, frame * 16, true), None);
    }
    assert!(!backoff.waiting(|| frame * 16));
}

#[test]
fn the_variable_goes_before_the_setting_and_the_other_only_takes_it_back() {
    let on = |title, raw, setting| wants(title, raw, setting).0;
    assert!(!on(None, None, false) && on(None, None, true));
    assert!(on(Some("beer"), None, false) && on(Some(" BEER "), Some("1"), false) && on(Some("beer"), Some("arm"), false));
    assert!(!on(Some("0"), None, true) && !on(Some("off"), None, true) && on(Some(""), Some(""), true));
    // (By itself it does nothing.)
    assert!(!on(None, Some("1"), false));
    assert!(!on(None, Some("0"), true) && !on(Some("beer"), Some("off"), true));
    // What is not known is said, and stays off.
    let (is, why) = wants(Some("wine"), None, true);
    assert!(!is && why.unwrap().contains("wine"));
    assert_eq!(wants(Some("off"), Some("0"), true), (false, None));
}

#[test]
fn every_program_has_its_form_and_material_stays_usual() {
    let all = forms();
    assert_eq!(all.len(), 4);
    assert!(all.iter().all(|&(hash, form)| hash != 0xf0c9_1b4d_2578_f5bf && form == REFLECTIONS));
}

#[test]
fn raw_ray_tracing_requires_enough_card_memory_unless_forced() {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    assert!(!rr::enough_card_for_raw(6767 * MIB, false));
    assert!(!rr::enough_card_for_raw(8 * GIB, false));
    assert!(rr::enough_card_for_raw(6767 * MIB, true));
    assert!(rr::enough_card_for_raw(10 * GIB, false));
    assert!(rr::enough_card_for_raw(0, false));
}

/// (`TEQUILA_TEST_PACK`.)
#[test]
fn the_pack_has_every_form() {
    let file = super::super::pack::tests::real();
    if !file.exists() {
        return;
    }
    let pack = Pack::open(&file).unwrap();
    for (hash, form) in forms() {
        assert!(matches!(pack.second(hash, Stage::Compute, form), Some(Ok(_))), "{hash:016x} form {form}");
    }
}

/// The card's driver takes every program of these forms, as the renderer makes them. (`TEQUILA_TEST_PACK`.)
#[test]
fn the_card_takes_every_form() {
    let file = super::super::pack::tests::real();
    let Some(gpu) = Gpu::get().filter(|_| file.exists()) else { return };
    let pack = Arc::new(Pack::open(&file).unwrap());
    let pipelines = super::super::pipelines::Pipelines::new(&gpu.device, pack, 4).unwrap();
    let all = [forms(), super::super::raw_shadows::all()].concat();
    let made = |hash, form| {
        let made = pipelines.get(&super::super::desc::Pipeline::compute(hash, form), false);
        assert!(made.wait(std::time::Duration::from_secs(120)).is_some(), "{hash:016x} form {form}: {:?}", made.failed());
        made
    };
    for &(hash, form) in &all {
        // (What goes through more groups than the card runs in a row does so in this form too.)
        let told = |form| super::super::parts::told(&made(hash, form).plan);
        assert_eq!(told(form), told(0), "{hash:016x} form {form}");
    }
    // As the recorder asks for them.
    let programs = Programs::new(pipelines, Box::new(super::super::device::described), std::time::Duration::ZERO).with_seconds(&all);
    let there = || all.iter().all(|&(hash, form)| programs.second(hash, form).is_some());
    let began = Instant::now();
    while !there() && began.elapsed().as_secs() < 120 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(there() && programs.second(OPAQUE, 82).is_none());
}

#[test]
fn rays_are_kept_for_a_few_pictures() {
    let Some(gpu) = Gpu::get() else { return };
    let mut frames = Frames { pending: None, words: None, traces: Vec::new(), left: Vec::new() };
    let first = frames.place_trace(&gpu.device, [8, 8], 1, 10).unwrap();
    assert_eq!(frames.place_trace(&gpu.device, [8, 8], 1, 11).unwrap(), first);
    // Another size of the same picture takes its place.
    assert_ne!(frames.place_trace(&gpu.device, [4, 4], 1, 12).unwrap(), first);
    assert_eq!((frames.traces.len(), frames.left.len()), (1, 2));
    for depth in 2..=5 {
        frames.place_trace(&gpu.device, [8, 8], depth, 12 + u64::from(depth)).unwrap();
    }
    // The oldest is gone.
    assert_eq!(frames.traces.len(), PICTURES);
    assert!(frames.traces.iter().all(|t| t.depth != 1));
    let words = frames.place_words(&gpu.device, [8, 8], 1).unwrap();
    assert_eq!(frames.place_words(&gpu.device, [8, 8], 2).unwrap(), words);
    assert_ne!(frames.place_words(&gpu.device, [8, 4], 3).unwrap(), words);
}

/// A texture at home with these texels, row by row.
fn tex(gpu: &Gpu, size: [u32; 2], format: DXGI_FORMAT, texels: &[&[u8]]) -> ID3D12Resource {
    let made = texture(&gpu.device, size, format).unwrap();
    let mut rows = vec![0u8; (PITCH * size[1]) as usize];
    for (i, texel) in texels.iter().enumerate() {
        let (x, y) = (i % size[0] as usize, i / size[0] as usize);
        rows[y * PITCH as usize + x * texel.len()..][..texel.len()].copy_from_slice(texel);
    }
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, rows.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&buffer, 0, &rows);
    gpu.copy_rows(&made, &buffer, format, size, PITCH, true);
    made
}

fn all_of(gpu: &Gpu, size: [u32; 2], format: DXGI_FORMAT, texel: &[u8]) -> ID3D12Resource {
    tex(gpu, size, format, &vec![texel; (size[0] * size[1]) as usize])
}

/// Its texels, of `N` bytes each.
fn texels<const N: usize>(gpu: &Gpu, t: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2]) -> Vec<[u8; N]> {
    let len = u64::from(PITCH * size[1]);
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, len, D3D12_RESOURCE_FLAG_NONE);
    gpu.copy_rows(t, &buffer, format, size, PITCH, false);
    let rows = gpu.read_buffer(&buffer, 0, len);
    let row = |y: u32| rows[(y * PITCH) as usize..].chunks_exact(N).take(size[0] as usize);
    (0..size[1]).flat_map(|y| row(y).map(|t| t.try_into().unwrap())).collect()
}

fn words(gpu: &Gpu, t: &ID3D12Resource, size: [u32; 2]) -> Vec<u32> {
    texels::<4>(gpu, t, WORDS, size).into_iter().map(u32::from_le_bytes).collect()
}

fn buffer(gpu: &Gpu, bytes: &[u8]) -> ID3D12Resource {
    let made = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&made, 0, bytes);
    made
}

fn va(buffer: &ID3D12Resource) -> u64 {
    // SAFETY: a plain query.
    unsafe { buffer.GetGPUVirtualAddress() }
}

/// 1.0 and 4.0 in all colours, as the engine packs light.
const ONE: u32 = 0x8402_0100;
const FOUR: u32 = 0x9402_0100;
const UNTOUCHED: u32 = 0x1234_5678;
/// 1.0 in all colours of `R11G11B10_FLOAT`.
const LIT: u32 = 0x3c0 | 0x3c0 << 11 | 0x1e0 << 22;
const HDR: DXGI_FORMAT = DXGI_FORMAT_R11G11B10_FLOAT;
/// A ray that was traced, one that was found in the picture before, and none.
const RAY: u32 = 0x8000_0000;
const FILLED: u32 = 0xa000_0000;
const NONE: u32 = u32::MAX;

fn counts(gpu: &Gpu, groups: [u32; 3]) -> ID3D12Resource {
    buffer(gpu, &groups.map(u32::to_le_bytes).concat())
}

#[test]
fn even_light_stays_as_bright_as_the_scales_say() {
    let Some(gpu) = Gpu::get() else { return };
    make_passes(&gpu.device).unwrap();
    let size = [40, 24];
    let samples = all_of(&gpu, size, HDR, &LIT.to_le_bytes());
    let surfaces = all_of(&gpu, size, DXGI_FORMAT_R8G8B8A8_UNORM, &[0xff, 0x08, 0x80, 0x40]);
    let exposure = all_of(&gpu, [1, 1], DXGI_FORMAT_R32_FLOAT, &1f32.to_le_bytes());
    let scales = buffer(&gpu, &[2f32, 2.0].map(f32::to_le_bytes).concat());
    let mut frame = vec![0u8; 0x1a0];
    for (at, v) in [(0x190, 1f32), (0x90, 1.0), (0x74, 8.0)] {
        frame[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let frame = buffer(&gpu, &frame);
    // One ray for a pixel, and one for four; the last column was found in the picture, the first has none.
    for grid in [size, half(size)] {
        let last = grid[0] - 1;
        let rays: Vec<[u8; 4]> = (0..grid[0] * grid[1]).map(|i| if i % grid[0] == last { FILLED } else if i % grid[0] == 0 { NONE } else { RAY }.to_le_bytes()).collect();
        let rays = tex(&gpu, grid, WORDS, &rays.iter().map(|w| &w[..]).collect::<Vec<_>>());
        for (groups, two, exposed) in [(None, true, true), (Some([3, 2, 1]), false, true), (Some([0, 2, 1]), true, true), (None, true, false)] {
            let outputs = [0, 1].map(|_| all_of(&gpu, size, WORDS, &UNTOUCHED.to_le_bytes()));
            let counted = groups.map(|g| counts(&gpu, g));
            let what = Energy {
                reads: [(&samples, HDR), (&rays, WORDS), (&surfaces, DXGI_FORMAT_R8G8B8A8_UNORM)],
                exposure: exposed.then_some((&exposure, DXGI_FORMAT_R32_FLOAT)),
                writes: [(&outputs[0], WORDS), (&outputs[usize::from(two)], WORDS)],
                scales: va(&scales),
                frame: va(&frame),
                counted: counted.as_ref().map(va),
                size,
                half: grid != size,
                finite: true,
                rough: ROUGH,
                alike: ALIKE,
                calm: CALM,
            };
            gpu.run(|list| energy(&gpu.device, list, &what).unwrap());
            let got = outputs.each_ref().map(|t| words(&gpu, t, size));
            if groups.is_some_and(|g| g.contains(&0)) {
                assert!(got.iter().flatten().all(|&w| w == UNTOUCHED));
                continue;
            }
            let step = size[0] / grid[0];
            for (i, &word) in got[0].iter().enumerate() {
                let x = i as u32 % size[0] / step;
                // (Where no ray went the engine's sample stays as it was.)
                // An explicit null exposure preserves traced samples and still clears filled rays.
                let expected = if x == last { 0 } else if x == 0 || !exposed { ONE } else { FOUR };
                let close = |a: u32, b: u32| a >> 27 == b >> 27 && (0..3).all(|c| (a >> (9 * c) & 511).abs_diff(b >> (9 * c) & 511) <= 1);
                assert!(if expected == 0 { word & 0x7ff_ffff == 0 } else { close(word, expected) }, "{grid:?} {i}: {word:08x}, not {expected:08x}");
            }
            assert!(if two { got[1] == got[0] } else { got[1].iter().all(|&w| w == UNTOUCHED) });
        }
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

/// White dots: where nothing was traced, or how bright the picture is is not known, the samples go on unweighed. An endless one became the
/// brightest light that can be packed.
#[test]
fn an_endless_sample_is_no_white_dot_on_any_way_out() {
    let Some(gpu) = Gpu::get() else { return };
    make_passes(&gpu.device).unwrap();
    let size = [32, 16];
    const ENDLESS: u32 = 0x7c0 | 0x7c0 << 11 | 0x3e0 << 22;
    const NO_NUMBER: u32 = 0x7ff | 0x7ff << 11 | 0x3ff << 22;
    /// The brightest that is a number, as the engine may have it: a sun.
    const SUN: u32 = 0x7bf | 0x7bf << 11 | 0x3df << 22;
    let of = |i: usize| match i % 8 {
        2 => ENDLESS,
        4 => NO_NUMBER,
        6 => SUN,
        _ => LIT,
    };
    let texels: Vec<[u8; 4]> = (0..(size[0] * size[1]) as usize).map(|i| of(i).to_le_bytes()).collect();
    let samples = tex(&gpu, size, HDR, &texels.iter().map(|t| &t[..]).collect::<Vec<_>>());
    let surfaces = all_of(&gpu, size, DXGI_FORMAT_R8G8B8A8_UNORM, &[0xff, 0x08, 0x80, 0xc0]);
    let scales = buffer(&gpu, &[2f32, 2.0].map(f32::to_le_bytes).concat());
    let mut frame = vec![0u8; 0x1a0];
    for (at, v) in [(0x190, 1f32), (0x90, 1.0), (0x74, 8.0)] {
        frame[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let frame = buffer(&gpu, &frame);
    let run = |ray: &dyn Fn(usize) -> u32, bright: f32, finite: bool| {
        let rays: Vec<[u8; 4]> = (0..texels.len()).map(|i| ray(i).to_le_bytes()).collect();
        let rays = tex(&gpu, size, WORDS, &rays.iter().map(|w| &w[..]).collect::<Vec<_>>());
        let exposure = all_of(&gpu, [1, 1], DXGI_FORMAT_R32_FLOAT, &bright.to_le_bytes());
        let output = all_of(&gpu, size, WORDS, &UNTOUCHED.to_le_bytes());
        let what = Energy {
            reads: [(&samples, HDR), (&rays, WORDS), (&surfaces, DXGI_FORMAT_R8G8B8A8_UNORM)],
            exposure: Some((&exposure, DXGI_FORMAT_R32_FLOAT)),
            writes: [(&output, WORDS); 2],
            scales: va(&scales),
            frame: va(&frame),
            counted: None,
            size,
            half: false,
            finite,
            rough: 1.0,
            alike: 0,
            calm: 0.0,
        };
        gpu.run(|list| energy(&gpu.device, list, &what).unwrap());
        words(&gpu, &output, size)
    };
    let dark = |word: u32| word & 0x7ff_ffff == 0;
    // Nothing traced; no exposure; one traced pixel in a group of others; every one traced.
    let one = |i: usize| if i.is_multiple_of(16) { RAY } else { NONE };
    let ways: [(&dyn Fn(usize) -> u32, f32); 4] = [(&|_| NONE, 1.0), (&|_| RAY, 0.0), (&one, 1.0), (&|_| RAY, 1.0)];
    for (way, (ray, bright)) in ways.into_iter().enumerate() {
        let [before, now] = [false, true].map(|finite| run(ray, bright, finite));
        for (i, (&before, &now)) in before.iter().zip(&now).enumerate() {
            match of(i) {
                ENDLESS => {
                    assert!(dark(now), "way {way}, {i}: {now:08x}");
                    // (What it was, with the switch off: the largest number of the format in all three colours. The last way has always been right.)
                    assert_eq!(dark(before), way == 3, "way {way}, {i}: {before:08x}");
                }
                NO_NUMBER => assert!(dark(now) && dark(before), "way {way}, {i}"),
                // All that is a number stays to the bit, the brightest too.
                of => assert!(now == before && !dark(now), "way {way}, {i}, {of:08x}: {now:08x}, {before:08x}"),
            }
        }
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

/// The edge of a bright window on a satin floor: about half the pixels' rays meet it.
#[test]
fn grain_on_satin_is_evened_out_and_a_mirror_stays_as_it_is() {
    let Some(gpu) = Gpu::get() else { return };
    make_passes(&gpu.device).unwrap();
    let size = [64, 48];
    /// 32.0 in all colours, and nothing.
    const WINDOW: u32 = 0x500 | 0x500 << 11 | 0x280 << 22;
    let lit = |i: u32| {
        let mut x = i.wrapping_mul(0x9e37_79b9) ^ 0x5bd1_e995;
        x = (x ^ (x >> 15)).wrapping_mul(0x2c1b_3c6d);
        (x ^ (x >> 13)) & 1 == 1
    };
    let texels: Vec<[u8; 4]> = (0..size[0] * size[1]).map(|i| if lit(i) { WINDOW } else { 0 }.to_le_bytes()).collect();
    let samples = tex(&gpu, size, HDR, &texels.iter().map(|t| &t[..]).collect::<Vec<_>>());
    let rays = all_of(&gpu, size, WORDS, &RAY.to_le_bytes());
    let exposure = all_of(&gpu, [1, 1], DXGI_FORMAT_R32_FLOAT, &1f32.to_le_bytes());
    let scales = buffer(&gpu, &[1f32, 1.0].map(f32::to_le_bytes).concat());
    let run = |rough: u8, weigh: f32, calm: f32| {
        let mut frame = vec![0u8; 0x1a0];
        for (at, v) in [(0x190, weigh), (0x90, weigh.max(1e-6)), (0x74, 8.0)] {
            frame[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        let frame = buffer(&gpu, &frame);
        let surfaces = all_of(&gpu, size, DXGI_FORMAT_R8G8B8A8_UNORM, &[0xff, 0x08, 0x80, rough]);
        let output = all_of(&gpu, size, WORDS, &UNTOUCHED.to_le_bytes());
        let what = Energy {
            reads: [(&samples, HDR), (&rays, WORDS), (&surfaces, DXGI_FORMAT_R8G8B8A8_UNORM)],
            exposure: Some((&exposure, DXGI_FORMAT_R32_FLOAT)),
            writes: [(&output, WORDS); 2],
            scales: va(&scales),
            frame: va(&frame),
            counted: None,
            size,
            half: false,
            finite: true,
            rough: ROUGH,
            alike: ALIKE,
            calm,
        };
        gpu.run(|list| energy(&gpu.device, list, &what).unwrap());
        words(&gpu, &output, size)
    };
    // The green of the inner pixels: mean, and how far they are from it on average.
    let of = |words: &[u32]| {
        let light: Vec<f64> = words.iter().enumerate().filter(|(i, _)| {
            let (x, y) = (*i as u32 % size[0], *i as u32 / size[0]);
            (8..size[0] - 8).contains(&x) && (8..size[1] - 8).contains(&y)
        }).map(|(_, &w)| f64::from(w >> 9 & 511) * 2f64.powi((w >> 27) as i32 - 24)).collect();
        let mean = light.iter().sum::<f64>() / light.len() as f64;
        (mean, (light.iter().map(|l| (l - mean).powi(2)).sum::<f64>() / light.len() as f64).sqrt())
    };
    for weigh in [0.0, 0.05] {
        let [before, now] = [0.0, CALM].map(|calm| of(&run(0x40, weigh, calm)));
        println!("weighed {weigh}: before {before:?}, now {now:?}");
        assert!((now.0 / before.0 - 1.0).abs() < 0.08, "as bright as it was: {before:?}, {now:?}");
        assert!(now.1 < 0.35 * before.1, "far less grain: {before:?}, {now:?}");
        // Water, glass and polished paint.
        assert!(run(0x14, weigh, CALM) == run(0x14, weigh, 0.0));
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

#[test]
fn how_much_grain_is_evened_out() {
    assert_eq!([None, Some(" "), Some("0"), Some("OFF"), Some(" 0.5 "), Some("1")].map(|said| calm_from(said)), [CALM, CALM, 0.0, 0.0, 0.5, 1.0].map(|v| (v, None)));
    for wrong in ["-1", "1.5", "nan", "much"] {
        let (v, why) = calm_from(Some(wrong));
        assert!(v == CALM && why.unwrap().contains(wrong));
    }
}

#[test]
fn how_rough_a_surface_may_be_for_raw_rays() {
    assert_eq!(rough_from(None), (ROUGH, None));
    assert_eq!(rough_from(Some(" ")), (ROUGH, None));
    assert_eq!(rough_from(Some("0.5")), (0.5, None));
    for all in ["1", "2", " ALL ", "off"] {
        assert_eq!(rough_from(Some(all)), (1.0, None), "{all}");
    }
    for wrong in ["0", "-1", "rough", "NaN"] {
        let (rough, why) = rough_from(Some(wrong));
        assert!(rough == ROUGH && why.is_some_and(|why| why.contains("LARP_RR_RAW_ROUGH")), "{wrong}");
    }
    // Opt-in by default so Max Ray Tracing does not leave rough surfaces un-denoised.
    assert_eq!(ROUGH, 1.0);
}

#[test]
fn how_many_alike_a_pixel_needs_for_raw_rays() {
    assert_eq!(alike_from(None), (ALIKE, None));
    assert_eq!(alike_from(Some("30")), (30, None));
    assert_eq!(alike_from(Some(" 0 ")), (0, None));
    assert_eq!(alike_from(Some("OFF")), (0, None));
    for wrong in ["82", "-1", "many"] {
        let (alike, why) = alike_from(Some(wrong));
        assert!(alike == ALIKE && why.is_some_and(|why| why.contains("LARP_RR_RAW_ALIKE")), "{wrong}");
    }
    // Opt-in by default so thin/rough surfaces are not left un-denoised.
    assert_eq!(ALIKE, 0);
}

#[test]
fn rough_surfaces_keep_the_engines_own() {
    let Some(gpu) = Gpu::get() else { return };
    make_passes(&gpu.device).unwrap();
    let size = [32, 16];
    let samples = all_of(&gpu, size, HDR, &LIT.to_le_bytes());
    // The left half smooth (0.25), the right half rough (0.75).
    let surface = |i: u32| [0xff, 0x08, 0x80, if i % size[0] < size[0] / 2 { 0x40 } else { 0xc0 }];
    let surfaces: Vec<[u8; 4]> = (0..size[0] * size[1]).map(surface).collect();
    let surfaces = tex(&gpu, size, DXGI_FORMAT_R8G8B8A8_UNORM, &surfaces.iter().map(|t| &t[..]).collect::<Vec<_>>());
    let exposure = all_of(&gpu, [1, 1], DXGI_FORMAT_R32_FLOAT, &1f32.to_le_bytes());
    let scales = buffer(&gpu, &[1f32, 1.0].map(f32::to_le_bytes).concat());
    let mut frame = vec![0u8; 0x1a0];
    for (at, v) in [(0x190, 1f32), (0x90, 1.0), (0x74, 8.0)] {
        frame[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let frame = buffer(&gpu, &frame);
    let rays = all_of(&gpu, size, WORDS, &RAY.to_le_bytes());
    for (rough, right_kept) in [(0.35, true), (0.9, false), (1.0, false)] {
        let outputs = [0, 1].map(|_| all_of(&gpu, size, WORDS, &UNTOUCHED.to_le_bytes()));
        let what = Energy {
            reads: [(&samples, HDR), (&rays, WORDS), (&surfaces, DXGI_FORMAT_R8G8B8A8_UNORM)],
            exposure: Some((&exposure, DXGI_FORMAT_R32_FLOAT)),
            writes: [(&outputs[0], WORDS), (&outputs[1], WORDS)],
            scales: va(&scales),
            frame: va(&frame),
            counted: None,
            size,
            half: false,
            finite: true,
            rough,
            alike: 0,
            calm: 0.0,
        };
        gpu.run(|list| energy(&gpu.device, list, &what).unwrap());
        for got in outputs.each_ref().map(|t| words(&gpu, t, size)) {
            for (i, &word) in got.iter().enumerate() {
                let right = i as u32 % size[0] >= size[0] / 2;
                assert_eq!(word == UNTOUCHED, right && right_kept, "{rough} {i}: {word:08x}");
            }
        }
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

#[test]
fn small_things_keep_the_engines_own() {
    let Some(gpu) = Gpu::get() else { return };
    make_passes(&gpu.device).unwrap();
    let size = [32, 16];
    let samples = all_of(&gpu, size, HDR, &LIT.to_le_bytes());
    // Smooth all over; a thin bar of two columns (14 and 15) faces elsewhere than the wall around it.
    let thin = |i: u32| (14..16).contains(&(i % size[0]));
    let surface = |i: u32| if thin(i) { [0x80, 0xff, 0x80, 0x40] } else { [0xff, 0x08, 0x80, 0x40] };
    let surfaces: Vec<[u8; 4]> = (0..size[0] * size[1]).map(surface).collect();
    let surfaces = tex(&gpu, size, DXGI_FORMAT_R8G8B8A8_UNORM, &surfaces.iter().map(|t| &t[..]).collect::<Vec<_>>());
    let exposure = all_of(&gpu, [1, 1], DXGI_FORMAT_R32_FLOAT, &1f32.to_le_bytes());
    let scales = buffer(&gpu, &[1f32, 1.0].map(f32::to_le_bytes).concat());
    let mut frame = vec![0u8; 0x1a0];
    for (at, v) in [(0x190, 1f32), (0x90, 1.0), (0x74, 8.0)] {
        frame[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let frame = buffer(&gpu, &frame);
    let rays = all_of(&gpu, size, WORDS, &RAY.to_le_bytes());
    for (alike, thin_kept) in [(20, true), (0, false)] {
        let outputs = [0, 1].map(|_| all_of(&gpu, size, WORDS, &UNTOUCHED.to_le_bytes()));
        let what = Energy {
            reads: [(&samples, HDR), (&rays, WORDS), (&surfaces, DXGI_FORMAT_R8G8B8A8_UNORM)],
            exposure: Some((&exposure, DXGI_FORMAT_R32_FLOAT)),
            writes: [(&outputs[0], WORDS), (&outputs[1], WORDS)],
            scales: va(&scales),
            frame: va(&frame),
            counted: None,
            size,
            half: false,
            finite: true,
            rough: ROUGH,
            alike,
            calm: 0.0,
        };
        gpu.run(|list| energy(&gpu.device, list, &what).unwrap());
        let got = words(&gpu, &outputs[0], size);
        for (i, &word) in got.iter().enumerate() {
            let i = i as u32;
            // (The wall's pixels right beside the bar have its edge's count, well over the least.)
            assert_eq!(word == UNTOUCHED, thin(i) && thin_kept, "{alike} {i}: {word:08x}");
        }
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

#[test]
fn a_layer_is_written_where_it_has_samples() {
    let Some(gpu) = Gpu::get() else { return };
    make_passes(&gpu.device).unwrap();
    let size = [4, 1];
    let texel = |v: [u16; 3]| [v[0], v[1], v[2], 0].map(u16::to_le_bytes).concat();
    // One, one that is nobody's, one that is no number, and one again.
    let colours = [[0x3c00; 3], [0x3c00; 3], [0x7e00, 0x3c00, 0x3c00], [0x3c00; 3]].map(texel);
    let samples = tex(&gpu, size, DXGI_FORMAT_R16G16B16A16_FLOAT, &colours.each_ref().map(|c| &c[..]));
    let owners = [RAY, NONE, RAY, 0].map(u32::to_le_bytes);
    let owners = tex(&gpu, size, WORDS, &owners.each_ref().map(|c| &c[..]));
    let nothing = buffer(&gpu, &[0; 16]);
    for (groups, writes) in [(None, true), (Some([1, 1, 1]), true), (Some([1, 0, 1]), false)] {
        let outputs = [0, 1].map(|_| all_of(&gpu, size, WORDS, &UNTOUCHED.to_le_bytes()));
        let counted = groups.map(|g| counts(&gpu, g));
        let [a, b] = [0, 1].map(|i: usize| (&outputs[i], WORDS));
        let reads = [(&samples, DXGI_FORMAT_R16G16B16A16_FLOAT), (&owners, WORDS)];
        gpu.run(|list| layer(&gpu.device, list, reads, [a, b], size, counted.as_ref().map(va), va(&nothing)).unwrap());
        for t in &outputs {
            let got = words(&gpu, t, size);
            if writes {
                assert_eq!((got[0], got[1], got[2] & 0x7ff_ffff, got[3]), (ONE, UNTOUCHED, 0, ONE));
            } else {
                assert_eq!(got, [UNTOUCHED; 4]);
            }
        }
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

/// A camera at nought that looks along the axes.
fn view() -> View {
    let mut words = [0f32; 512];
    for i in 0..4 {
        (words[5 * i], words[32 + 5 * i]) = (1.0, 1.0);
    }
    (words[16], words[21], words[27], words[30]) = (1.0, 1.0, -1.0, 0.1);
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    View::of(bytes[..super::rr::VIEW].try_into().unwrap()).unwrap()
}

/// The numbers are those of Tequila's own test of this program (`rrraw_distance_fill_rejects_bad_normals_and_maps_sky`).
#[test]
fn how_far_light_went_is_what_the_rays_say() {
    const FAR: DXGI_FORMAT = DXGI_FORMAT_R16_FLOAT;
    const FACING: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let Some(gpu) = Gpu::get() else { return };
    make_passes(&gpu.device).unwrap();
    let size = [7, 1];
    let hits = [0u16, 0x4000, 0, 0x4a00, 0, 0xbc00, 0].map(|h| [h, 0].map(u16::to_le_bytes).concat());
    let owners = [NONE, RAY, FILLED, RAY, NONE, RAY, RAY].map(u32::to_le_bytes);
    let up = [0u16, 0, 0x3c00, 0];
    let normals = [[0; 4], [0x3c00, 0, 0, 0], up, up, up, up, up].map(|n: [u16; 4]| n.map(u16::to_le_bytes).concat());
    let normals = tex(&gpu, size, FACING, &normals.each_ref().map(|n| &n[..]));
    let depth = all_of(&gpu, size, DXGI_FORMAT_R32_FLOAT, &0.01f32.to_le_bytes());
    let trace = [tex(&gpu, size, TRACED[0], &hits.each_ref().map(|n| &n[..])), tex(&gpu, size, TRACED[1], &owners.each_ref().map(|n| &n[..]))];
    held(&FRAMES).traces = vec![Kept { textures: trace, size, depth: 77, frame: 100 }];
    let camera = view();
    let does = |of: u32, camera: Option<&View>, jitter: [f32; 2], now: u64| {
        let out = all_of(&gpu, size, FAR, &0x1234u16.to_le_bytes());
        gpu.run(|l| distance(&gpu.device, l, (&normals, FACING), ((&depth, DXGI_FORMAT_R32_FLOAT), of), (&out, FAR), (camera, jitter), size, now).unwrap());
        texels::<2>(&gpu, &out, FAR, size).into_iter().map(u16::from_le_bytes).collect::<Vec<_>>()
    };
    let left = [0x1234; 7];
    // As the engine's own reflections go, nothing is done.
    GOES.store(false, Relaxed);
    assert_eq!(does(77, Some(&camera), [0.0; 2], 100), left);
    GOES.store(true, Relaxed);
    let known = does(77, Some(&camera), [0.0; 2], 101);
    let moved = does(77, Some(&camera), [0.4, 0.0], 101);
    let others = [does(78, Some(&camera), [0.0; 2], 101), does(77, None, [0.0; 2], 101), does(77, Some(&camera), [0.0; 2], 101 + FRESH)];
    GOES.store(false, Relaxed);
    held(&FRAMES).traces.clear();
    assert_eq!(known, [0x7bff, 0x4000, 0x4a00, 0x4a00, 0, 0x7bff, 0x7bff]);
    // Another camera than the picture's: only the sky is known.
    assert_eq!(moved, [0x7bff, 0, 0, 0, 0, 0, 0]);
    // Another picture's rays, no camera, too long ago: what the engine's filter left stays.
    assert!(others.iter().all(|o| *o == left), "{others:x?}");
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

#[test]
fn ray_tracing_off_keeps_raw_and_ray_reconstruction_inactive() {
    for (title, setting) in [(None, true), (Some("beer"), false)] {
        let (on, why) = wants_with_rays(wants(title, None, setting), || false);
        assert!(!on && why.is_some_and(|why| why.contains("ray tracing is off")));
        assert_eq!(wants_with_rays(wants(title, None, setting), || true), (true, None));
    }
    assert_eq!(wants_with_rays(wants(None, None, false), || panic!("not asked while it is not wanted")), (false, None));
    assert!(!rr::usable(true, true, false, || false));
    assert!(rr::usable(true, true, false, || true));
    assert!(!rr::usable(false, true, false, || panic!("not asked while it is not wanted")));
}

/// [`view`], from a place `x` to the right.
fn view_from(x: f32) -> View {
    let mut words = [0f32; 512];
    for i in 0..4 {
        (words[5 * i], words[32 + 5 * i]) = (1.0, 1.0);
    }
    (words[16], words[21], words[27], words[30], words[48]) = (1.0, 1.0, -1.0, 0.1, -x);
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    View::of(bytes[..super::rr::VIEW].try_into().unwrap()).unwrap()
}

/// A wall ten metres away. Each picture has other rays.
#[test]
fn light_is_gathered_over_pictures_and_let_go() {
    let Some(gpu) = Gpu::get() else { return };
    make_passes(&gpu.device).unwrap();
    let size = [64, 48];
    let count = (size[0] * size[1]) as usize;
    let depth = all_of(&gpu, size, DXGI_FORMAT_R32_FLOAT, &0.01f32.to_le_bytes());
    let rays = std::cell::RefCell::new(all_of(&gpu, size, WORDS, &RAY.to_le_bytes()));
    let surfaces_of = |rough: u8| all_of(&gpu, size, DXGI_FORMAT_R8G8B8A8_UNORM, &[0xff, 0xf7, 0x7f, rough]);
    let mirror = surfaces_of(5);
    // What the wall shows is flat too, and 10 m from it: towards the edges of the picture rays go further.
    let far: Vec<Vec<u8>> = (0..count as u32).map(|i| {
        let [x, y] = [(i % size[0], size[0]), (i / size[0], size[1])].map(|(at, of)| (at as f32 + 0.5) / of as f32 * 2.0 - 1.0);
        let metres = 10.0 * (1.0 + x * x + y * y).sqrt();
        // (As FP16, from 8 to 32.)
        let exponent = if metres < 16.0 { 3 } else { 4 };
        let bits = ((exponent + 15) << 10) + ((metres / (1 << exponent) as f32 - 1.0) * 1024.0).round() as u16;
        [bits, 0].map(u16::to_le_bytes).concat()
    }).collect();
    let far = tex(&gpu, size, TRACED[0], &far.iter().map(|t| &t[..]).collect::<Vec<_>>());
    let chance = |i: u32, picture: u32| {
        let mut x = (i ^ picture.wrapping_mul(0x85eb_ca6b)).wrapping_mul(0x9e37_79b9) ^ 0x5bd1_e995;
        x = (x ^ (x >> 15)).wrapping_mul(0x2c1b_3c6d);
        x = (x ^ (x >> 12)).wrapping_mul(0x297a_2d39);
        x ^ (x >> 15)
    };
    let light_of = |w: u32| f64::from(w >> 9 & 511) * 2f64.powi((w >> 27) as i32 - 24);
    let smooth = std::cell::Cell::new(0f32);
    // One picture: its light, its frame, where the camera is, its scale. What is laid into the engine's targets comes back.
    let step = |past: &mut Option<Past>, light: &dyn Fn(u32) -> u32, surfaces: &ID3D12Resource, now: u64, x: f32, scale: f32, far: Option<&ID3D12Resource>, show: bool| {
        let texels: Vec<[u8; 4]> = (0..count as u32).map(|i| light(i).to_le_bytes()).collect();
        let output = tex(&gpu, size, WORDS, &texels.iter().map(|t| &t[..]).collect::<Vec<_>>());
        let scales = buffer(&gpu, &[1f32, scale].map(f32::to_le_bytes).concat());
        let turn = Past::turn(past, &gpu.device, size, view_from(x), now).unwrap().unwrap();
        let rays = rays.borrow();
        let what = Energy {
            reads: [(&output, WORDS), (&*rays, WORDS), (surfaces, DXGI_FORMAT_R8G8B8A8_UNORM)],
            exposure: None,
            writes: [(&output, WORDS); 2],
            scales: va(&scales),
            frame: va(&scales),
            counted: None,
            size,
            half: false,
            finite: true,
            rough: ROUGH,
            alike: ALIKE,
            calm: 0.0,
        };
        let more = Gather { depth: (&depth, DXGI_FORMAT_R32_FLOAT), far, view: view_from(x), turn, most: 16, smooth: smooth.get(), show };
        gpu.run(|list| gather(&gpu.device, list, &what, &more).unwrap());
        words(&gpu, &output, size)
    };
    let inner = |i: usize| (8..size[0] - 8).contains(&(i as u32 % size[0])) && (8..size[1] - 8).contains(&(i as u32 / size[0]));
    let of = |words: &[u32]| {
        let light: Vec<f64> = words.iter().enumerate().filter(|(i, _)| inner(*i)).map(|(_, &w)| light_of(w)).collect();
        let mean = light.iter().sum::<f64>() / light.len() as f64;
        (mean, (light.iter().map(|l| (l - mean).powi(2)).sum::<f64>() / light.len() as f64).sqrt())
    };

    // Grain: half the rays meet a light of 4.0, or one of sixteen.
    for one_of in [2, 16] {
        let mut past = None;
        let grain = |now: u32| move |i: u32| if chance(i, now).is_multiple_of(one_of) { FOUR } else { 0 };
        let (mut before, mut after) = ((0.0, 0.0), (0.0, 0.0));
        for now in 0..40u32 {
            let got = step(&mut past, &grain(now), &mirror, now.into(), 0.0, 1.0, Some(&far), false);
            let raw: Vec<u32> = (0..count as u32).map(grain(now)).collect();
            if now == 0 {
                assert_eq!(got, raw, "the first picture is as it came");
            }
            if now >= 24 {
                let ([a, b], [c, d]) = ([of(&raw).0, of(&raw).1], [of(&got).0, of(&got).1]);
                before = (before.0 + a / 16.0, before.1 + b / 16.0);
                after = (after.0 + c / 16.0, after.1 + d / 16.0);
            }
        }
        println!("gathered, one of {one_of}: before {before:?}, now {after:?}");
        assert!((after.0 / before.0 - 1.0).abs() < 0.1, "as bright as it was: {before:?}, {after:?}");
        assert!(after.1 < 0.35 * before.1, "far less grain: {before:?}, {after:?}");
        // What is left is evened out, and as bright. The history does not change by it: without it the next picture is as before.
        smooth.set(0.5);
        let evened = of(&step(&mut past, &grain(40), &mirror, 40, 0.0, 1.0, Some(&far), false));
        smooth.set(0.0);
        let again = of(&step(&mut past, &grain(41), &mirror, 41, 0.0, 1.0, Some(&far), false));
        println!("evened out, one of {one_of}: {evened:?}, and without it {again:?}");
        assert!(evened.1 < 0.45 * after.1 && again.1 > 0.7 * after.1, "less grain: {after:?}, {evened:?}, {again:?}");
        assert!((evened.0 / after.0 - 1.0).abs() < 0.15, "as bright: {after:?}, {evened:?}");
    }

    // With a single picture, as in motion, there is far less grain too, and it is hardly darker.
    smooth.set(0.5);
    for (one_of, most_left, least_light) in [(2, 0.2, 0.9), (16, 0.25, 0.65)] {
        let (mut before, mut after) = ((0.0, 0.0), (0.0, 0.0));
        for now in 0..8u32 {
            let grain = |i: u32| if chance(i, now + 500).is_multiple_of(one_of) { FOUR } else { 0 };
            let got = of(&step(&mut None, &grain, &mirror, now.into(), 0.0, 1.0, Some(&far), false));
            let raw = of(&(0..count as u32).map(grain).collect::<Vec<_>>());
            before = (before.0 + raw.0 / 8.0, before.1 + raw.1 / 8.0);
            after = (after.0 + got.0 / 8.0, after.1 + got.1 / 8.0);
        }
        println!("one picture, one of {one_of}: before {before:?}, now {after:?}");
        assert!(after.1 < most_left * before.1, "less grain: {before:?}, {after:?}");
        assert!(after.0 > least_light * before.0 && after.0 < 1.1 * before.0, "as bright: {before:?}, {after:?}");
    }
    // A spark alone among even light is no brighter than what is around it, in any picture; without evening out it is as it came.
    let spark = |i: u32| if i % 64 % 16 == 8 && i / 64 % 16 == 8 { 0xb402_0100 } else { ONE };
    let mut past = None;
    for now in 0..4 {
        let got = step(&mut past, &spark, &mirror, now, 0.0, 1.0, Some(&far), false);
        assert!(got.iter().all(|&w| (light_of(w) - 1.0).abs() < 0.05), "picture {now}: {:?}", got.iter().map(|&w| light_of(w)).fold(0.0, f64::max));
    }
    smooth.set(0.0);
    assert!((light_of(step(&mut None, &spark, &mirror, 0, 0.0, 1.0, Some(&far), false)[8 * 64 + 8]) - 64.0).abs() < 0.1);

    // Brushed metal: every pixel faces another way, up to 23 degrees off, and another one in each picture. Little of the pictures before counts there,
    // but it is evened out as one surface.
    for (part, moves, most_left) in [(0.5, 0u32, 0.4), (0.5, 4, 0.4)] {
        smooth.set(part);
        let mut past = None;
        let (mut before, mut after) = ((0.0, 0.0), (0.0, 0.0));
        for now in 0..40u32 {
            let faces: Vec<[u8; 4]> = (0..count as u32).map(|i| {
                let [x, y] = [77, 78].map(|n| 2047 - 614 + chance(i, now * 100 + n) % 1229);
                let word = x | y << 12;
                [word as u8, (word >> 8) as u8, (word >> 16) as u8, if moves > 0 { 200 } else { 30 } + (chance(i, now * 100 + 79) % 40) as u8]
            }).collect();
            let brushed = tex(&gpu, size, DXGI_FORMAT_R8G8B8A8_UNORM, &faces.iter().map(|t| &t[..]).collect::<Vec<_>>());
            let grain = |i: u32| if chance(i, now).is_multiple_of(2) { FOUR } else { 0 };
            let aside = (now * moves) as f32 * 10.0 * 2.0 / 64.0;
            let long_there = |words: Vec<u32>| -> Vec<u32> {
                if moves == 0 { words } else { (0..count).map(|i| words[i / 64 * 64 + 8 + i % 16]).collect() }
            };
            let got = of(&long_there(step(&mut past, &grain, &brushed, now.into(), aside, 1.0, Some(&far), false)));
            let raw = of(&long_there((0..count as u32).map(grain).collect()));
            if now >= 24 {
                before = (before.0 + raw.0 / 16.0, before.1 + raw.1 / 16.0);
                after = (after.0 + got.0 / 16.0, after.1 + got.1 / 16.0);
            }
        }
        println!("brushed metal, evened out by {part}, moving by {moves}: before {before:?}, now {after:?}");
        assert!((after.0 / before.0 - 1.0).abs() < 0.1, "as bright as it was: {before:?}, {after:?}");
        assert!(after.1 < most_left * before.1, "far less grain: {before:?}, {after:?}");
    }
    smooth.set(0.0);

    // More rays are wanted than are traced: a third of the pixels, others in each picture, have none and come black. None stays so.
    for now in [0u32, 30] {
        let mut past = None;
        for now in now..now + 6 {
            let gone = |i: u32| chance(i, now + 900).is_multiple_of(3);
            let words: Vec<[u8; 4]> = (0..count as u32).map(|i| if gone(i) { FILLED } else { RAY }.to_le_bytes()).collect();
            rays.replace(tex(&gpu, size, WORDS, &words.iter().map(|w| &w[..]).collect::<Vec<_>>()));
            let got = step(&mut past, &|i| if gone(i) { 0 } else { FOUR }, &mirror, now.into(), 0.0, 1.0, Some(&far), false);
            assert!(got.iter().all(|&w| (light_of(w) - 4.0).abs() < 0.05), "picture {now}: {:?}", got.iter().map(|&w| light_of(w)).fold(f64::MAX, f64::min));
        }
    }
    // Where there are only probes nothing is touched, nor where nothing was traced for want of rays.
    for word in [NONE, FILLED] {
        rays.replace(all_of(&gpu, size, WORDS, &word.to_le_bytes()));
        let mut past = None;
        for now in 0..4u32 {
            let light = |i: u32| if chance(i, now).is_multiple_of(2) { FOUR } else { ONE };
            assert_eq!(step(&mut past, &light, &mirror, now.into(), 0.0, 1.0, Some(&far), false), (0..count as u32).map(light).collect::<Vec<_>>());
        }
    }
    rays.replace(all_of(&gpu, size, WORDS, &RAY.to_le_bytes()));
    smooth.set(0.0);

    // The edge of a thing that is mirrored stays one, once a few pictures count. (In the first ones nobody can tell it from grain: it is softer.)
    smooth.set(0.5);
    let mut past = None;
    let edge = |i: u32| if i % 64 < 32 { FOUR } else { ONE };
    for now in 0..20 {
        let got = step(&mut past, &edge, &mirror, now, 0.0, 1.0, Some(&far), false);
        for (i, &word) in got.iter().enumerate().filter(|(i, _)| now >= 4 && inner(*i)) {
            let there = light_of(edge(i as u32));
            assert!((light_of(word) - there).abs() < 0.1 * there, "evened out, picture {now}, {}: {} is not {there}", i % 64, light_of(word));
        }
    }
    smooth.set(0.0);

    // Light that goes out leaves no trail, and one that is the same in another scale is there at once.
    let mut past = None;
    for now in 0..20 {
        step(&mut past, &|_| FOUR, &mirror, now, 0.0, 1.0, Some(&far), false);
    }
    let got = of(&step(&mut past, &|_| 0x9c02_0100, &mirror, 20, 0.0, 2.0, Some(&far), false));
    assert!((got.0 - 8.0).abs() < 0.05, "{got:?}");
    let mut left = Vec::new();
    for now in 21..33 {
        left.push(of(&step(&mut past, &|_| 0, &mirror, now, 0.0, 2.0, Some(&far), false)).0);
    }
    println!("a light goes out: {left:?}");
    assert!(left[7] < 0.1 * 8.0 && left[11] < 0.03 * 8.0, "{left:?}");

    // A step aside. The wall is 10 m away: 10 * 2 / 64 m is a pixel on it. What a mirror shows from 10 m behind it moves half as far.
    let pixel = 10.0 * 2.0 / 64.0;
    for (rough, steps, moves) in [(5u8, 2.0f32, 1u32), (220, 1.0, 1)] {
        let surfaces = surfaces_of(rough);
        let mut past = None;
        let edge = |at: u32| move |i: u32| if i % 64 < at { FOUR } else { ONE };
        for now in 0..12u32 {
            let at = 48 - now * moves;
            let got = step(&mut past, &edge(at), &surfaces, now.into(), now as f32 * steps * pixel, 1.0, Some(&far), false);
            for (i, &word) in got.iter().enumerate().filter(|(i, _)| inner(*i)) {
                let there = light_of(edge(at)(i as u32));
                assert!((light_of(word) - there).abs() < 0.1 * there, "{rough}, picture {now}, {}: {} is not {there}", i % 64, light_of(word));
            }
        }
    }

    // A frame that is left out, or another size, begins anew; one frame has one turn.
    let mut past = None;
    step(&mut past, &|_| FOUR, &mirror, 5, 0.0, 1.0, None, false);
    assert!(Past::turn(&mut past, &gpu.device, size, view(), 5).unwrap().is_none());
    assert!(Past::turn(&mut past, &gpu.device, size, view(), 6).unwrap().unwrap().old.is_some());
    assert!(Past::turn(&mut past, &gpu.device, size, view(), 8).unwrap().unwrap().old.is_none());
    assert!(Past::turn(&mut past, &gpu.device, [32, 32], view(), 9).unwrap().unwrap().old.is_none());

    // The colours for looking into it: blue without a picture before, then green, and red where another thing was.
    let mut past = None;
    let left = count / 2 + 16;
    let colours = |w: u32| [w & 511, w >> 9 & 511, w >> 18 & 511];
    let first = step(&mut past, &|_| ONE, &mirror, 0, 0.0, 1.0, None, true)[left];
    let mut last = 0;
    for now in 1..20 {
        last = step(&mut past, &|_| ONE, &mirror, now, 0.0, 1.0, None, true)[left];
    }
    let other = step(&mut past, &|_| ONE, &surfaces_of(220), 20, 0.0, 1.0, None, true)[left];
    let which = [first, last, other].map(|w| colours(w).map(|c| c > 0));
    assert_eq!(which, [[false, false, true], [false, true, false], [true, false, false]], "{first:x} {last:x} {other:x}");

    // The right half of that picture has one even light, however grainy what is gathered.
    let mut past = None;
    let got = step(&mut past, &|i| if chance(i, 7).is_multiple_of(2) { FOUR } else { 0 }, &mirror, 0, 0.0, 1.0, None, true);
    let right: Vec<u32> = got.iter().enumerate().filter(|(i, _)| i % 64 >= 32).map(|(_, &w)| w).collect();
    assert!(light_of(right[0]) > 0.5 && right.iter().all(|&w| w == right[0]), "{:x}", right[0]);

    // Where the camera turns, what was in the picture before is found again.
    let turned = |angle: f32| {
        let mut words = [0f32; 512];
        let (s, c) = angle.sin_cos();
        for (at, row) in [[c, s, 0.0], [-s, c, 0.0], [0.0, 0.0, 1.0]].iter().enumerate() {
            for (k, v) in row.iter().enumerate() {
                (words[4 * at + k], words[32 + 4 * k + at]) = (*v, *v);
            }
        }
        (words[15], words[47]) = (1.0, 1.0);
        (words[16], words[21], words[27], words[30]) = (1.0, 1.0, -1.0, 0.1);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        View::of(bytes[..super::rr::VIEW].try_into().unwrap()).unwrap()
    };
    // (About the way it looks, so that the wall stays as far: 6 to 12 pixels where it is looked at, away from the middle.)
    for angle in [0.4f32, -0.4] {
        let mut past = None;
        for now in 0..20 {
            step(&mut past, &|_| ONE, &mirror, now, 0.0, 1.0, None, false);
        }
        past.as_mut().unwrap().view = turned(angle);
        let got = step(&mut past, &|_| ONE, &mirror, 20, 0.0, 1.0, None, true);
        let outside: Vec<_> = got.iter().enumerate().filter(|(i, _)| i / 64 == 24 && (12..16).contains(&(i % 64))).map(|(_, &w)| colours(w)).collect();
        assert!(outside.iter().all(|c| c[1] > 0), "turned by {angle}: {outside:?}");
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}
