# Water changelog

## 0.2.0 - new engine base and new launcher

Shaders are prepared again once, because the shader translator and the shader pack changed. Install into a new folder.

### Engine (`engine\water.exe`)

Based on VODKA v0.8.1 (GPL-3.0-or-later). Selected changes were ported; the 0.9.x engine rewrites were not.

**Textures and streaming**
- Urgent reads go first, so road textures arrive in time when driving (Tequila 0.5.0).
- A texture whose read failed or finished only in part is found and read again. A streaming slot is not used again while DirectStorage still works on it (Tequila 0.5.0).
- Realtime streaming queues are drained in order, polled reads are served at once, and waiting reads are protected (VODKA 0.9.1). Switches: `LARP_DSTORAGE_BARRIER_PRIO=0`, `LARP_DSTORAGE_SHIELD=0`.
- The disk cache of unpacked data is not rewritten during play (VODKA 0.9.0).
- Saved draw distance applies when the world loads.

**Long sessions, RAM and VRAM**
- The texture-shape cache has a limit, evicted entries are freed outside its lock, large decompressions are counted, and a refused allocation is tried again after optional copies are freed (Tequila 0.5.2).
- Each shared texture memory tile keeps its place, so that ground does not go missing when VRAM is full (Tequila 0.5.2).
- When the PC runs low on RAM, idle buffers are given back in steps, budgets stop growing, and distant textures lose detail first (VODKA 0.9.1).
- Expired views, idle frame generation and Ray Reconstruction inputs, and DLSS-G command lists are released (VODKA 0.9.0 and 0.9.1).
- Several threads share the GPU heap pass (Tequila 0.5.1).
- Shorter stalls while driving: the game's own small textures that are filled as they are made now go into GPU memory that is already in place. Each one was brought in by itself before, and the frame waited for it. New memory for them is taken only while VRAM is under Water's target. Switch: `LARP_OBJECT_HEAPS=0`.

**Picture**
- Averaged shadow samples, for less grain on and around characters (Tequila 0.5.2), and no dark 8x8 tiles in local shadows (VODKA 0.9.1).
- No rings on concrete roads under headlights (VODKA 0.9.1).
- Fixes for flicker with frame generation or full VRAM, night glass, distant windows and hair.
- **Texture sharpness**: Sharp, Soft or Off with upscaling. A profile with its own mip bias keeps the levels of 0.1.0.
- **Beer RR** (raw reflections), a new option, off by default: sharper, fuller reflections, most of all on water. The game hands its reflections on unfiltered and DLSS Ray Reconstruction cleans them. It needs an RTX card, costs FPS and VRAM (VODKA measured 5% and about 200 MB on an RTX 3070 at 1440p, on top of Ray Reconstruction), and applies at the next start. Best up to 1440p with the Quality mode: past 2.1 million rendered pixels some reflections are left out. Switch: `LARP_RR_RAW` (VODKA 0.9.1, from larp-more-better and Beer by Foxhound).
- **Color filter** (Settings → Graphics → Effects, or F10): takes the yellow tint out of the picture, from 0% to 100%, while you play. At 0%, the default, nothing is changed and nothing extra is drawn. It leaves the brightness alone; Gamma is for that. Switch: `LARP_COLOR_FILTER` (VODKA 0.9.0, by somacoder).
- Beer RR: the denoiser is told of the water in every frame. When nothing said in what order the game's lists would run, Beer RR left the water out, in about four of five frames of two test sessions. It now takes its own copy of the water, which is filled before the denoiser runs and is empty when there is no water. The log counts these cases (`water_filled`, `glass_filled`) and says where the lists stood.
- Beer RR: fewer single frames without it. The frame that starts early no longer takes the place of the one being finished.
- With Beer RR on, the VRAM warning says to turn that off, since it keeps Ray Reconstruction on.
- **16x anisotropic filtering** and **Full-detail reflections**: new options, off by default.

- **Low VRAM (6 GB) is less soft**: DLSS Performance instead of Ultra Performance, sharpening 0.3 instead of 0.2, the game's own texture bias (it was eased by a bias of -0.5), finer textures at a distance, on vehicles and on decorations, and traced sun shadows on medium instead of low, for less grain. Saved profiles change only when the preset is chosen again.
- **Low VRAM (6 GB): sharp interface.** The game draws its map, subtitles and menus in 4K. They were scaled to 936 lines with the scene and then to the screen by Windows. The window now has the screen's size, so the interface and the F9/F10 overlay are drawn at it, and the scene is enlarged with a sharper filter. Only where the screen has at most 1.5 times the pixels of the scene, in borderless mode. Switch: `LARP_NATIVE_WINDOW=0`.
- **Low VRAM (6 GB): sharper near textures while VRAM is free.** The textures nearest the camera, such as signs, are one level below the game's choice instead of two while at least 352 MB of the budget are free. The level goes back when less than 192 MB are left. Switch: `LARP_NEAR_TEXTURES=0`.
- F9 and F10 show VRAM against the real budget (5.0 GB on a 6 GB laptop card). The mark on the bar is where Water starts to trim. The VRAM warning no longer shows while only distant textures are trimmed.
- The game's 240 tiled lighting programs are loaded at the start and waited for. The engine took them for world geometry, whose first draws may be left out while a program loads, and squares of the screen could miss their light for a moment.
- Object boxes for shadow tiles are read wherever the game puts them in its graphics heap. In the first 128 KiB they could be read as empty, which can show as square patches of wrong shadow (Tequila, PR #302).
- The log names each draw that is left out while its program is being made.
- The log says when the game restarts its picture history, and when a compute program starts to read a stand-in for a view that is not ready.
- Each long frame in the log now has a second line that splits the time by step (VODKA 0.9.0 and 0.9.1). Water adds how much of it the processor worked or waited, how much memory Windows read back in, the time spent on copy queue calls and on textures the frame waited for, how many processor threads the game used and how many were idle, and whether VRAM was being trimmed. Switch: `LARP_LOG_HITCH_DETAIL=0`.
- The F9 and F10 overlays show Water's droplet.

- **Interface with DLSS frame generation**: DLSS is told which parts of the screen the map, subtitles, menus and the F9/F10 overlay cover, so it can keep them out of the movement of the scene behind them. This is meant to stop the interface from smearing (Tequila 0.6.0). If Streamline refuses it, frame generation goes on without it. Switch: `LARP_FG_UI_ALPHA=0`.
- Object data that could not be copied in time, because upload memory was short, is copied again at the next chance. Before, objects could keep old data (Tequila 0.6.0). Switch: `LARP_HEAP_MISSED_AGAIN=0`.
- **Keep GPU awake in menus** (Settings → Advanced, or F10), off by default: the graphics card does not slow down in the pause menu and on black screens, for less stutter on the way back. It makes more heat, and stops by itself after three minutes in one menu (Tequila 0.6.0).

**Frame pacing**
- Water starts to trim VRAM later on cards with less than 10 GB: at 4991 MB instead of 4607 MB on a 6 GB laptop card with frame generation, the same as VODKA 0.8.1. The lower limit came from a frame generation reserve in VODKA 0.9.0, made for 12 GB cards. Water may now use up to 384 MB more VRAM, still inside the 5.0 GB budget. Switch: `LARP_FG_RESERVE=1` brings the reserve back.
- Small textures the game fills as it makes them keep their fast path until the budget itself is reached. Before, they lost it at the trim limit, and a frame could wait for them.
- Taken back: sending small uploads to the graphics queue by default, and the higher priority of the texture and cleanup threads. Both came with the build of December 23 and long frames got more common with it.
- **Smooth frame pacing** (VODKA 0.9.0) is on by default. Turn it off in F10, in the launcher, or with `LARP_FRAME_PACING=0`.
- Fixes for frame generation, VSync, Reflex and pacing after loading.
- The frame limiter splits its wait between the game's flip and the final present, against one deadline, so a small timer delay does not move the frames after it (VODKA 0.9.2). It matters where the PC reaches the frame limit. Frame generation keeps its own pacing. Switch: `LARP_PRESENT_GATE=0`.

**Start and input**
- The low memory the game needs is reserved before anything else is loaded. On some PCs another program's module could take it first, and the game did not start (VODKA 0.9.2).
- Copies the game reads back wait for the shader writes they follow (VODKA 0.9.2).
- Left and right click work in the radial wheel inside vehicles again (VODKA 0.9.2).
- A rare stop right after the start, before the first picture, with `0x80000003` at `+0x31f50`: the game could copy shared shader constants into memory it had not set up yet. That copy is now left out until the memory is there. Switch: `LARP_FRAME_HEAP_GUARD=0`.

**Stability and saves (Tequila 0.6.0)**
- A save whose file is held by another program for a moment, such as a virus scanner, is tried again for up to a second instead of failing.
- Neural Rendering settings can be saved while it holds its folder.
- Two fixes for freezes where the game's threads wait for each other. Switches: `LARP_NODE_LOCK_PAIR=0`, `LARP_NODE_WAIT_S=0`.
- Several known crashes in the game's own scripts, such as with the parachute, at a camera cut or at the start of some missions, are caught and the game goes on. Switches: `LARP_PARACHUTE_GUARD=0`, `LARP_SCRIPT_GUARD=0`.

**Defaults**
- `LARP_HEAP_DIRECT=0`, `LARP_DEFER_LISTS=0`, `LARP_GEOMETRY_CHUNK_MB=1` and other 6 GB switches moved out of the engine into the preset Low VRAM (6 GB).
- `LARP_HOST_OFFLOCK_PREP`, `LARP_IN_PLAY_WORKERS` and `LARP_COLD_PSO_EVICT` belong to the old engine and are gone.

### Launcher (`Water.exe`)

- New interface: a side rail with Play, Settings, Saves, Mods, System, Runtimes and Logs. Ctrl+1 to Ctrl+7 switch pages.
- Play shows the preset, the profile, what is ready, and the estimated video memory of your settings.
- After a run of a few minutes, the VRAM figure is the measured one for these settings (median to peak), not the estimate. Settings that stayed inside the budget are no longer called too much for the card.
- The VRAM estimate counts the texture pools at the size they have on your card. It took those of an 8 GB card for every smaller one, which read about 0.4 GB too high on 6 GB. It can go past your budget when settings ask for more. The engine itself still uses the same budget.
- Play shows the FPS of your last run for each set of settings, measured in the open world on your own PC and before frame generation. It needs at least a minute of play.
- Max FPS asks for fewer draws: draw distance 40%, object detail distance 0.25, crowds and traffic 25%. Pick the preset again to get this in an existing profile.
- **Presets fit your PC.** They look at the graphics card, its memory, the screen and the processor when you pick them. A profile you already have does not change until you pick a preset again.
  - Quality uses native DLSS (DLAA), Ultra Quality or Quality, whichever your card has the speed and the memory for at your resolution.
  - **Balanced has steps for each size of card**: 6, 8, 10, 12, 16 and 24 GB. From 10 GB it adds 16x anisotropic filtering, then better sun shadows, local shadows and reflections, and lighting and water. Quality is one step ahead of it. A card without speed to spare at your resolution stops at the first step. The first start after a change prepares some shaders again.
  - Quality turns on Beer RR on fast RTX 40 and 50 cards with 12 GB or more, at 1080p, on some at 1440p, and with the fastest at 4K in the Performance mode. The preset picked by itself on the first run leaves it off.
  - **Quality uses the console profile Series X** where the card has 12 GB or more and the speed for it. On a 4K screen it then goes down to Balanced or Performance upscaling if it has to, which is still a sharper picture than the 1440p of Series S. All other cards stay on Series S, and Series X can be picked by hand on any of them. Another preset goes back to Series S if Quality had changed it.
- **PS5 Pro sets the whole picture.** It changed the detail settings only, so on top of Low VRAM or Max FPS the upscaler stayed on Performance and the textures coarse. It now brings the picture of Quality with it and leaves Low VRAM behind. Frame generation stays as it is. Another preset can be picked on top, and Undo goes back whole. Low VRAM takes its place whole, and Series S or X takes back all it set and gives the preset its own detail for the card again. Series X on top of Low VRAM works the same way, with the picture of Balanced.
  - On 6 GB cards, Balanced and Quality use textures one level down and less memory for hair and ray tracing.
  - With fewer than 16 processor threads, draw distance and crowds are shorter in all presets but Max FPS and Low VRAM.
  - The lines under Max FPS and Balanced name the memory of your own card.
- Turning on Beer RR also turns on DLSS and Ray Reconstruction. Turning off one of those turns it off.
- Reflex Frame Warp cannot be turned on for now: the page its file came from was taken down.
- **Launcher shortcut** (Settings → Launcher): puts a shortcut on the desktop that opens Water. The other shortcut still starts the game directly.
- The first run picks a preset for the card: 6 GB, 8 to 11 GB, or 12 GB and more. It is applied once and never to saved settings.
- The memory estimate counts 5.0 GB as usable on a 6 GB laptop card, which is what Windows gives it. It said 4.8 GB before the first measured session. Cards with 8 GB and more keep their numbers.
- Low VRAM (6 GB) is an optional preset. A config from 0.1.0 with that tuning keeps it.
- Themes: Abyss, Lagoon, Twilight, Paper, Vice, Ocean and Leonida. Saved custom colors stay.
- A maximized window no longer covers the taskbar.
- Updates stay off. The choice of older VODKA or Tequila versions is gone.
- Shader check pinned to the 0.2.0 pack (212 files).

## 0.1.0 - first public release

First public release of Water, a custom port of Tequila 0.4.3 tuned for 6 GB NVIDIA RTX cards.

### Engine (`engine\water.exe`)

- Based on Tequila v0.4.3 (GPL-3.0-or-later, fork of VODKA). Reports version 0.4.3.
- VRAM trim and memory management work adapted from Tequila 0.5.0: background VRAM trimmer, 4 MiB copy heaps, spill recovery, no-pool attribution, idle texture heap rollback, idle copies and RT scratch release, idle RR guides, idle frame generation input copies, geometry heap slack, and smaller RT slabs on small cards.
- Stutter fixes from the 0.5.1 work: multi-threaded GPU heap pass, skipped repeated copies, earlier heap pass work, and other CPU overhead reductions.
- Road texture fix: DirectStorage urgent reads go first, repeated upload checks are skipped, and placement lists are not copied when valid.
- New default engine switches, chosen after testing on the 6 GB machine:
  - `LARP_HEAP_DIRECT=0` (parallel heap feed copies)
  - `LARP_DEFER_LISTS=0` (deferred lists off)
  - `LARP_GEOMETRY_CHUNK_MB=1`
  - `LARP_HOST_OFFLOCK_PREP=1`
  - `LARP_IN_PLAY_WORKERS=3`
  - `LARP_COLD_PSO_EVICT=0` (cold pipelines are not let go)
  Every switch can still be changed with its environment variable.

### Launcher (`Water.exe`)

- Water 0.1.0 branding and low-VRAM launch plan.
- New installs start with the tested 6 GB settings: 1664x936, Series S console, DLSS Ultra Performance with 2x frame generation, ray tracing on, 384 MB stream budget, 5300 MB card budget, 1 MB kept mips, mip bias -0.5, Ultimate Edition and Vice City Pack on, and the tested `settings.ini` (shipped as `data\7952987A\settings.ini`). Saved configs keep their own values.
- Automatic updates are off. "Check for updates" reports the current version, and no older versions are offered. Water never downloads or installs a Tequila or VODKA release over itself.
- Shader audit pinned to the 0.4.3 shader pack (211 files).

### Notes

- First start compiles shaders and pipelines once.
- No game files and no runtime DLLs are shipped. Install runtimes from the launcher's Runtimes tab.
