# Third-Party & Upstream Attribution

Water is free and open-source software distributed under the GNU General Public License v3.0 or later ([LICENSE](LICENSE)).

**Water 0.2.0** is a custom port (fork) of **VODKA** v0.8.1 by **skuza**. It adds selected changes from VODKA v0.9.0 to v0.9.2, texture, memory and stability work from **Tequila** v0.5.0 to v0.6.0 by **recompdev** (Xmarc), VRAM-aware presets, and a new launcher interface. Water 0.1.0 was a fork of Tequila v0.4.3. Water is not affiliated with skuza, recompdev, Rockstar Games or Take-Two Interactive.

VODKA, Tequila and Water build upon and adapt code and fixes from the following upstream open-source projects and community contributors:

## Upstream Projects
- **VODKA** (`skuza/vodka`, GPL-3.0-or-later): the engine and launcher base (v0.8.1), and selected streaming, frame pacing, memory, Ray Reconstruction, shader and launcher fixes from v0.9.0 to v0.9.2. VODKA is a fork of **larp**.
- **Tequila** (`recompdev/tequila`, v0.4.3 to v0.6.0, GPL-3.0-or-later): urgent streaming reads, repair of half-loaded textures, shared texture tile and descriptor fixes, long-session memory limits, the parallel heap pass, averaged shadow samples, tuned replacement shaders, and the interface, save, freeze and crash fixes of v0.6.0.
- **larp-more-better (LMB)** v0.8.1 and **Beer** (`readmet3xt-lab/Beer-by-Foxhound`) (GPL-3.0-or-later): **Beer RR**, the raw reflections for DLSS Ray Reconstruction. The reflections are Beer by Foxhound's, the engine work larp-more-better's. Water uses the port that **tomk134** and **skuzadev** made for VODKA v0.9.1.
- **larp-more-better (LMB)** (up to v0.7.0, GPL-3.0-or-later): stability and crash guards (`crashguard`, `recguard`, `rtultra`, WDDM paging-stall watchdog), visual safety clamps, native ray-tile sorting fixes, whole-refresh VSync, lock-free 64 KiB shadow radix page table, the ray-tile sort group wait and the weather fix.
- **Whiskey** (`nerofrizzy`, GPL-3.0-or-later): core v0.4.0 performance, streaming, shader, and submission optimization work, subrender worker expansion, and paired shadow improvements.
- **NEAT** (`clemthohere/NEAT-Xbox-compatibility-layer`, v0.2.0, GPL-3.0-or-later): opt-in raw sun and lamp shadows for Ray Reconstruction and the RR guide decode fix.
- **larp-weather-fix** (`sov87`, GPL-3.0-or-later, via larp-more-better): the weather cycle fix.
- **Beer** (`readmet3xt-lab/Beer-by-Foxhound`), **Darner** (`tyr0nsur/Darner`) and **DarlingLucia** (GPL-3.0-or-later): smaller fixes adapted in earlier releases.

## Libraries & Community Contributions
- **D3D12 Memory Allocator (D3D12MA)** by **AMD** (MIT): GPU memory allocation backend (see `licenses/D3D12MA-LICENSE.txt` and `licenses/D3D12MA-NOTICES.txt`).
- **VI-Ultrawide** by **outcome**: ultrawide aspect-ratio support (see `licenses/VI-Ultrawide-CREDITS.txt`).
- **LarpCity** (`gamingwithhomie69/larpcity`), **deebsy**, **SASKOMANDO** & **wh0am-i**: warm pipeline manifest foundation and mod loader support.
- **lobomfz** (`VIctory-xmem`): memory utilities.
- **@ddxsuperman**: `LARP_HEAP_DIRECT` direct-heap path.
- **tomk134**: experimental Reflex Frame Warp support.
- **Yol**, **Mj** & **Toxik**: in-game testing of the 0.4.3 T-pose fix.
- **Devcloud**: tracking down the 0.4.3 ASI mod clash.
- **Devcloud**, **saintsrfb**, **Dark**, **Wr250r**, **exotxmarzog** & **Aces**: testing the 0.5.0 builds (stutters, crashes, DLSS 5, Support Bundles).
- Authors and reporters named in the ported VODKA changes: **@Baboi2**, **@fromthemoonx**, **@Gaetarra**, **@HabibX34**, **@hodenbaer**, **@Ibn-batutta**, **@j5bak928-a11y**, **@lighterme**, **@Lucas_M54**, **@luciforge-sh**, **@man4red**, **@Nik1313132**, **@tckqt**, **@twinsticks** and **@somacoder** (color filter). Co-authors: **andrewpozdnakov7-jpg**, **Cuk-o**, **fantastic-candy**, **Finesse9x**, **LarpedChimera**, **lixonik**, **Mathis Hoarau**, **notgoodatstocks**, **nvdw1** and **Sting Zhang**.
- **Community testers on Fluxer**: live testing, bug reports, and validation across 6–16 GB+ GPUs.
