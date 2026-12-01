# Project NGA — Engineering Blueprint & Optimization Roadmap

> **Document Purpose:** Technical specification and execution plan for building and tuning a custom Win64 build of the Scarlett D3D12.X / RDNA2 compatibility runtime targeting **NVIDIA GeForce RTX 5060 Laptop GPU (8 GB VRAM, Blackwell, 24 GB DDR5 RAM, Windows 11)**.  
> **Repository Policy:** Zero proprietary assets, executables, or third-party title references. All optimizations operate strictly at the D3D12.X HLE, memory residency, shader translation, and NVIDIA Streamline layers.

---

## 1. Introduction

**Project NGA** is a private, hardware-tailored fork of the open-source Rust compatibility runtime (`apps/victory` + `crates/victory-*`). General-purpose public builds must balance heuristics across everything from 6 GB Turing laptops to 24–32 GB RTX 4090/5090 desktops, resulting in conservative memory limits, over-retained shader/texture pools, and stalled CPU submission paths on mid-VRAM laptops.

By owning the build directly on target hardware, NGA strips cross-vendor compromises and tunes memory budgets, dirty-page tracking, shader pass selection, and NVIDIA Streamline DLSS 4 Multi-Frame Generation (MFG) specifically for an **8 GB RTX 5060 Laptop GPU + 24 GB RAM**.

### Workspace Architecture

| Crate / Binary | Role in Runtime Pipeline |
| :--- | :--- |
| `apps/victory` | CLI entry point, launch orchestration (`src/play.rs`), offline warm-up (`src/warm.rs`), shader translation CLI, and 1440p/resolution setup (`src/native_1440p.rs`). |
| `crates/victory-core` | Runtime configuration (`config.rs`), gamepad normalization (`pad.rs`), tracing logs (`logging.rs`), and repository asset policy helpers (`policy.rs`). |
| `crates/victory-pe` / `victory-loader` | Console PE mapping, static TLS redirection, delay-loaded host calls, and frame-rate pacing (`frame_rate.rs`). |
| `crates/victory-hle` | Console OS HLE: DirectStorage (`dstorage.rs`), GameInput + native MnK (`gameinput.rs`, `mnk.rs`, `mousehook.rs`), lifecycle/haptics, audio (`xaudio2.rs`), and saves (`xgamesave.rs`). |
| `crates/victory-gpu` | Core D3D12.X -> PC D3D12 translation: command recording (`list.rs`), host submission/sync (`host.rs`), memory residency (`residency.rs`), host buffer mirrors (`shadow.rs`), texture pooling (`pool.rs`, `texture.rs`), descriptor heaps (`descriptor/`), indirect draw batching (`indirect/`), Streamline DLSS/Reflex/FG (`streamline.rs`), and F1/F3 UI (`host/menu.rs`, `host/panel.rs`). |
| `crates/victory-shader` | RDNA2/GFX10 -> DXIL translator (`emit/`), Wave64 -> Wave32 lowering for NVIDIA warps, LDS optimization (`lds.rs`), and ray-query / BVH handling. |
| `crates/victory-formats` | Texture detiling (`texture.rs`), BCPack decompression (`bcpack.rs`), and XMA audio decoding (`xma.rs`). |
| `crates/victory-pipeline` / `victory-game` | Persistent PSO library cache (`cache.rs`) and host prompt/UI font scaling (`prompts/`). |

---

## 2. Aim

Deliver a **console-grade, glitch-free PC experience** on an RTX 5060 Laptop (8 GB VRAM, 24 GB RAM):

1. **Zero Visual Glitches or Missing Geometry:**
   - Clean, properly shaded character faces and skin (no silhouette black faces, no rainbow/speckled noise, no cone-stretched hair/heads).
   - No unintended low-LOD ("potato") texture/mesh stripping, no disappearing wildlife/trees/foliage, and no 1-frame shadow/road flashes.
   - Balanced interior bounce-light estimation so dark indoor scenes remain readable without washing out outdoor sunlight.
2. **Authentic Native PC Gameplay:**
   - Borderless fullscreen output, crisp PC UI/subtitle scaling, responsive 1:1 native mouse camera & vehicle steering (`mousehook.rs` / `mnk.rs`), clean keyboard prompts, and working controller haptics/rumble.
3. **Framerate & Pacing Targets:**
   - Lift raw rendered base framerate from **`2.5–10 FPS`** to a clean **`16–22+ FPS` outdoors / `20–26+ FPS` indoors** by eliminating CPU submit stalls and 8 GB VRAM thrashing.
   - Pair high-stability base frames with **NVIDIA DLSS Super Resolution + DLSS 4 Frame Generation (`2x`–`3x`, Reflex-decoupled)** to achieve a **steady `30 FPS` cinematic lock (and `45–60 FPS` stretch target)** with zero `E_OUTOFMEMORY` crashes.

---

## 3. Current Situation

### A. Toolchain & Repo Readiness
- **Private Repo:** `JithuMon10/NGA` is cleanly initialized with all binaries/assets excluded and sanitized against upstream title/publisher strings.
- **Rust Toolchain:** `1.98.1-x86_64-pc-windows-msvc` (`rust-toolchain.toml`) is active.
- **C++ Linker / SDK:** Visual Studio 2022 Build Tools (`link.exe`, `delayimp.lib`, Windows SDK `10.0.26100.0`) is finishing installation via [setup-toolchain.ps1](setup-toolchain.ps1). Native `cargo build --release -p victory` requires `link.exe` + `delayimp.lib` for `apps/victory/build.rs` (`/EXPORT:D3D12SDKVersion,DATA`, `/DELAYLOAD:d3d12.dll`).
- **Local Caches Preserved:** `%LOCALAPPDATA%\victory\cache\pipelines\known-pipelines.bin` (**53.17 MB**) and NVIDIA Streamline SDK v2.14.16 (`sl.interposer.dll`, `nvngx_dlss.dll`, `nvngx_dlssg.dll`) are already cached locally.

### B. Measured Hardware Telemetry (`victory-nvidia-play-20261130-051415-580.log`)
Observed directly on the target **RTX 5060 Laptop GPU (8 GB VRAM, Driver 596.36, Win11)** running Series S + DLSS Quality:

| Subsystem | Observed Measurement | Root Cause in Codebase |
| :--- | :--- | :--- |
| **8 GB VRAM Budget** | **`9,374 MB` in use vs `7,131 MB` DXGI budget** (`+2.24 GB` oversubscribed); `1,184` buffers turned down (`104 MB`) | `pool.rs` keeps up to `SPARE_KEPT = 64` blocks (`4 GiB`) unless `VICTORY_SPARE_SCALE=1`; `play.rs` sets `VICTORY_CARD_ALL=1`, `VICTORY_TEXTURE_SOFT_MB=3000`, and `VICTORY_SAMPLED_EVICT=0`; `shadow.rs` allows card copies up to 80–97% of budget (`891 MB / 1283 MB` max) |
| **Mesh PSO Failures** | **`160` host mesh pipelines failed (`0x8007000E` `E_OUTOFMEMORY`)** | Host process RAM reached `16,190 MB` private / `29,012 MB` committed (`2,087 MB` free on system) while VRAM was over budget during live PSO creation |
| **CPU Submitting Thread** | **`119.4 ms/frame` CPU prep (`~8.3 FPS` ceiling)** while GPU sits **idle `69.8–79.4 ms/frame`** (`56.9–81.1 ms` GPU execution) | `60.9 ms` in command list steps (`36.0 ms` in `47` refresh flushes of `6,420` items where `5,308` copied `0` bytes); `28.5 ms` scanning `23.7 MB` of descriptor heap records; `14.2 ms` hashing/comparing card copies |
| **Copy-Back Relay Thread** | **`48.1–50.1 ms/frame` landing** (`43.34 ms` opening/noting write-watch guards) | Heavy Win32 write-watch guard churn across `398` pieces (`3,813` 4 KiB pages) per frame |
| **Character Faces / Lighting** | Default `play.rs` skips `02384a60fda6f2d0` (facial relocation) unless overridden; dark interiors without RT bounce | `play.rs:124` sets `VICTORY_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298`; `VICTORY_AMBIENT_SPECULAR` off fixes neon vehicles; `VICTORY_PROBE_NEUTRAL` defaults off |
| **Foliage / LOD Trade-Off** | `VICTORY_LEVELS_ON_DEMAND=1` boosts FPS (~10–12) but causes aggressive low-poly LOD/model culling | Disabling `LEVELS_ON_DEMAND` restores crisp textures/models at the cost of VRAM overflow unless texture eviction is fixed safely |
| **DLSS Frame Gen Pacing** | Turning Frame Gen on forces Reflex low latency ON unconditionally | `streamline.rs:2732–2736` (`set_reflex(functions, wanted != 0)`) introduces an `~11 ms` sleep stall noted in `streamline.rs:1268` |

### C. Global Reference Context
Across community RTX 4070 benchmark baselines (1440p -> 4K DLSS Quality, no FG), current upstream builds average **12.7 FPS**, ~**13.7 GB VRAM**, and ~**35 GB RAM**—confirming that our laptop's **`10–13 FPS` indoors / `2.5–3.6 FPS` outdoors** matches global hardware bottlenecks and validates our exact target fixes below.

---

## 4. Target Architecture & 5-Phase Execution Plan

### Phase 0 — Build System Verification
- **Goal:** Verify clean compilation on local MSVC + Windows SDK once VS Build Tools finishes installing.
- **Commands:**
  - `cargo xtask policy`
  - `cargo check --workspace`
  - `cargo build --release -p victory`
- **Done Criteria:** Produces working `target\release\victory.exe` with `D3D12SDKVersion`/`D3D12SDKPath` exported and Streamline DLSS verified via `victory.exe upscaler-check`.

---

### Phase 1 — 8 GB VRAM Budget Control & Zero `E_OUTOFMEMORY`
**Target files:** `crates/victory-gpu/src/pool.rs`, `crates/victory-gpu/src/residency.rs`, `crates/victory-gpu/src/shadow.rs`, `crates/victory-gpu/src/sampled.rs`, `apps/victory/src/play.rs`

1. **Enforce Budget-Scaled Idle Pool Caps (`pool.rs`):**
   - Enable `spare_scale()` (`VICTORY_SPARE_SCALE=1`) by default when DXGI local budget `< 9 GiB` (`residency::small_budget`), capping idle 64 MiB blocks instead of hoarding up to `4 GiB` (`SPARE_KEPT = 64`).
   - Shrink texture pool block size / add tighter host-pressure reclamation so freed texture blocks return to DXGI budget immediately under 8 GB contention.
2. **8 GB Shadow Window & Texture Soft Cap (`shadow.rs`, `play.rs`):**
   - Adjust 8 GB defaults: cap `VICTORY_CARD_WINDOWS_MB` (`256–512 MB`) and `card_room_for()` threshold (`~78–82%` of budget instead of `97%` when `budget < 9 GiB`) so shadow buffers never push DXGI local use past `7,131 MB` and choke mesh PSO creation.
   - Lower `VICTORY_TEXTURE_SOFT_MB` on 8 GB GPUs (`2048–2400 MB` instead of `3000 MB`) while maintaining a `512–768 MB` safety reserve (`budget - 768 MB`).
3. **Safe Sampled Texture Eviction (`sampled.rs`, `descriptor/host.rs`):**
   - Re-enable `VICTORY_SAMPLED_EVICT=1` with conservative age-out framing (multiple untouched frames + fence safety) so high-speed traversal recycles old world mipmaps without causing 1-frame foliage/tree blinking.
4. **Commit-Floor Protection (`residency.rs`, `memguard.rs`):**
   - Keep `VICTORY_COMMIT_FLOOR_MB=3072` on 24 GB hosts so background pipeline builds never trigger driver `0x8007000E` rejections.

**Phase 1 Target:** Local DXGI VRAM usage stays **≤ 6,800 MB / 7,131 MB**, `0` mesh PSO `0x8007000E` failures, and open-world traversal stops dropping to `1–2 FPS`.

---

### Phase 2 — Eliminating the `119.4 ms` CPU Submitting Bottleneck
**Target files:** `crates/victory-gpu/src/host.rs`, `crates/victory-gpu/src/shadow.rs`, `crates/victory-gpu/src/watch.rs`, `crates/victory-gpu/src/descriptor/host.rs`, `crates/victory-gpu/src/land.rs`

1. **Zero-Byte Refresh Elision (`host.rs`, `shadow.rs`):**
   - Target the **`5,308 / 6,420`** no-op refreshes per frame (`36.0 ms` wasted in list steps). Skip queuing/flushing refresh ranges whose write-watch epoch or dirty bitmask is provably unchanged since the last check.
2. **GPU-Assisted Dirty Tracking & Tile Arenas (`watch.rs`, `memory.rs`):**
   - Evaluate/port GPU dirty-page detection (`VICTORY_GPU_DIRTY`) and 64 KiB shared tile windows (`VICTORY_WINDOW_ARENA`) to cut the `43.34 ms` Win32 write-watch guard churn and `14.2 ms` hash passes.
3. **Descriptor Heap Sync Batching (`descriptor/host.rs`):**
   - Reduce `28.5 ms/frame` heap-sync stalling by coalescing dirty page ranges and eliminating redundant heap waits at submission boundaries where possible.
4. **Full Offline Pipeline Pre-Warm (`apps/victory/src/warm.rs`):**
   - Validate `known-pipelines.bin` (~53 MB) compiles 100% of required graphics/mesh/compute PSOs offline with zero runtime black-screen stalls.

**Phase 2 Target:** CPU submit time drops from **`119.4 ms` → `< 45–55 ms`**, unlocking **`16–22+ FPS` raw rendered rate** outdoors and keeping GPU utilization > 85%.

---

### Phase 3 — Visual Accuracy & Clean Rendering
**Target files:** `apps/victory/src/play.rs`, `crates/victory-gpu/src/ambient.rs`, `crates/victory-gpu/src/compose.rs`, `crates/victory-gpu/src/pipeline/`

1. **Facial Relocation & Zero Neon Artifacts (`play.rs`, `ambient.rs`):**
   - Default `VICTORY_LEAVE_OUT` to `"731a39171b568298"` (keep facial mesh relocation `02384a60fda6f2d0` **active** so every NPC face renders with skin/eyes/features instead of dark silhouettes, while skipping heavy heat haze).
   - Keep `VICTORY_AMBIENT_SPECULAR=0` and `VICTORY_BVH_MISS=1` to block garbage/magenta/rainbow surface corruption.
   - Integrate transparent reflection miss support so eyes, water, and windshields look natural.
2. **Balanced Lighting & Contrast (`ambient.rs`):**
   - Calibrate defaults (`VICTORY_AMBIENT=0.95`, `VICTORY_AMBIENT_AIR=1.25`, `VICTORY_PROBE_NEUTRAL=0.25`) so dark interiors are clear without tinting or over-brightening outdoor scenes.
3. **Full Foliage, Wildlife & Asset Fidelity (`play.rs`, `pipeline/make.rs`):**
   - Default `VICTORY_LEVELS_ON_DEMAND=0` and `VICTORY_POOL_SMALL=0` now that Phase 1 handles VRAM safely—restoring full-detail trees, props, and distant geometry without LOD stripping.
   - Ensure `VICTORY_PIPELINE_WAIT_ALL` uses non-blocking deferral for memory-guarded compiles so trees/vehicles never pop out of existence.
4. **UI, Input & Haptics (`crates/victory-gpu/src/host/menu.rs`, `crates/victory-hle/src/mousehook.rs`):**
   - Preserve anti-aliased Segoe UI/Consolas F1/F3 UI scaling, clean prompt auto-switching, `bindings.ini` mouse/keyboard capture, and gamepad rumble.

---

### Phase 4 — DLSS 4 Multi-Frame Generation & 30–60 FPS Pacing
**Target files:** `crates/victory-gpu/src/streamline.rs`, `crates/victory-gpu/src/host.rs`, `apps/victory/src/play.rs`

1. **Decouple Reflex From Frame Generation (`streamline.rs:1270, 2732–2736`):**
   - Add `VICTORY_FG_REFLEX_OFF` toggle (and profile with/without Reflex on RTX 5060). Upstream benchmarks show Reflex sleep gating steals ~11 ms/frame (`27.7 → 37.6 FPS` on RTX 5080 when decoupled).
2. **Exclude UI Overlays From Frame-Gen Artifacts:**
   - Ensure F1/F3 overlays and HUD elements do not corrupt motion vectors or ghost during generated frames.
3. **Optimal Preset Profiles for RTX 5060 (8 GB):**
   - **Cinematic 30 FPS Profile:** `1440p` output + `DLSS Quality` + `FG 2x` + `--fps 30` cap (ultra-sharp visuals, steady frame pacing).
   - **High-Fluidity 60 FPS Profile:** `1080to1440` or `1440p DLSS Balanced` + `FG 3x/4x` (`framegen=3` or `4`, once base FPS reaches `16–20 FPS`).

---

### Phase 5 — Verification & Benchmark Protocol
Every commit modifying runtime behavior must pass:
1. `cargo xtask policy` (asset allowlist compliance).
2. `cargo test --locked -p victory-gpu` (unit & regression suite).
3. Fixed-route **60-second A/B benchmark** using `VICTORY_BENCH_CSV` across:
   - **Scene A (Indoor Cutscene / Dialogue):** Measures median FPS, p95 frame time, face/lighting fidelity.
   - **Scene B (Outdoor Rooftop / High-Speed Traversal):** Measures median FPS, DXGI local VRAM peak (`< 6,800 MB`), `0x8007000E` failures (`0`), and no-op refresh ratio.

---

## 5. Immediate Next Steps
1. Finish Visual Studio 2022 Build Tools install (`link.exe` + Windows SDK).
2. Run first native compile check (`cargo check --workspace` & `cargo build --release -p victory`).
3. Start **Phase 1** implementation & commit each clean, tested improvement incrementally to `JithuMon10/NGA`.
