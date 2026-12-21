# Water 0.1.0

Water is a custom port (fork) of [Tequila](https://github.com/recompdev/tequila) 0.4.3 for Windows, tuned for lower VRAM use and smoother frame times on 6 GB NVIDIA RTX cards. It is an unofficial community project and is not affiliated with Rockstar Games or Take-Two Interactive.

> **License and credits (GPL-3.0-or-later)**
> Water is free and open-source software licensed under the GNU General Public License v3.0 or later ([LICENSE](LICENSE)).
> It is a fork of **Tequila** by **recompdev** (Xmarc), which is a fork of **VODKA** (`skuza-oss/vodka`). See [ATTRIBUTION.md](ATTRIBUTION.md) for all upstream projects and contributors.
> **No game files, copyrighted game assets, or proprietary NVIDIA/AMD/Intel/Microsoft runtime DLLs are distributed in this repository or its releases.**

## What is different from Tequila 0.4.3

- **Less VRAM:** background VRAM trim and memory management work from Tequila 0.5.0 adapted in: 4 MiB copy heaps, spill recovery, no-pool attribution, idle texture heap rollback, idle copies and RT scratch release, idle RR guides, idle frame generation input copies, geometry heap slack, and smaller RT slabs on small cards.
- **Fewer stutters:** CPU and GPU heap pass work from Tequila 0.5.1, repeated copy skipping, and spread streaming work.
- **Sharper road textures while driving:** urgent disk reads go first, repeated upload checks are skipped, and placement lists are not copied when valid.
- **Defaults for 6 GB cards:** heap feed copies off, deferred lists off, 1 MB geometry chunks, off-lock submission prep on, 3 pipeline workers in play, cold pipeline release off. Each can still be changed with its `LARP_*` environment variable.
- **Tested settings by default:** 1664x936, Series S console, DLSS Ultra Performance with 2x frame generation, ray tracing on, 384 MB stream budget, 5300 MB card budget, 1 MB kept mips, -0.5 mip bias, and the tested `settings.ini` (draw scale 40%, low draw distance, shadows and reflections low, lighting high, GI medium, textures medium, motion blur and depth of field off). You can change any of them in the launcher.
- **Launcher:** Water 0.1.0 branding and low-VRAM launch plan. Automatic updates are off. Water never downloads or installs a Tequila or VODKA release over itself.

## Requirements

| | |
|---|---|
| **OS** | Windows 10 or 11, 64-bit |
| **GPU** | NVIDIA RTX (tested on RTX 4050 Laptop, 6 GB VRAM) |
| **CPU** | 6 cores / 12 threads (tested), AVX2 |
| **RAM** | 16 GB |
| **Game** | Your own unpacked Xbox Series copy of the game (the folder with `game_scarlett_master.exe`) |

AMD and Intel GPUs and other cards were not tested.

## Install

1. Download `water-win64.zip` from the Releases page.
2. Check the SHA-256 against `SHA256SUMS.txt`. In PowerShell: `Get-FileHash .\water-win64.zip -Algorithm SHA256`.
3. Extract the whole zip into a new folder.
4. Run `Water.exe`. The tested 6 GB settings are already selected, so you only need the next two steps before you press Play.
5. Open **Settings → Folders** and select your game folder. Check that the Water engine points to `engine\water.exe` and the shader folder points to `engine\shader-replace`.
6. Open the **Runtimes** tab and install the runtime files it lists. They are not included in the zip.
7. Press **Play**. Shaders and pipelines compile once on the first start; later starts are fast.

## Files in the release

- `Water.exe` - the launcher
- `engine\water.exe` - the engine (Tequila 0.4.3 base with the Water changes)
- `engine\shader-replace\` - the shader pack (211 files)
- `data\7952987A\settings.ini` - the default graphics settings (the tested 6 GB profile)
- `README.md`, `CHANGELOG.md`, `LICENSE`, `ATTRIBUTION.md`, `licenses\`

## Repository layout

- `engine-src\` - engine source tree (a fork of Tequila v0.4.3). Some upstream docs inside it still use the Tequila name.
- `launcher-src\` - launcher source tree (Water 0.1.0).

## Build from source

Engine (from `engine-src\`):

```powershell
cargo build --release -p larp --bin tequila
```

The engine binary is written to `target\release\tequila.exe`. Copy it to `engine\water.exe` next to `Water.exe`.

Launcher (from `launcher-src\launcher\`):

```powershell
npm install
npm run build
cd src-tauri
cargo build --release
```

The launcher binary is written to `src-tauri\target\release\water-launcher.exe`. Copy it to `Water.exe` next to `engine\`.

Build tools: Rust (`x86_64-pc-windows-msvc`), LLVM/Clang, Windows SDK, `dxc.exe`, and Node.js 22 or newer.

## Credits and license

Water 0.1.0 is built on Tequila v0.4.3 and VODKA. All upstream credits and license notes are in [ATTRIBUTION.md](ATTRIBUTION.md). Water is licensed under GPL-3.0-or-later; see [LICENSE](LICENSE).
