# Project NGA — Engineering Blueprint & Optimization Roadmap (Rev 2)

> **Document Purpose:** Measurement-driven engineering specification for building, profiling, and optimizing a custom Win64 build of the Scarlett D3D12.X / RDNA2 compatibility runtime, designed to be portable across **8 GB VRAM laptops/GPUs** while tuned on our **NVIDIA GeForce RTX 5060 Laptop GPU (8 GB VRAM, Blackwell, PCIe Gen5 x8, 24 GB DDR5 RAM, Windows 11)**.  
> **Repository Policy:** Zero proprietary assets, executables, title-derived caches (`known-pipelines.bin`), or third-party title references belong in this repository. Per-title profiles/hashes live strictly in local runtime configuration outside version control.

---

## 1. Introduction

**Project NGA** is an optimization-focused fork of the Rust Scarlett D3D12.X compatibility runtime (`apps/victory` + `crates/victory-*`). General-purpose defaults either assume high-VRAM/high-RAM desktops (`16–32 GB VRAM`, `32–64 GB RAM`) or rely on blunt static switches that hurt visual fidelity across mixed indoor/outdoor scenes.

Rather than maintaining an isolated fork with brittle per-machine constants, NGA is structured as a **clean patch series over upstream** gated behind **runtime hardware/budget detection** (DXGI VRAM budget class + host commit headroom) and **per-phase rollback switches**, making every improvement testable, bisect-friendly, and upstreamable.

### Workspace Architecture

| Crate / Binary | Role in Runtime Pipeline |
| :--- | :--- |
| `apps/victory` | CLI entry point, launch orchestration (`src/play.rs`), offline warm-up (`src/warm.rs`), shader translation CLI, and output scaling (`src/native_1440p.rs`). |
| `crates/victory-core` | Runtime configuration (`config.rs`), gamepad normalization (`pad.rs`), tracing logs (`logging.rs`), and asset policy checks (`policy.rs`). |
| `crates/victory-pe` / `victory-loader` | Console PE mapping, static TLS redirection, delay-loaded host calls, and frame-rate pacing (`frame_rate.rs`). |
| `crates/victory-hle` | Console OS HLE: DirectStorage (`dstorage.rs`), GameInput + native MnK (`gameinput.rs`, `mnk.rs`, `mousehook.rs`), lifecycle/haptics, audio (`xaudio2.rs`), and saves (`xgamesave.rs`). |
| `crates/victory-gpu` | Core D3D12.X -> PC D3D12 layer: command recording (`list.rs`), host submission/sync (`host.rs`), memory residency (`residency.rs`), host buffer mirrors (`shadow.rs`), texture pools (`pool.rs`, `texture.rs`), descriptor heaps (`descriptor/`), indirect batches (`indirect/`), Streamline DLSS/Reflex/FG (`streamline.rs`), card profiling (`cardmeter.rs`), memory guards (`memguard.rs`), and F1/F3 UI (`host/menu.rs`, `host/panel.rs`). |
| `crates/victory-shader` | RDNA2/GFX10 -> DXIL translator (`emit/`), Wave64 -> Wave32 lowering for 32-lane warps, LDS optimization (`lds.rs`), and ray-query / BVH handling. |
| `crates/victory-formats` | Texture detiling (`texture.rs`), BCPack decompression (`bcpack.rs`), and XMA audio decoding (`xma.rs`). |
| `crates/victory-pipeline` / `victory-game` | Persistent PSO library cache (`cache.rs`) and host prompt/UI font scaling (`prompts/`). |

---

## 2. Aim

Deliver a **verified, glitch-free, console-grade PC runtime experience** within an **8 GB VRAM / 24 GB RAM** laptop thermal and memory envelope:

1. **Zero Visual Regressions (Verified by Golden-Frame Regression Checks):**
   - Properly translated character skin, eyes, lighting, and facial relocation (fixing the root shader translation bug rather than relying solely on bypass lists), zero neon/rainbow surface corruption, and zero cone-stretched geometry.
   - Full foliage, prop, wildlife, and world LOD stability without unintended low-LOD culling or 1-frame texture blinking.
   - Balanced interior bounce estimation without over-exposing daylight scenes.
2. **Authentic Native Controls & Output:**
   - Borderless fullscreen output, properly scaled UI/prompts, responsive 1:1 native mouse camera & driving (`mousehook.rs` / `mnk.rs`), clean input-device prompt isolation, and working controller haptics.
3. **Framerate, Latency & Memory Stability:**
   - Eliminate `0x8007000E` (`E_OUTOFMEMORY`) failures and host/VRAM swap thrashing.
   - Drop both **CPU submit prep time (`119.4 ms`)** and **GPU execution time (`56.9–81.1 ms`)** so raw rendered framerate moves reliably into **`16–22+ FPS` outdoors** (breaking the `56.9 ms = 17.6 FPS` GPU ceiling via VRAM spill elimination, pass profiling, and optimal internal DLSS scaling).
   - Layer **DLSS 4 Frame Generation (`2x`–`3x`, Reflex-decoupled)** on top of a healthy base rate—with FG's own VRAM and GPU time explicitly reserved in the budget—to sustain a **steady `30 FPS` cinematic lock (`45–60 FPS` stretch goal)**.

---

## 3. Current Situation

### A. Verified Toolchain & Hardware Envelope
- **Build Pipeline (Phase 0 Complete):** Visual Studio 2022 Build Tools (`MSVC 14.44.35207` `link.exe`, `delayimp.lib`) + Windows SDK `10.0.26100.0` installed. Both `cargo xtask policy` (`454 files ok`) and `cargo check -p victory` pass natively under `1.98.1-x86_64-pc-windows-msvc`.
- **Target GPU (`nvidia-smi`):** NVIDIA GeForce RTX 5060 Laptop GPU, Driver `596.36`, `8,151 MiB` total VRAM, `3,090 MHz` max boost clock, **`PCIe Gen 5 x8`** bus width (`x8` lanes increase sensitivity to PCIe VRAM spillover).
- **Host Memory & Pagefile (`Win32_PageFileUsage`):** `24 GB` DDR5 RAM + `C:\pagefile.sys` at `6,950 MB` allocated (`6,589 MB` peak usage observed — **95% pagefile saturation**).
- **Private Repo:** `JithuMon10/NGA` is live, policy-compliant, and sanitized.

### B. Pre-Baseline Diagnostic Findings (`victory-nvidia-play-20261130-051415-580.log`)
*(Note: Visual observations from earlier ad-hoc tests—roughly `10–13 FPS` indoors / `2.5–3.6 FPS` outdoors—are treated strictly as pre-baseline indicators. A formal 3-run fixed-route baseline with `p50`/`p95`/`p99` is Step 1 below.)*

Telemetry from our Nov 30 Series S + DLSS Quality session exposed four distinct bottlenecks:

| Bottleneck | Measured Evidence | Key Causal Insights & Open Hypotheses |
| :--- | :--- | :--- |
| **1. Host Commit & Mirror Bloat (`0x8007000E`)** | Process hit **`16,190 MB` private / `29,012 MB` committed** (`2,087 MB` free on system; `C:\pagefile.sys` peaked at `6,589 / 6,950 MB`). `host copies of title memory = 4,657 MB` (`4,253` mirrors). **`160` host mesh PSOs failed with `0x8007000E`**. | `0x8007000E` (`E_OUTOFMEMORY`) during PSO creation is very likely **host commit / driver-memory exhaustion** rather than VRAM alone. Why does a ~10 GB Series S guest profile hold 16 GB private + 4.65 GB host mirrors? We must isolate PSO concurrency (`VICTORY_PIPELINE_WORKERS`), `memguard` commit floor (`VICTORY_COMMIT_FLOOR_MB`), and mirror duplication separately from VRAM. |
| **2. 8 GB VRAM Spill & Static Knobs** | **`9,374 MB` in use vs `7,131 MB` DXGI budget** (`+2.24 GB` over budget); `1,184` buffers turned down (`104 MB`). | `pool.rs` keeps up to `SPARE_KEPT = 64` blocks (`4 GiB`) unless `VICTORY_SPARE_SCALE=1`; `play.rs` forces `VICTORY_CARD_ALL=1`, `VICTORY_TEXTURE_SOFT_MB=3000`, `VICTORY_SAMPLED_EVICT=0`; `shadow.rs` allows card copies up to `80–97%` of budget. Static constants break across scene transitions; needs a dynamic governor. |
| **3. CPU Submit Bottleneck (`119.4 ms`)** | Submitting thread takes **`119.4 ms/frame`** while GPU sits **idle `69.8–79.4 ms/frame`**. **`60.9 ms`** in list steps (`5,308 / 6,420` refreshes copied **0 bytes**, costing `36.0 ms`); **`28.5 ms`** syncing descriptor heaps; **`14.2 ms`** hashing/comparing card copies; **`48.1 ms`** relay (`43.34 ms` Win32 write-watch guards). | Skipping redundant zero-byte refreshes (`36.0 ms`) is the largest single CPU lever, but **must** ship with a debug hash-verification mode so silent staleness cannot sneak in. |
| **4. GPU Execution Wall (`56.9–81.1 ms`)** | `cardmeter` recorded **`56.9–81.1 ms` GPU time** (`81.1 ms` in 246 title lists + 4.3 ms copy updates). | **Arithmetic Reality Check:** Even if CPU prep dropped to `0 ms`, `56.9–81.1 ms` GPU time caps rendering at **`12.3–17.6 FPS`**. Reclaiming PCIe paging from the 2.2 GB VRAM spill may cut part of this, **but Phase 2 alone cannot reach `16–22+ FPS` without explicit GPU profiling & GPU cost cuts**. |
| **5. Visuals, Hashes & FG Pacing** | `play.rs:124` hardcodes `VICTORY_LEAVE_OUT` with `02384a60fda6f2d0,731a39171b568298`; `streamline.rs:2734` forces `set_reflex(true)` whenever Frame Gen is requested. | Bypassing facial relocation (`02384a60fda6f2d0`) is a workaround for an underlying shader translation fault (Wave64->Wave32 / swizzle / ray-query). DLSS Quality at 1440p + FG 3x/4x also consumes scarce 8 GB VRAM that must be explicitly budgeted. |

---

## 4. Revised Priority Order & Engineering Plan

Every phase below ships behind **runtime detection** (DXGI budget / commit class, not GPU model name) + **per-phase rollback env switches** so regressions can be isolated immediately.

---

### Phase 0B — Clean Baseline, Environmental Audit & GPU Timeline Setup *(Do First)*
**Goal:** Establish a single trustworthy benchmark baseline and full CPU + GPU visibility before editing runtime code.

1. **Laptop Environment & Thermal Baseline (`nvidia-smi` + power checks):**
   - Verify AC power plan, dGPU/MUX mode (no iGPU copy path overhead), `PCIe Gen5 x8` under load, and log GPU clock + temperature/power alongside frame times so 60-second thermal throttling never masquerades as a code regression.
2. **3-Run Fixed-Route Harness (`VICTORY_BENCH_CSV`, `host/frame_log.rs`):**
   - Pick two deterministic 60-second routes using `VICTORY_INPUT_REPLAY` (Scene A: Indoor Dialogue; Scene B: Outdoor Rooftop / Driving).
   - Capture 3 runs per configuration (warmed cache, zero shader compilation), reporting **`p50` / `p95` / `p99` frame times**, DXGI local VRAM peak, committed RAM peak, and `0x8007000E` count.
3. **GPU Timeline Profiling Track:**
   - Capture runs with `VICTORY_CARD_METER_PIPELINES=1` (`cardmeter.rs:234`) plus an **NVIDIA Nsight Graphics / PIX** capture to break down the **`56.9–81.1 ms`** GPU budget by pass, separating true shader/fillrate cost from PCIe VRAM-spill stalls.
4. **Baseline Binary Build & Policy Check:**
   - Run `cargo build --release -p victory` and verify `upscaler-check`.

---

### Phase 1 — Host Commit Isolation & Dynamic 8 GB Residency Governor
**Target files:** `crates/victory-gpu/src/residency.rs`, `pool.rs`, `shadow.rs`, `memguard.rs`, `sampled.rs`, `crates/victory-gpu/src/pipeline/make.rs`

1. **Test Host-Commit `0x8007000E` Hypothesis Independently:**
   - **Test 1A (PSO Concurrency):** Sweep `VICTORY_PIPELINE_WORKERS` (`make.rs:1671`, e.g., `1`, `2`, `4`) and `VICTORY_COMMIT_FLOOR_MB` (`memguard.rs:17`) on the fixed route and inspect failure counts.
   - **Test 1B (Pagefile Headroom):** Measure system-managed large pagefile vs current `6,950 MB` (`6,589 MB` peak) to confirm whether host commit limit triggers the `160` mesh PSO rejections.
   - **Test 1C (Mirror & Private RAM Audit):** Instrument `shadow.rs` and `procmem` to determine why a Series S profile holds `16,190 MB` private + `4,657 MB` in host title mirrors (`shadow.rs`), fixing mirror duplication before tuning pool caps.
2. **Dynamic DXGI + Commit Residency Governor (with Hysteresis):**
   - Replace fragile static defaults (`VICTORY_CARD_WINDOWS_MB`, `VICTORY_TEXTURE_SOFT_MB`, `VICTORY_LEVELS_ON_DEMAND`) with a small per-second/per-frame **Residency Governor** driven by live DXGI local budget/usage + `residency::headroom()` and **an explicit Frame Gen reserve** (accounting for DLSS Super Resolution + FG swapchain/history buffer footprint upfront!).
   - *Normal headroom (`< 78%` budget):* Keep full detail (`LEVELS_ON_DEMAND` off), generous texture retention, and optimal card windows.
   - *Elevated pressure (`78–88%` budget, with hysteresis):* Scale `pool.rs` idle blocks (`spare_scale()` / smaller pool slabs), tighten `shadow::card_room_for()` threshold, and engage conservative `VICTORY_SAMPLED_EVICT` (safe multi-frame fence aging so trees never blink).
   - *Critical pressure (`> 88%` budget or host commit low):* Gracefully step down speculative prefetch (`prefetch_limit`) and mipmap streaming bias before hitting `7,131 MB` spill or `0x8007000E`.
   - Gate behind `NGA_GOVERNOR=0` rollback switch and budget-class detection (`budget < 9.5 GiB`).

---

### Phase 2 — CPU Submit Reduction (`119.4 ms` -> Target `< 45–55 ms`)
**Target files:** `crates/victory-gpu/src/host.rs`, `shadow.rs`, `watch.rs`, `descriptor/host.rs`, `apps/victory/src/warm.rs`

1. **Zero-Byte Refresh Elision + Mandatory Hash Verification Mode (`host.rs:14101`, `shadow.rs`):**
   - Build **`NGA_VERIFY_ELIDED_REFRESH=1`** (debug verification mode) FIRST: whenever dirty tracking marks a queued refresh span (`5,308 / 6,420` per frame) as unchanged/elided, hash the skipped guest range against its shadow copy and panic/log on any mismatch.
   - Once verified across Scene A + Scene B, enable fast-path dirty-epoch elision on `refresh_front_spans` (`NGA_REFRESH_ELIDE=0` rollback). Target: reclaim most of the **`36.0 ms/frame`** wasted in empty flushes.
2. **Write-Watch Guard Reduction & GPU Dirty Detection (`watch.rs`, `memory.rs`):**
   - Evaluate upstream GPU dirty-page tracking (`VICTORY_GPU_DIRTY`) and 64 KiB tile windows (`VICTORY_WINDOW_ARENA`) to cut the `43.34 ms` Win32 write-watch guard churn and `14.2 ms` compare passes, A/B-tested under the verification mode.
3. **Descriptor Heap Sync Coalescing (`descriptor/host.rs`):**
   - Cut `28.5 ms/frame` descriptor heap scan/sync stalls by batching contiguous dirty slots and deferring non-bound page guards.
4. **Full Offline Pipeline Cache Integrity (`apps/victory/src/warm.rs`):**
   - Ensure local pre-warming compiles all required pipelines without skipping to fallback live compiles.

---

### Phase 3 — GPU Frame-Time Optimization & Root-Cause Visual Fixes
**Target files:** `crates/victory-shader/src/emit/`, `crates/victory-gpu/src/ambient.rs`, `compose.rs`, `apps/victory/src/play.rs`

1. **Break the `56.9–81.1 ms` GPU Wall:**
   - **Internal Resolution & Upscaler Sweet Spot (Test Early!):** Benchmark `--dlss balanced`, `--dlss performance`, and `1080to1440` alongside `--res 1440 --dlss quality` right after Phase 1. Dropping internal render targets shrinks both RT VRAM footprint and pixel-shader GPU ms immediately on 8 GB cards.
   - **Per-Pass GPU Timeline Cuts:** Use Phase 0B Nsight/PIX + `VICTORY_CARD_METER_PIPELINES=1` data to identify top GPU-ms compute/mesh passes and port batched timestamp/pass wins (e.g., transparent reflection miss pass, wave-wide reflection exclusions).
2. **Fix Facial Relocation Shader Instead of Bypassing (`02384a60fda6f2d0`):**
   - Capture compute pipeline `02384a60fda6f2d0` and inspect its lowered Wave32 DXIL in `crates/victory-shader` (`emit/lower.rs`, Wave64->Wave32 lane provenance / swizzle / ray-query). Goal: fix the translator bug causing black silhouettes so it runs cleanly at low cost instead of relying on `VICTORY_LEAVE_OUT`.
3. **Externalize Per-Title Profiles (`~/.local` / `%LOCALAPPDATA%\victory\profiles\`):**
   - Move any title-specific shader hashes (`02384a60fda6f2d0`, `731a39171b568298`), fallback lighting curves (`AMBIENT`, `AMBIENT_AIR`, `PROBE_NEUTRAL`), and camera hook offsets cleanly into an **external profile TOML outside the repo**.
4. **Golden-Frame Visual Regression Suite (Local Captures Only):**
   - Save baseline reference frames locally (outside git) for Scene A & Scene B and run automated SSIM / perceptual diff checks after any shader, residency, or eviction change to guarantee no silent return of dark faces, cone hair, or blinking foliage.

---

### Phase 4 — DLSS 4 Multi-Frame Generation & Presets (Run Last After Base FPS Stabilizes)
**Target files:** `crates/victory-gpu/src/streamline.rs`, `crates/victory-gpu/src/host.rs`

1. **Reflex Decoupling Toggle (`streamline.rs:1270, 2732–2736`):**
   - Add `VICTORY_FG_REFLEX_OFF` (rollback-capable) so DLSS Frame Generation can run without forcing `set_reflex(true)`, reclaiming any Streamline present sleep stall once base CPU/GPU time is low.
2. **Overlay Exclusion & Final RTX 5060 Profiles:**
   - Keep F1/F3 UI overlays excluded from FG buffers (`fg_rect.rs`).
   - Calibrate final launch presets (**30 FPS Cinematic** with 2x FG + **45–60 FPS High-Fluidity** with 3x FG + DLSS Balanced/1080p) only after base frame times and 8 GB FG VRAM budgets are proven stable across 3-run benchmarks.

---

## 5. Quality Gates & Patch Discipline
- **Upstream-First Branches:** Organize every change cleanly into focused commits/topics (Residency Governor, Mirror Audit, Refresh Elision + Verifier, Shader Fix, Reflex Toggle) so general 8 GB / CPU fixes can stay clean and upstreamable.
- **Zero Regression Checks per Milestone:**
  1. `cargo xtask policy` passes.
  2. `cargo test --locked -p victory-gpu` passes (plus new unit tests for governor hysteresis and elided-refresh hash verification).
  3. 3-run fixed-route benchmark (`p50`/`p95`/`p99`, VRAM peak, commit peak, thermal/clock log) + local golden-frame SSIM check pass without regression.
