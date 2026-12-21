# Water changelog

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
