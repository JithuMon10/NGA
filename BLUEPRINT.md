# Project NGA — Consolidated Engineering Plan (Rev 3)

> **Strategy:** Cheapest and most informative work first. Config-only experiments come before instrumentation, measurement before optimization, and every optimization is guarded by correctness verification. Frame Generation comes last because it multiplies whatever base frame rate and input latency sit beneath it.  
> **Hardware Target:** Portable across 8 GB VRAM laptops/GPUs, benchmarked on **NVIDIA GeForce RTX 5060 Laptop GPU (8 GB VRAM, Blackwell, PCIe Gen5 x8, 24 GB DDR5 RAM, Windows 11)**.  
> **Repo Hygiene Policy:** No proprietary files, executables, title-derived shader hashes, cache filenames, or log filenames belong in this repository. External per-title profiles and raw captures live strictly outside version control under local app data.

---

## 1. Introduction & Workspace Architecture

**Project NGA** is an optimization-focused patch series over the Rust Scarlett D3D12.X compatibility runtime (`apps/victory` + `crates/victory-*`). All changes are gated behind runtime hardware/budget detection and per-feature rollback switches (`NGA_GOVERNOR=0`, `NGA_REFRESH_ELIDE=0`, etc.) so improvements remain clean, bisect-friendly, and upstreamable.

| Crate / Binary | Role in Runtime Pipeline |
| :--- | :--- |
| `apps/victory` | CLI entry point, launch orchestration (`src/play.rs`), offline pipeline warm-up (`src/warm.rs`), shader translation CLI, and output scaling (`src/native_1440p.rs`). |
| `crates/victory-core` | Config (`config.rs`), gamepad state (`pad.rs`), tracing logs (`logging.rs`), and asset policy checks (`policy.rs`). |
| `crates/victory-pe` / `victory-loader` | Console PE mapping, static TLS redirection, delay-loaded host calls, and frame pacing (`frame_rate.rs`). |
| `crates/victory-hle` | Console OS HLE: DirectStorage (`dstorage.rs`), GameInput + MnK (`gameinput.rs`, `mnk.rs`, `mousehook.rs`), lifecycle/haptics, audio (`xaudio2.rs`), and saves (`xgamesave.rs`). |
| `crates/victory-gpu` | D3D12.X -> PC D3D12 layer: command recording (`list.rs`), host submit/sync (`host.rs`), memory residency (`residency.rs`), host buffer mirrors (`shadow.rs`), texture pools (`pool.rs`, `texture.rs`), descriptor heaps (`descriptor/`), indirect batches (`indirect/`), Streamline DLSS/Reflex/FG (`streamline.rs`), card profiling (`cardmeter.rs`), memory guards (`memguard.rs`), and F1/F3 UI (`host/menu.rs`, `host/panel.rs`). |
| `crates/victory-shader` | RDNA2/GFX10 -> DXIL translator (`emit/`), Wave64 -> Wave32 lowering for 32-lane warps, LDS optimization (`lds.rs`), and ray-query / BVH handling. |
| `crates/victory-formats` | Texture detiling (`texture.rs`), BCPack decompression (`bcpack.rs`), and XMA decoding (`xma.rs`). |
| `crates/victory-pipeline` / `victory-game` | Persistent PSO library cache (`cache.rs`) and host prompt/UI font scaling (`prompts/`). |

---

## 2. Aim & Realistic Targets

Deliver a stable, visually accurate runtime experience within an **8 GB VRAM / 24 GB RAM** laptop envelope:
1. **Zero Visual Regressions:** Root-cause shader fixes for character shading/faces (replacing hardcoded shader bypasses), zero neon surface corruption, full foliage/LOD stability, and balanced interior bounce lighting.
2. **Responsive Native Controls:** Borderless fullscreen, crisp UI scaling, low-latency 1:1 mouse camera & driving (`mousehook.rs` / `mnk.rs`), clean prompt isolation, and controller haptics.
3. **Framerate & Latency Goals:** Break both the **CPU submit wall (`~119 ms` measured in an early indoor session; outdoor scenes observed even lower before Stage 1 baseline)** and the **GPU execution wall (`57–81 ms` -> `12.3–17.6 FPS` theoretical ceiling)**, pairing a healthy base rate with **DLSS Frame Generation** only when base frame times keep input latency responsive.

| Tier | Outdoor Base FPS | Output FPS | Condition |
| :--- | :---: | :---: | :--- |
| **Floor** | `10–12 FPS` | `20–24 FPS` | Stage 2 complete, zero `E_OUTOFMEMORY` crashes |
| **Target** | `16–18 FPS` | `30 FPS` | Stages 2–4 complete |
| **Stretch** | `20+ FPS` | `45–60 FPS` | GPU frame time `< 50 ms` or lower internal render resolution accepted |

*(Realistic assessment: `30 FPS` smooth output is plausible on an 8 GB RTX 5060 Laptop; `60 FPS` is a stretch depending on Stage 0 GPU scaling results.)*

---

## 3. Current Situation (Pre-Baseline Diagnostics)

- **Build System Verified:** Visual Studio 2022 Build Tools (`MSVC 14.44.35207` `link.exe`, `delayimp.lib`), Windows SDK `10.0.26100.0`, `cargo xtask policy` (`454 files ok`), and `cargo check -p victory` all pass cleanly.
- **Hardware Telemetry (`nvidia-smi` + Windows):** RTX 5060 Laptop (`8,151 MiB` VRAM, `3,090 MHz` max boost, `PCIe Gen5 x8`), `24 GB` RAM + `C:\pagefile.sys` at `6,950 MB` (`6,589 MB` peak — **95% saturated**).
- **Early Session Log Signals:**
  - `29,012 MB` committed vs `~31 GB` commit limit (`2,087 MB` free) alongside `16,190 MB` private bytes and `4,657 MB` in host title mirrors, coinciding with **`160` mesh PSO `0x8007000E` (`E_OUTOFMEMORY`) failures**.
  - DXGI local memory reached **`9,374 MB` vs `7,131 MB` budget** (`+2.24 GB` spill over PCIe x8), turning down `1,184` card copies (`pool.rs`, `shadow.rs`, `residency.rs`).
  - Submitting thread spent **`119.4 ms/frame`** (`60.9 ms` in list steps across `47` refresh flushes / `6,420` items where `5,308` copied `0` bytes; `28.5 ms` descriptor sync; `43.3 ms` relay write-watch guards) while GPU spent **`56.9–81.1 ms/frame`** (sitting idle `~70–79 ms` waiting on CPU).
  - Pre-baseline visual notes (`~10–13 FPS` indoors, `~2.5–3.6 FPS` outdoors) come from separate ad-hoc sessions and have not yet been locked to a fixed replay route.

---

## 4. Six-Stage Execution Plan

### Stage 0: Config-Only Experiments *(First — 1 to 2 Days, Zero Code Edits)*
Run each variable **one at a time** against the same route before changing any Rust code:

| Experiment | Question It Answers |
| :--- | :--- |
| **1. Large Pagefile (`32–48 GB` fixed or large system-managed)** | Do the `160` `0x8007000E` mesh PSO failures vanish when commit headroom stops saturating (`29 GB / 31 GB`)? |
| **2. `VICTORY_PIPELINE_WORKERS` sweep (`1`, `2`, `4`)** | Does lowering PSO compile concurrency eliminate host-commit `0x8007000E` failures? |
| **3. DLSS internal-res sweep (`quality`, `balanced`, `performance`, `1080to1440`)** | Is `16–22 FPS` raw GPU rate plausible given the `57–81 ms` GPU wall, and how much RT VRAM/GPU ms does lower render res save? |
| **4. Platform & Spill Audit** | Check AC power, dGPU/MUX mode, Resizable BAR status, HAGS on/off, `PCIe Gen5 x8` active link speed under load, GPU clocks/temps/TGP, and Task Manager "Shared GPU Memory" usage. |

**Stage 0 Decision Gate:**
- If pagefile expansion alone clears `0x8007000E`, Stage 2 simplifies to memory tuning rather than emergency OOM firefighting.
- If lower internal DLSS resolution roughly halves GPU frame time, `30 FPS` target is confirmed realistic.

---

### Stage 1: Clean Baseline & Instrumentation *(2 to 3 Days)*
1. **3-Run Fixed-Route Harness (`VICTORY_BENCH_CSV`, `VICTORY_INPUT_REPLAY`):**
   - Record two deterministic 60-second routes (**Scene A:** Indoor dialogue/cutscene; **Scene B:** Outdoor traversal/heavy geometry) after full shader warm-up.
   - Log `p50`/`p95`/`p99` frame times, DXGI local peak, shared-GPU-memory use, commit peak, `0x8007000E` count, GPU clocks/power/temp (rejecting thermally throttled runs), and label which scene each log matches (separately capturing the `~3 FPS` worst-case outdoor stretch).
2. **GPU Timeline Profile:**
   - Capture one **Nsight Graphics / PIX** trace + `VICTORY_CARD_METER_PIPELINES=1` split by pass, separating true shader/fillrate time from PCIe spill stalls.
3. **CPU Flush vs. Item Profile:**
   - Measure per-flush fixed overhead vs. per-item cost across the `47` refresh flushes (`~0.77 ms/flush`) and `6,420` items (`host.rs`) before designing elision.
4. **Input Latency Tracking:**
   - Log PCL / end-to-end frame latency alongside FPS and define a strict latency ceiling so mouse/driving responsiveness is never sacrificed for fake smoothness.
5. **Local Golden Captures (Stored Outside Git):**
   - Capture reference frames with **FG off** and fixed/no upscaler (ideally pre-upscale), plus a targeted near-black-pixel ratio check across character face regions.

**Stage 1 Exit Gate:** Reproducible 3-run baseline table for Scene A & Scene B + pass-by-pass GPU breakdown + flush vs. item CPU split + latency baseline.

---

### Stage 2: Memory Stability & Residency Governor *(1 to 2 Weeks)*
1. **Host Mirror & Private RAM Audit (`shadow.rs`, `procmem`):**
   - Identify why a `~10 GB` Series S guest footprint holds `~16 GB` private bytes and `~4.6 GB` of shadow mirrors (`4,253` objects). Eliminating redundant host copies reduces both commit limit pressure and VRAM-adjacent allocations.
2. **Static 8 GB Preset (Learn Empirical Thresholds First):**
   - Cap idle pool blocks (`pool.rs`), tighten `shadow.rs` card-window threshold, lower texture soft cap, and **empirically measure the DLSS + Frame Gen DXGI VRAM delta** when toggled rather than guessing reserve size.
3. **Safe Sampled Eviction (`sampled.rs`, `descriptor/host.rs`):**
   - Multi-frame fence aging + telemetry counter logging any evict-then-reuse thrash within `N` frames.
4. **Dynamic Residency Governor (Built Only After Presets Measure Real Working Sets):**
   - Subscribe to **DXGI budget-change notifications**, scale retention/streaming tiers using **measured working-set thresholds** (not unverified `78%/88%` guesses), and enforce **time-based minimum dwell + threshold hysteresis** to prevent LOD/texture flapping. Guard with `NGA_GOVERNOR=0` rollback.

**Stage 2 Exit Gate (3/3 Runs):** `0` `0x8007000E` failures; DXGI local VRAM peak `<= 6,800 MB`; commit peak at least `2 GB` below system commit limit; `p95` frame time no worse than Stage 1 baseline.

---

### Stage 3: CPU Submit Reduction *(2 to 3 Weeks)*
**Target:** `host.rs`, `shadow.rs`, `watch.rs`, `descriptor/host.rs`, `apps/victory/src/warm.rs`

1. **Verification Mode First (`NGA_VERIFY_ELIDED_REFRESH`):**
   - Hash skipped spans against shadow copies; **log and re-check on mismatch** (never panic on transient guest-write races) and support `1-in-N` sampling for soak tests. **Never include verifier overhead in FPS benchmarks.**
2. **Elision & Flush Coalescing:**
   - Implement per-item zero-byte elision and/or flush coalescing guided by Stage 1's per-flush vs. per-item measurement (rollback: `NGA_REFRESH_ELIDE=0`).
3. **Write-Watch & Dirty Tracking (`watch.rs`, `memory.rs`):**
   - Trial `VICTORY_GPU_DIRTY` and `VICTORY_WINDOW_ARENA` behind the verifier to cut the `43.3 ms` Win32 write-watch guard churn.
4. **Descriptor Heap Batching (`descriptor/host.rs`) & Pre-Warm Integrity (`warm.rs`):**
   - Coalesce dirty descriptor slots, defer non-bound page guards, and guarantee zero fallback live PSO compiles during benchmark routes.

**Stage 3 Exit Gate:** CPU submit prep `< 55 ms` (stretch `< 45 ms`), `0` verified elision mismatches over Scene A + Scene B (sampled soak), and golden visual checks unchanged.

---

### Stage 4: GPU Frame Time *(Parallel With Stage 3 — 2 to 3 Weeks)*
Once CPU submit drops below GPU time, GPU execution (`57–81 ms`) becomes the critical path:
1. Re-measure how much of the `57–81 ms` GPU cost disappeared automatically once Stage 2 stopped the `+2.24 GB` PCIe VRAM spill.
2. Cut or optimize top GPU-ms compute/mesh passes identified in Stage 1 Nsight/PIX captures, gating heavy reflection or ray-query passes behind profile options.
3. Pair with optimal DLSS internal render resolution found in Stage 0.

**Stage 4 Exit Gate:** GPU frame time `< 50 ms` on Scene B, sustaining **`16–22+ FPS` raw rendered base rate**.

---

### Stage 5: Visual Correctness & External Profiles *(2 Weeks, Overlapping)*
1. **Fix Facial-Relocation Shader Root Cause (`crates/victory-shader`):**
   - Capture the broken compute shader pass, inspect lowered Wave32 DXIL (`emit/lower.rs` — Wave64-to-Wave32 lane provenance, swizzle, ray-query paths), fix the translation bug, and add a shader unit regression test instead of skipping the pass.
2. **External Runtime Profile (`%LOCALAPPDATA%`):**
   - Keep all title-specific shader hashes, ambient curves, and camera hook tables in an external user profile outside git.
3. **Lighting & Full-Detail LOD (`ambient.rs`, `play.rs`):**
   - Tune interior bounce parameters against Stage 1 golden frames (checking both dark interiors and sunlit exteriors) and re-enable full-detail LOD only once Stage 2 VRAM gates pass safely.

---

### Stage 6: Frame Generation & Launch Presets *(1 Week — Final Stage)*
1. **Decouple Reflex Sleep From PCL Markers (`streamline.rs`):**
   - Separate **"disable Reflex low-latency sleep mode"** from **"keep sending PCL pacing markers"** (rollback switch, off by default until proven safe). Verify per-frame DLSS FG status (`slDLSSGGetState`) and measure both FPS and end-to-end input latency on the RTX 5060.
2. **Exclude UI Overlays (`fg_rect.rs`):** Keep F1/F3 and HUD elements clean during FG.
3. **Final Empirically Calibrated Presets (Respecting Latency Ceiling):**

| Profile | Target Base FPS | Target Output FPS | Best Use Case |
| :--- | :---: | :---: | :--- |
| **Cinematic** | `~15–20 FPS` | `30 FPS` (`2x FG`) | Smooth cutscenes, walking, exploration (higher input latency) |
| **High-Fluidity** | `20+ FPS` | `45–60 FPS` (`2x–3x FG`) | Only if Stage 4 achieves `20+` base FPS cleanly |
| **Low-Latency** | `30 FPS` native | `30 FPS` | Preferred for fast driving & 1:1 mouse aiming if native `30` is reached |

---

## 5. Process & Verification Rules
- **Branching & Rollbacks:** One isolated topic per branch, upstream-compatible commits, and an explicit env-var rollback switch per optimization.
- **Per-Milestone CI Gate:**
  1. `cargo xtask policy` passes (zero unapproved binaries/assets).
  2. `cargo test --locked -p victory-gpu` (plus shader/governor/verifier tests) passes.
  3. 3-run fixed-route benchmark (`p50`/`p95`/`p99`, VRAM/commit peaks, clock/thermal sanity) + local golden-frame checks pass with zero regression.
