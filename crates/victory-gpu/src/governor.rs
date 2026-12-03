//! Budget-aware memory residency governor with hysteresis and minimum dwell time.
//!
//! Keeps `<= 8 GiB` VRAM adapters and `<= 24 GiB` hosts out of paging stalls and
//! OOM failures without static brittle guesses:
//! - Measures local DXGI budget, usage, available commit, and observed DLSS / FG
//!   footprints.
//! - Subscribes to DXGI budget-change notifications (`IDXGIAdapter3`) and polls
//!   non-blockingly on each frame tick / residency sweep.
//! - Applies asymmetric thresholds (`78%` / `88%` downshift, `74%` / `84%`
//!   upshift) plus a `2,000 ms` minimum dwell before relaxing a tier.
//! - Opt out cleanly with `NGA_GOVERNOR=0` or `VICTORY_GOVERNOR=0`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::{DXGI_MEMORY_SEGMENT_GROUP_LOCAL, IDXGIAdapter3};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Adapters with local DXGI budget at or below ~9.75 GiB (all 8 GiB cards).
const COMPACT_VRAM_BUDGET_MAX: u64 = 10_000 * MIB;
/// Hosts with installed RAM up to 24 GiB (inclusive).
const COMPACT_HOST_RAM_MAX: u64 = 24 * GIB;

/// Minimum time a tier must stay active before relaxing toward `Normal`.
const MIN_UPGRADE_DWELL_MS: u64 = 2_000;

/// Conservative initial reserves until empirical feature deltas are measured.
const DEFAULT_DLSS_RESERVE: u64 = 256 * MIB;
const DEFAULT_FG_RESERVE: u64 = 384 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum Tier {
    Normal = 0,
    Elevated = 1,
    Critical = 2,
}

impl Tier {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Elevated,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Elevated => "elevated",
            Self::Critical => "critical",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub(crate) tier: Tier,
    pub(crate) window_idle_ms: u64,
    pub(crate) soft_texture_pct: u64,
    pub(crate) prefetch_cap_bytes: u64,
    pub(crate) trim_spares: bool,
}

impl Policy {
    pub(crate) fn for_tier(tier: Tier) -> Self {
        match tier {
            Tier::Normal => Self {
                tier,
                window_idle_ms: 10_000,
                soft_texture_pct: 70,
                prefetch_cap_bytes: 128 * MIB,
                trim_spares: false,
            },
            Tier::Elevated => Self {
                tier,
                window_idle_ms: 7_500,
                soft_texture_pct: 58,
                prefetch_cap_bytes: 48 * MIB,
                trim_spares: true,
            },
            Tier::Critical => Self {
                tier,
                window_idle_ms: 5_000,
                soft_texture_pct: 46,
                prefetch_cap_bytes: 16 * MIB,
                trim_spares: true,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    pub(crate) vram_budget: u64,
    pub(crate) vram_used: u64,
    pub(crate) reclaimable_pool_slack: u64,
    pub(crate) commit_free: u64,
    pub(crate) phys_free: u64,
    pub(crate) feature_reserve: u64,
    pub(crate) now_ms: u64,
}

impl Sample {
    pub(crate) fn effective_vram_pct(self) -> u64 {
        if self.vram_budget == 0 {
            return 0;
        }
        let effective = self.vram_used
            .saturating_sub(self.reclaimable_pool_slack)
            .saturating_add(self.feature_reserve);
        ((u128::from(effective) * 100) / u128::from(self.vram_budget)).min(200) as u64
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct State {
    tier: Tier,
    entered_ms: u64,
}

impl Default for State {
    fn default() -> Self {
        Self { tier: Tier::Normal, entered_ms: 0 }
    }
}

impl State {
    #[cfg(test)]
    pub(crate) fn tier(self) -> Tier {
        self.tier
    }

    /// Evaluates pressure with immediate downshift and hysteresis + dwell upshift.
    pub(crate) fn update(&mut self, sample: Sample) -> Option<(Tier, Tier)> {
        let pct = sample.effective_vram_pct();
        let commit = sample.commit_free;
        let phys = sample.phys_free;
        let dwelled = sample.now_ms.saturating_sub(self.entered_ms) >= MIN_UPGRADE_DWELL_MS;

        let target = match self.tier {
            Tier::Normal => {
                if pct >= 88 || commit < 2_560 * MIB || phys < 1_024 * MIB {
                    Tier::Critical
                } else if pct >= 78 || commit < 6_144 * MIB || phys < 1_664 * MIB {
                    Tier::Elevated
                } else {
                    Tier::Normal
                }
            }
            Tier::Elevated => {
                if pct >= 88 || commit < 2_560 * MIB || phys < 1_024 * MIB {
                    Tier::Critical
                } else if dwelled && pct < 74 && commit >= 7_168 * MIB && phys >= 2_176 * MIB {
                    Tier::Normal
                } else {
                    Tier::Elevated
                }
            }
            Tier::Critical => {
                if dwelled && pct < 84 && commit >= 3_584 * MIB && phys >= 1_408 * MIB {
                    if pct < 74 && commit >= 7_168 * MIB && phys >= 2_176 * MIB {
                        Tier::Normal
                    } else {
                        Tier::Elevated
                    }
                } else {
                    Tier::Critical
                }
            }
        };

        if target != self.tier {
            let prev = self.tier;
            self.tier = target;
            self.entered_ms = sample.now_ms;
            Some((prev, target))
        } else {
            None
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State { tier: Tier::Normal, entered_ms: 0 });
static CURRENT_TIER: AtomicU8 = AtomicU8::new(0);
static LOCAL_BUDGET: AtomicU64 = AtomicU64::new(0);
static LAST_RESERVATION: AtomicU64 = AtomicU64::new(u64::MAX);
static WATERMARK: AtomicU8 = AtomicU8::new(0);
static DLSS_ACTIVE: AtomicBool = AtomicBool::new(false);
static FG_ACTIVE: AtomicBool = AtomicBool::new(false);
static OBSERVED_DLSS_BYTES: AtomicU64 = AtomicU64::new(0);
static OBSERVED_FG_BYTES: AtomicU64 = AtomicU64::new(0);
static BUDGET_CHANGED_EVENTS: AtomicU64 = AtomicU64::new(0);
static BUDGET_WATCH: Mutex<Option<DxgiBudgetWatch>> = Mutex::new(None);

struct DxgiBudgetWatch {
    adapter: IDXGIAdapter3,
    event: HANDLE,
    cookie: u32,
}

// SAFETY: IDXGIAdapter3 and the Win32 event handle are accessed only under `BUDGET_WATCH`.
unsafe impl Send for DxgiBudgetWatch {}

impl Drop for DxgiBudgetWatch {
    fn drop(&mut self) {
        // SAFETY: unregisters our own cookie and closes the Win32 event created in init_adapter.
        unsafe {
            self.adapter.UnregisterVideoMemoryBudgetChangeNotification(self.cookie);
            let _ = CloseHandle(self.event);
        }
    }
}

fn explicit_switch() -> Option<bool> {
    static EXPLICIT: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *EXPLICIT.get_or_init(|| {
        for name in ["NGA_GOVERNOR", "VICTORY_GOVERNOR"] {
            if let Some(val) = std::env::var_os(name) {
                if val == "0" {
                    return Some(false);
                }
                if val == "1" {
                    return Some(true);
                }
            }
        }
        None
    })
}

fn is_compact_ram() -> bool {
    static COMPACT_RAM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *COMPACT_RAM.get_or_init(|| {
        crate::residency::memory_status().is_some_and(|s| s.ullTotalPhys <= COMPACT_HOST_RAM_MAX)
    })
}

fn is_compact_vram() -> bool {
    let budget = LOCAL_BUDGET.load(Relaxed);
    budget != 0 && budget <= COMPACT_VRAM_BUDGET_MAX
}

/// Whether the dynamic governor is active (`NGA_GOVERNOR=0` disables it).
pub(crate) fn enabled() -> bool {
    match explicit_switch() {
        Some(on) => on,
        None => is_compact_ram() || is_compact_vram(),
    }
}

/// Whether compact `<= 8 GiB` / `<= 24 GiB` window and spare defaults apply.
pub(crate) fn compact_defaults() -> bool {
    enabled() && (is_compact_ram() || is_compact_vram())
}

/// Registers DXGI budget-change notifications and captures the adapter's local VRAM budget.
pub(crate) fn init_adapter(adapter: &IDXGIAdapter3, local_budget: Option<u64>) {
    if let Some(budget) = local_budget {
        LOCAL_BUDGET.store(budget, Relaxed);
    }
    if explicit_switch() == Some(false) {
        return;
    }
    // SAFETY: creates an auto-reset unnamed event and registers it with DXGI.
    let watch = unsafe {
        let Ok(event) = CreateEventW(None, false, false, None) else {
            return;
        };
        let Ok(cookie) = adapter.RegisterVideoMemoryBudgetChangeNotificationEvent(event) else {
            let _ = CloseHandle(event);
            return;
        };
        DxgiBudgetWatch { adapter: adapter.clone(), event, cookie }
    };
    *BUDGET_WATCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(watch);
    set_reservation(local_budget.unwrap_or(LOCAL_BUDGET.load(Relaxed)));
    tracing::info!(
        enabled = enabled(),
        compact = compact_defaults(),
        local_budget_mb = local_budget.map(|b| b >> 20),
        "residency governor active"
    );
}

/// Updates active Streamline features and empirical VRAM deltas.
pub(crate) fn set_features(dlss: bool, fg: bool) {
    DLSS_ACTIVE.store(dlss, Relaxed);
    FG_ACTIVE.store(fg, Relaxed);
}

pub(crate) fn record_dlss_delta(bytes: u64) {
    if bytes > 0 {
        let clamped = bytes.clamp(64 * MIB, 1_536 * MIB);
        OBSERVED_DLSS_BYTES.store(clamped, Relaxed);
        tracing::info!(dlss_vram_mb = clamped >> 20, "governor measured DLSS VRAM footprint");
    }
}

pub(crate) fn record_fg_delta(bytes: u64) {
    if bytes > 0 {
        let clamped = bytes.clamp(64 * MIB, 1_536 * MIB);
        OBSERVED_FG_BYTES.store(clamped, Relaxed);
        tracing::info!(fg_vram_mb = clamped >> 20, "governor measured FG VRAM footprint");
    }
}

pub(crate) fn feature_reserve_bytes() -> u64 {
    let dlss = if DLSS_ACTIVE.load(Relaxed) {
        let measured = OBSERVED_DLSS_BYTES.load(Relaxed);
        if measured != 0 { measured } else { DEFAULT_DLSS_RESERVE }
    } else {
        0
    };
    let fg = if FG_ACTIVE.load(Relaxed) {
        let measured = OBSERVED_FG_BYTES.load(Relaxed);
        if measured != 0 { measured } else { DEFAULT_FG_RESERVE }
    } else {
        0
    };
    dlss.saturating_add(fg)
}

fn poll_budget_event() -> bool {
    let guard = BUDGET_WATCH.lock().unwrap_or_else(|e| e.into_inner());
    let Some(watch) = guard.as_ref() else {
        return false;
    };
    // SAFETY: valid Win32 event handle, zero timeout poll.
    let signaled = unsafe { WaitForSingleObject(watch.event, 0) == WAIT_OBJECT_0 };
    if signaled {
        BUDGET_CHANGED_EVENTS.fetch_add(1, Relaxed);
    }
    signaled
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Watermark {
    Below = 0,
    Low = 1,
    High = 2,
    Emergency = 3,
}

fn watermark_for_pct(pct: u64) -> Watermark {
    match pct {
        95.. => Watermark::Emergency,
        91..=94 => Watermark::High,
        85..=90 => Watermark::Low,
        _ => Watermark::Below,
    }
}

fn reservation_target(budget: u64) -> u64 {
    ((u128::from(budget) * 90 / 100).min(u128::from(budget.saturating_sub(256 * MIB)))) as u64
}

fn set_reservation(budget: u64) {
    if !enabled() || budget == 0 {
        return;
    }
    let target = reservation_target(budget);
    if LAST_RESERVATION.load(Relaxed) == target {
        return;
    }
    let guard = BUDGET_WATCH.lock().unwrap_or_else(|e| e.into_inner());
    let Some(watch) = guard.as_ref() else { return };
    let mut info = windows::Win32::Graphics::Dxgi::DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: the adapter is retained by the active budget watch.
    let avail = unsafe { watch.adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }
        .ok()
        .map_or(target, |()| info.AvailableForReservation);
    let clamped = target.min(avail);
    if clamped == 0 || LAST_RESERVATION.load(Relaxed) == clamped {
        return;
    }
    // SAFETY: the adapter is retained by the active budget watch and clamped to AvailableForReservation.
    match unsafe { watch.adapter.SetVideoMemoryReservation(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, clamped) } {
        Ok(()) => {
            LAST_RESERVATION.store(clamped, Relaxed);
            tracing::info!(reservation_mb = clamped >> 20, avail_mb = avail >> 20, "updated DXGI local memory reservation");
        }
        Err(error) => {
            LAST_RESERVATION.store(clamped, Relaxed);
            tracing::warn!(%error, reservation_mb = clamped >> 20, avail_mb = avail >> 20, "local memory reservation update failed");
        }
    }
}

pub(crate) fn pressure_relief() -> bool {
    enabled()
        && (WATERMARK.load(Relaxed) >= Watermark::Low as u8
            || CURRENT_TIER.load(Relaxed) >= Tier::Elevated as u8)
}

/// Samples current DXGI + host commit health and updates the governor tier.
pub(crate) fn tick(memory: Option<[u64; 4]>, now_ms: u64) {
    if !enabled() {
        return;
    }
    let budget_event = poll_budget_event();
    let Some([budget, used, ..]) = memory else {
        return;
    };
    LOCAL_BUDGET.store(budget, Relaxed);
    let (phys_free, commit_free) = crate::residency::memory_status()
        .map(|m| (m.ullAvailPhys, crate::residency::available_commit(&m)))
        .unwrap_or((u64::MAX, u64::MAX));
    let sample = Sample {
        vram_budget: budget,
        vram_used: used,
        reclaimable_pool_slack: crate::pool::texture_room(),
        commit_free,
        phys_free,
        feature_reserve: feature_reserve_bytes(),
        now_ms,
    };
    let watermark = watermark_for_pct(sample.effective_vram_pct());
    WATERMARK.store(watermark as u8, Relaxed);
    let transition = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.update(sample)
    };
    if let Some((from, to)) = transition {
        CURRENT_TIER.store(to as u8, Relaxed);
        tracing::info!(
            from = from.name(),
            to = to.name(),
            vram_used_mb = used >> 20,
            vram_budget_mb = budget >> 20,
            effective_pct = sample.effective_vram_pct(),
            feature_reserve_mb = sample.feature_reserve >> 20,
            commit_free_mb = commit_free >> 20,
            budget_events = BUDGET_CHANGED_EVENTS.load(Relaxed),
            "residency governor tier changed"
        );
    }
    if budget_event || transition.is_some() || LAST_RESERVATION.load(Relaxed) == u64::MAX {
        set_reservation(budget);
    }
}

pub(crate) fn current_policy() -> Policy {
    if !enabled() {
        return Policy::for_tier(Tier::Normal);
    }
    Policy::for_tier(Tier::from_u8(CURRENT_TIER.load(Relaxed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pct_of_8g: u64, commit_mb: u64, now_ms: u64) -> Sample {
        let budget = 8 * GIB;
        Sample {
            vram_budget: budget,
            vram_used: budget / 100 * pct_of_8g,
            reclaimable_pool_slack: 0,
            commit_free: commit_mb * MIB,
            phys_free: 8 * GIB,
            feature_reserve: 0,
            now_ms,
        }
    }

    #[test]
    fn governor_downshifts_immediately_and_requires_hysteresis_plus_dwell_to_relax() {
        let mut st = State::default();
        assert_eq!(st.tier(), Tier::Normal);

        // Rising past 78% enters Elevated immediately.
        assert_eq!(st.update(sample(79, 8_192, 100)), Some((Tier::Normal, Tier::Elevated)));

        // Dropping to 75% (inside hysteresis band 74..78%) or before 2s dwell keeps Elevated.
        assert_eq!(st.update(sample(75, 8_192, 500)), None);
        assert_eq!(st.update(sample(70, 8_192, 1_900)), None);
        assert_eq!(st.tier(), Tier::Elevated);

        // After 2,000 ms dwell AND below 74% hysteresis threshold + commit headroom -> Normal.
        assert_eq!(st.update(sample(70, 8_192, 2_200)), Some((Tier::Elevated, Tier::Normal)));

        // Commit squeeze below 2.5 GiB jumps straight to Critical immediately.
        assert_eq!(st.update(sample(50, 2_048, 2_300)), Some((Tier::Normal, Tier::Critical)));

        // Recovering commit slowly respects dwell & hysteresis.
        assert_eq!(st.update(sample(50, 4_096, 3_000)), None);
        assert_eq!(st.update(sample(50, 4_096, 4_400)), Some((Tier::Critical, Tier::Elevated)));
    }

    #[test]
    fn feature_reserve_counts_toward_effective_pressure() {
        let s = Sample {
            vram_budget: 8 * GIB,
            vram_used: 5_800 * MIB,
            reclaimable_pool_slack: 0,
            commit_free: 10 * GIB,
            phys_free: 8 * GIB,
            feature_reserve: 640 * MIB,
            now_ms: 0,
        };
        assert!(s.effective_vram_pct() >= 78);
    }

    #[test]
    fn reclaimable_texture_pool_slack_is_not_pressure() {
        let s = Sample {
            vram_budget: 8 * GIB,
            vram_used: 7_000 * MIB,
            reclaimable_pool_slack: 1_696 * MIB,
            commit_free: 10 * GIB,
            phys_free: 8 * GIB,
            feature_reserve: 0,
            now_ms: 0,
        };
        assert_eq!(s.effective_vram_pct(), 64);
    }

    #[test]
    fn policies_preserve_idle_windows_across_tiers() {
        assert_eq!(Policy::for_tier(Tier::Normal).window_idle_ms, 10_000);
        assert_eq!(Policy::for_tier(Tier::Elevated).window_idle_ms, 7_500);
        assert_eq!(Policy::for_tier(Tier::Critical).window_idle_ms, 5_000);
    }

    #[test]
    fn watermark_and_reservation_boundaries_are_conservative() {
        assert_eq!(watermark_for_pct(84), Watermark::Below);
        assert_eq!(watermark_for_pct(85), Watermark::Low);
        assert_eq!(watermark_for_pct(91), Watermark::High);
        assert_eq!(watermark_for_pct(95), Watermark::Emergency);
        assert_eq!(reservation_target(8 * GIB), (8 * GIB * 90 / 100).min(8 * GIB - 256 * MIB));
        assert_eq!(reservation_target(128 * MIB), 0);
    }

    #[test]
    fn physical_ram_pressure_triggers_critical_and_hysteresis() {
        let mut st = State::default();
        let mut s = sample(50, 16_384, 100);
        s.phys_free = 900 * MIB;
        assert_eq!(st.update(s), Some((Tier::Normal, Tier::Critical)));

        s.now_ms = 2_500;
        s.phys_free = 1_500 * MIB;
        assert_eq!(st.update(s), Some((Tier::Critical, Tier::Elevated)));

        s.now_ms = 5_000;
        s.phys_free = 2_500 * MIB;
        assert_eq!(st.update(s), Some((Tier::Elevated, Tier::Normal)));
    }
}
