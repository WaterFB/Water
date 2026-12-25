# Water 0.2.0

Water is a custom port (fork) of VODKA 0.8.1 by skuza (its own page is offline now) for Windows, with selected fixes from VODKA 0.9.0 to 0.9.2 and from [Tequila](https://github.com/recompdev/tequila) 0.5.0 to 0.6.0. It is made for NVIDIA RTX cards from 6 GB to 12 GB and more. It is an unofficial community project and is not affiliated with Rockstar Games or Take-Two Interactive.

> **License and credits (GPL-3.0-or-later)**
> Water is free and open-source software licensed under the GNU General Public License v3.0 or later ([LICENSE](LICENSE)).
> Its engine is a fork of **VODKA** by **skuza**, with work from **Tequila** by **recompdev** (Xmarc). See [ATTRIBUTION.md](ATTRIBUTION.md) for all upstream projects and contributors.
> **No game files, copyrighted game assets, or proprietary NVIDIA/AMD/Intel/Microsoft runtime DLLs are distributed in this repository or its releases.**

## What is new in 0.2.0

- **New engine base.** VODKA 0.8.1 instead of Tequila 0.4.3. It is not a 0.9.x build: only chosen fixes were ported.
- **Textures while driving.** The Tequila 0.5.0 fixes for late road textures and half-loaded textures, and VODKA 0.9.1's streaming order and read protection.
- **Long sessions.** The Tequila 0.5.2 fixes for RAM growth, streaming freezes and video memory, and VODKA 0.9.1's protection when the PC runs low on RAM.
- **Defaults for every card.** The 6 GB tuning is no longer the default. It is now the optional preset **Low VRAM (6 GB)**.
- **New launcher.** A new Water interface with Play, Settings, Saves, Mods, System, Runtimes and Logs.

The full list is in [CHANGELOG.md](CHANGELOG.md). What was left out, and why, is in [DECISIONS.md](DECISIONS.md).

## Presets

On the first run Water picks a preset for your card. You can change it at any time under **Play** or **Settings → Graphics**. Saved settings are never replaced.

| Video memory | Starts on | Console quality |
|---|---|---|
| 6 GB | Max FPS, with textures two levels down | Series S |
| 8 to 11 GB | Balanced | Series S |
| 12 GB or more | Quality | Series X on fast cards, else Series S |

The presets fit your PC when you pick them. **Quality** uses native DLSS (DLAA), Ultra Quality or Quality. **Balanced** and Quality add detail in steps for 10, 12, 16 and 24 GB cards. Textures follow your video memory, and draw distance and crowds follow your processor. The card speeds behind this are estimates, so if a preset is too heavy, pick the next one down.

If a 6 GB card stutters or runs out of memory, choose **Low VRAM (6 GB)**. It is based on the setup that Water 0.1.0 used for everyone: 1664x936 with DLSS Performance, 384 MB stream budget, 5300 MB card budget, 1 MB kept mips, short draw distance, and smaller engine memory blocks. Another preset undoes all of it.

**Beer RR** (Settings → Graphics) gives sharper reflections with DLSS Ray Reconstruction. It is off until you turn it on, or until you pick Quality on a fast RTX 40 or 50 card with 12 GB or more. The weather fix and the rain fix are off until you turn them on. So is frame generation on the first run; picking a preset turns it on. 16x anisotropic filtering and full-detail reflections come on only with Balanced or Quality on fast cards with 10 GB or more. **The weather fix can block one story mission.** Turn it off if a mission does not continue.

## Known issues

- **Lights on water at night can flicker.** It comes from the game's own reflections, with and without Beer RR, and shows most at a low render resolution such as Max FPS.
- **Faint squares in the sky or on the road** can show when you drive toward a low sun. If you see them, turn **Dark screen edges** off (Settings, Graphics, Effects) and restart the game.
- **Beer RR needs video memory.** On a 6 GB card it goes over the budget, which can cost FPS.
- Presets leave the settings under **Advanced** as they are. Use the reset button there to undo your own changes.

## Requirements

| | |
|---|---|
| **OS** | Windows 10 or 11, 64-bit |
| **GPU** | NVIDIA RTX, 6 GB VRAM or more |
| **CPU** | x86-64-v3 with AVX2, 6 cores / 12 threads |
| **RAM** | 16 GB |
| **Game** | Your own unpacked Xbox Series copy of the game (the folder with `game_scarlett_master.exe`) |

AMD and Intel cards are not supported or tested.

## Install

1. Extract the whole `water-win64.zip` into a new folder. Do not extract it over an older version.
2. Run `Water.exe`. The first run asks for your game folder, shows the preset it picked, and lets you bring your saves.
3. Water installs the runtime files that your card needs from their official sources. You can see and repair them under **Runtimes**.
4. Choose **Prepare shaders**, or press **Play**. Shaders are made once after each engine update.

### Update from Water 0.1.0

Install into a new folder. Bring your saves over with **Saves → Import from another install**, which makes a backup first. If you copy `water-config.json`, change the paths inside it: 0.1.0 wrote full paths, so the new version would otherwise use the old folder.

## Files in the release

- `Water.exe` - the launcher
- `engine\water.exe` - the engine
- `engine\shader-replace\` - the shader pack (212 files). It must match the engine, so do not mix it with another version.
- `README.md`, `CHANGELOG.md`, `DECISIONS.md`, `ATTRIBUTION.md`, `LICENSE`, `licenses\`

Automatic updates are off. Water never downloads or installs a VODKA or Tequila release over itself.

## Repository layout

- `engine-src\` - engine source tree (a fork of VODKA v0.8.1). Upstream documents inside it still use the VODKA name.
- `launcher-src\` - launcher source tree. Its build also reads `crates\larp-game` and `shaders\replace` beside it.

## Build from source

Engine (from `engine-src\`):

```powershell
$env:DXC = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\dxc.exe'
$env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
cargo build --release --locked -p larp --bin vodka
```

Copy `target\release\vodka.exe` to `engine\water.exe` next to `Water.exe`. The shader pack is written to `target\shader-replace`; `scripts\build-release.ps1` shows which files belong in a release.

Launcher (from `launcher-src\launcher\`):

```powershell
npm install
npm run build
cd src-tauri
cargo build --release
```

Copy `src-tauri\target\release\water-launcher.exe` to `Water.exe` next to `engine\`. Set the same `VODKA_BUILD_ID` for both builds, so that the launcher knows they belong together.

Build tools: Rust 1.98.1 (`x86_64-pc-windows-msvc`), LLVM/Clang, Windows SDK 10.0.26100 with `dxc.exe`, and Node.js 22 or newer.

## Credits and license

All upstream credits and license notes are in [ATTRIBUTION.md](ATTRIBUTION.md). Water is licensed under GPL-3.0-or-later; see [LICENSE](LICENSE).
