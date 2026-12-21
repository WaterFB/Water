# Tequila (`tequila.exe` & `tequila-launcher.exe`)

**[💬 Join Tequila on Fluxer](https://fluxer.gg/bRXXJq3X)** · **[☕ Support on Buy Me a Coffee](https://buymeacoffee.com/recompdev)**

**Tequila v0.4.0** is a Windows D3D12 compatibility runtime and custom desktop launcher compiled with **Fat LTO (`x86-64-v3` / AVX2, `codegen-units=1`)**, focused on clean visuals, smooth frame pacing, and rock-solid stability across 8 GB to 16 GB+ GPUs and modern multi-core CPUs.

> **License & Upstream Attribution (GPL-3.0-or-later)**  
> Tequila is free and open-source software licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)), built on **[skuza-oss/vodka](https://github.com/skuza-oss/vodka)** with selected fixes adapted from **larp-more-better (LMB)** and community contributors (see [ATTRIBUTION.md](ATTRIBUTION.md)).  
> **No game files, copyrighted assets, or proprietary NVIDIA/AMD/Intel runtime DLLs are distributed in this repository or its releases.**

## Community & Support

- **Chat, updates & support:** [Tequila on Fluxer](https://fluxer.gg/bRXXJq3X)
- **Support development:** [Buy Me a Coffee](https://buymeacoffee.com/recompdev)

---

## What's New in v0.4.0

- **Redesigned Launcher & Overlays:** centered 16:9 (`1280×720`) launcher with a unified dark layout, sliding segmented controls, Fluxer & Buy Me a Coffee shortcuts, a skippable 2 s signature startup intro, new Tequila F9 performance HUD + pipeline progress card, and smoother F10 menu rendering (including automatic DLSS Frame Generation pause while F10 is open).
- **Visual & Shadow Fixes:** fixed disappearing car windows/taillights, eliminated perforated glass flicker under DLSS SR/RR, fixed horizon rectangle artifacts and black sky squares, restored live pre-DLSS texture sharpness (`mip_bias`), fixed TAA2 tile flicker, added pre-UI hudless output for FSR FG, and guarded broken `[untested]` shadow/VRS/foliage toggles.
- **Smoothness & Multi-CPU Scaling:** restored Tequila 0.2 smoothness defaults (`HybridAuto` P/E-core scheduling, spin-then-yield locks, tuned thin workers), automatic 8-worker recording on 16+ thread CPUs (5 workers on 6-core CPUs), lock-free shadow radix table, faster per-submission prep, and fixed Reflex / FSR FG / XeFG frame-cap & VSync pacing.
- **8–12 GB VRAM & Multi-GPU Support:** restored `100%` default draw distance, fixed `< 15 GiB` mip eviction stalls, added bounded OOM commit give-back and tighter 8–10 GB pool caps, refreshed the **PS5 Pro preset** (with `< 14 GiB` medium texture streaming), and gated NVIDIA-only paths cleanly for AMD Radeon and Intel Arc GPUs.
- **Stability Guards:** added freed child-entity, record-set truncation, RT Ultra, and WDDM paging-stall watchdog protections.

Full release history: [CHANGELOG.md](CHANGELOG.md).

---

## Recommended Hardware

| Component | Entry (8–10 GB VRAM) | Recommended (12 GB VRAM) | High-End (16 GB+ VRAM) |
|---|---|---|---|
| **GPU** | DXR-capable RTX 20/30/40, RX 6000/7000/9000, or Intel Arc | RTX 4070 / 4070 SUPER / RX 7800 XT+ | RTX 4080 / 4090 / 5070 Ti+ |
| **CPU** | 6C/12T with AVX2 (`x86-64-v3`) | 8C/16T (Ryzen X3D or Intel Hybrid) | 8C–16C X3D / Intel 13th–14th Gen |
| **RAM** | 16 GB *(disable pipeline RAM retention if tight)* | 32 GB | 32 GB+ |
| **Storage** | SSD / NVMe SSD | NVMe SSD | PCIe 4.0 NVMe SSD |
| **OS** | Windows 10/11 64-bit | Windows 11 64-bit, HAGS + VRR | Windows 11 64-bit, HAGS + VRR |

---

## Quick Start & Updating

- **Updating from an earlier Tequila release:** open **`tequila-launcher.exe`** and click the version button at the top right for a 1-click update, or extract **`tequila-win64.zip`** into a fresh folder. Your saves and `settings.ini` are preserved.
- **Fresh install:** download **`tequila-win64.zip`** from **Releases**, extract it, run **`tequila-launcher.exe`**, select your game folder, and install the official runtimes from the **Runtimes** tab.
- **First launch:** shaders will recompile once due to updated shader passes; subsequent launches are fast.
- **Mods & advanced tuning:** see [docs/mods.md](docs/mods.md), [docs/frame-warp.md](docs/frame-warp.md), and [docs/RECOMMENDED_CONFIG.md](docs/RECOMMENDED_CONFIG.md).

---

## Building from Source (Windows x64)

Requirements: Rust toolchain (`x86_64-pc-windows-msvc`), LLVM/Clang, Windows SDK, `dxc.exe`, and Node.js 22+ (for the launcher frontend).

```powershell
$env:TEQUILA_BUILD_ID = "0.4.0"
$env:RUSTFLAGS = "-C target-cpu=x86-64-v3 -C lto=fat -C codegen-units=1"
cargo build --release --locked -p larp --bin tequila
```

The compiled engine binary is output to `target\release\tequila.exe`.
