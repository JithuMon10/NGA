# Project NGA — RTX 5060 (8 GB VRAM) Engineering Blueprint

> **Scope:** Custom native Win64 build of the Scarlett D3D12.X / RDNA2 shader compatibility runtime, tuned specifically for **NVIDIA GeForce RTX 5060 Laptop GPU (8 GB VRAM, Blackwell SM, 24 GB System RAM, Windows 11)**.

---

## 1. Diagnosed Bottlenecks (From Measured RTX 5060 Session Telemetry)

From local runtime profiling (`victory-nvidia-play-20261130-051415-580.log`):

1. **8 GB VRAM Over-Subscription (`9,374 MB` used vs `7,131 MB` DXGI budget)**
   - **Symptom:** `"no card copy for a title buffer of 64 KiB: the card has 9374 MB in use of a budget of 7131 MB ... 1184 buffers turned down (104 MB)"` + **160 mesh pipelines failed with `0x8007000E` (`E_OUTOFMEMORY`)**.
   - **Impact:** PCIe thrashing between VRAM and system RAM drops outdoor driving/rooftop scenes to `2.5–3.6 FPS` and causes aggressive geometry/LOD stripping.
2. **Submitting Thread CPU Bottleneck (`119.4 ms/frame` CPU vs `56.9–81.1 ms` GPU)**
   - **Symptom:** The GPU sits idle `69.8–79.4 ms/frame` waiting on the CPU submitting thread (`~8.3 FPS` hard CPU ceiling outdoors).
   - **Breakdown:**
     - `60.9 ms` in command list steps (`36.0 ms` flushing `6,420` refreshes across `47` batches where `5,308` copied zero bytes).
     - `28.5 ms` scanning/syncing descriptor heap records (`23.7 MB` guarded view reads).
     - `14.2 ms` hashing & comparing GPU-side shadow copies (`102` hash passes + `349` compare passes).
     - `48.1 ms` on the async copy-back relay thread (`43.34 ms` toggling Windows write-watch guards).
3. **Visual Artifacts & Lighting Accuracy**
   - Uninitialized stand-in reflection passes (`VICTORY_AMBIENT_SPECULAR`) taint vehicles and surfaces green/purple or cause speckled skin noise.
   - Skipping compute pipeline `02384a60fda6f2d0` disables facial mesh relocation (causing black silhouette/floating teeth faces on NPCs).
   - Ray-traced GI bypass leaves indoor rooms without bounce light, turning characters in unlit corners into dark silhouettes.
4. **Frame Generation Pacing (`11 ms` Reflex Stall)**
   - Enabling Reflex low latency alongside DLSS Frame Generation starves the queue on this layer (see upstream analysis around `VICTORY_FG_REFLEX_OFF`).

---

## 2. Target Metrics

| Metric | Current Baseline | Phase 1 Target | Phase 2 Target (With Frame Gen) |
| :--- | :--- | :--- | :--- |
| **Rendered FPS (Indoors / Cutscenes)** | `7–13 FPS` | `20–26 FPS` | **`40–60 FPS` (DLSS FG 2x–3x)** |
| **Rendered FPS (Outdoors / Driving)** | `2.5–6 FPS` | `15–22 FPS` | **`30–45+ FPS` Smooth Lock** |
| **DXGI VRAM Usage** | `9,374 MB` (Over budget) | **`< 6,800 MB`** | **`< 6,900 MB`** |
| **Pipeline `E_OUTOFMEMORY` Failures** | `160+` failed | **`0` failed** | **`0` failed** |
| **Visual Bugs** | Dark NPCs / LOD pop-in / low-res haze | Clean faces, full trees, authentic skin | Clean console-grade output |

---

## 3. Five-Phase Execution Plan

### Phase 0: Toolchain & Private Repo Setup (Today)
- **Private Repo:** `JithuMon10/NGA` cleanly mirrored without upstream game/publisher references.
- **Compiler Prerequisites:** Install **Visual Studio 2022 Build Tools** (`Desktop development with C++` + Windows 11 SDK) so `link.exe`, `delayimp.lib`, and D3D12 delay-load exports (`apps/victory/build.rs`) compile natively under Rust `1.98.1-x86_64-pc-windows-msvc`.
- **Verification Gate:** `cargo check -p victory` and `cargo build --release -p victory` pass cleanly, producing custom `victory.exe`.

### Phase 1: 8 GB VRAM Survival & Zero-OOM Stack (First Code Sprint)
Target files: `crates/victory-gpu/src/pool.rs`, `residency.rs`, `shadow.rs`, `host.rs`, `apps/victory/src/play.rs`
1. **Tighten Idle Pool Blocks for 8 GB Cards:**
   - Override `SPARE_KEPT` dynamically when DXGI local budget `< 8.5 GiB` (cap spare empty 64 MiB blocks instead of hoarding up to `4 GiB` of idle texture slabs).
   - Pull & adapt upstream **PR #4890** (*shrink texture pool blocks + tighter host-pressure VRAM eviction*).
2. **Card Window Budget Tuning:**
   - Configure `VICTORY_CARD_WINDOWS_MB=512` and `VICTORY_CARD_WINDOWS_PERCENT=72` specifically for 8 GB VRAM budgets so shadow vertex/index mirrors don't evict world textures or fail mesh pipelines with `0x8007000e`.
   - Enable `VICTORY_SAMPLED_EVICT=1` + `VICTORY_SLOT_EVICT=1` with safe age thresholds so high-speed driving recycles unloaded city mipmaps instead of stalling at 1 FPS.
3. **Commit Floor Guard for 24 GB RAM:**
   - Ensure `VICTORY_COMMIT_FLOOR_MB=3072` prevents background shader compiler bursts from crashing D3D12 mesh PSO creation.

### Phase 2: Eliminating the 119 ms CPU Submitting Bottleneck (Second Code Sprint)
Target files: `crates/victory-gpu/src/host.rs`, `watch.rs`, `descriptor/host.rs`, `streamline.rs`
1. **GPU-Side Change Detection & Tile Arena:**
   - Evaluate & integrate **PR #4894** (`VICTORY_GPU_DIRTY=1`) and **PR #4922** (`VICTORY_WINDOW_ARENA=1`) to offload CPU write-watch guard overhead (`43.3 ms`) and page hashing (`14.2 ms`).
2. **Skip Redundant Zero-Byte Refreshes:**
   - Profile why `5,308 / 6,420` refreshes per frame copied zero bytes (`36.0 ms` wasted), applying fast-path dirty-epoch checks (**PR #4877** / **PR #4876**).
3. **Precompile Complete Pipeline Cache:**
   - Ensure `known-pipelines.bin` (already ~53 MB locally) pre-warms cleanly with zero skipped stages, eliminating live shader compilation hitches.

### Phase 3: Visual Fidelity ("No Glitches, No Broken Faces, Full Foliage")
Target files: `apps/victory/src/play.rs`, `crates/victory-gpu/src/ambient.rs`, `crates/victory-shader/src/emit/`
1. **Character Faces & Skin:**
   - Keep `02384a60fda6f2d0` (facial mesh relocation) **enabled** by default while keeping heavy heat haze (`731a39171b568298`) skipped.
   - Keep `VICTORY_AMBIENT_SPECULAR=0` and `VICTORY_BVH_MISS=1` to eliminate neon green/purple reflection noise and speckled faces.
   - Integrate **PR #4701** (transparent reflection miss pass).
2. **Lighting Balance:**
   - Tune `VICTORY_AMBIENT` (`0.95`), `VICTORY_AMBIENT_AIR` (`1.3`), and `VICTORY_PROBE_NEUTRAL` (`0.25`) so unlit interiors remain readable without washing out outdoor daylight contrast.
3. **Foliage, Trees & LOD Stability:**
   - Keep `VICTORY_LEVELS_ON_DEMAND=0` and `VICTORY_POOL_SMALL=0` while verifying `VICTORY_SAMPLED_EVICT` does not trigger 1-frame tree flashing; enforce `VICTORY_PIPELINE_WAIT_ALL` with non-blocking low-memory guard (**PR #4754**) so world objects never disappear.
4. **UI & Controls:**
   - Integrate **PR #4634** (anti-aliased F1/F3 UI scaled to height) and native mouse/gamepad auto-prompt separation.

### Phase 4: Reaching Steady 30–60 FPS (DLSS + Frame Gen Tuning)
Target files: `crates/victory-gpu/src/streamline.rs`, `apps/victory/src/play.rs`
1. **DLSS Resolution Sweet Spot for 8 GB 5060:**
   - `--res 1440` with `--dlss balanced` or `quality` (`Series X` visual fidelity) or `1080to1440` for higher base FPS without losing crisp UI/HUD text.
2. **Decouple Reflex From DLSS Frame Gen:**
   - Integrate **PR #4880** (`VICTORY_FG_REFLEX_OFF=1`) to eliminate the ~11 ms queue starvation penalty during Frame Generation.
3. **Blackwell Multi-Frame Generation (2x / 3x / 4x):**
   - Exclude HUD/debug overlays from FG distortion (**PR #4899**).
   - Once base rendered FPS hits `16–22 FPS` reliably, enable `2x` (`32–44 FPS` smooth) or `3x` (`48–60 FPS`) with latency tuning so driving and combat feel responsive without HUD ghosting.

### Phase 5: Benchmarking & Lock-In
- Record reproducible 60-second indoor + driving routes using `VICTORY_BENCH_CSV` + runtime logs.
- Compare `ms/frame`, DXGI local VRAM peak, `0x8007000E` count, and p95 frame time before pushing stable releases to `JithuMon10/NGA`.
