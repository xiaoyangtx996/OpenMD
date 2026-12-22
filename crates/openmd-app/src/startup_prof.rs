//! Optional startup profiling, gated by the `OPENMD_PROFILE_STARTUP`
//! environment variable (`OPENMD_PROFILE_STARTUP=1`).
//!
//! When enabled, `mark()` prints `STARTUP_PROFILE t=+<ms> <label>` lines to
//! stderr, with `t` measured from process start (recovered from
//! `/proc/self/stat` + `/proc/uptime`, so the dynamic loader and Rust
//! runtime setup before `main()` are included). When the variable is unset
//! the calls are no-ops. This module is only used for performance work; it
//! changes no behaviour.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub struct StartupProf {
    t0: Instant,
    enabled: bool,
}

static PROF: OnceLock<StartupProf> = OnceLock::new();

/// Call once at the very top of `main()`, before anything else.
pub fn init() {
    let enabled = std::env::var_os("OPENMD_PROFILE_STARTUP")
        .is_some_and(|v| v != "0" && v != "false");
    let t0 = process_start_instant();
    let _ = PROF.set(StartupProf { t0, enabled });
    if enabled {
        mark("process_start");
    }
}

/// Is startup profiling enabled? Lets callers add measurement-only
/// behaviour (e.g. forcing one extra frame so "first frame
/// presented" can be timed) that must not run normally.
pub fn enabled() -> bool {
    PROF.get().is_some_and(|p| p.enabled)
}

/// Frame profiling, gated by `OPENMD_PROFILE_FRAMES=1`: one
/// `FRAME_PROFILE t=<ms> dur=<ms> gap=<ms> <label>` line per
/// document-window `update()` on stderr. `dur` is the UI-thread
/// update cost (layout + shape emission; tessellation/present
/// happen after `update` returns and show up in `gap`, the
/// start-to-start interval, while frames run back to back).
/// No-op (one `OnceLock` read) when the variable is unset.
fn frames_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("OPENMD_PROFILE_FRAMES")
            .is_some_and(|v| v != "0" && v != "false")
    })
}

thread_local! {
    static LAST_FRAME_START: std::cell::Cell<Option<Instant>> =
        const { std::cell::Cell::new(None) };
    static CUR_FRAME_START: std::cell::Cell<Option<Instant>> =
        const { std::cell::Cell::new(None) };
    static SECTIONS: std::cell::RefCell<Vec<(&'static str, f64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Record a section boundary inside `update` (profile only).
pub fn section(name: &'static str) {
    if !frames_enabled() {
        return;
    }
    if let Some(t0) = CUR_FRAME_START.with(|c| c.get()) {
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        SECTIONS.with(|s| s.borrow_mut().push((name, ms)));
    }
}

/// Elapsed ms since the current frame's `update` began.
pub fn frame_elapsed_ms() -> Option<f64> {
    CUR_FRAME_START
        .with(|c| c.get())
        .map(|t0| t0.elapsed().as_secs_f64() * 1000.0)
}

/// UI-thread CPU time in ms (Linux `CLOCK_THREAD_CPUTIME_ID`;
/// wall clock elsewhere). Separates real frame cost from
/// scheduler contention on a busy machine.
fn thread_cpu_ms() -> f64 {
    #[cfg(target_os = "linux")]
    {
        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        extern "C" {
            fn clock_gettime(clk: i32, tp: *mut Timespec) -> i32;
        }
        let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
        // CLOCK_THREAD_CPUTIME_ID = 3 on Linux.
        if unsafe { clock_gettime(3, &mut ts) } == 0 {
            return ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1e6;
        }
    }
    PROF.get()
        .map(|p| p.t0.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Begin timing one frame; pass the result to [`frame_end`].
pub fn frame_begin() -> Option<(Instant, f64)> {
    let now = Instant::now();
    CUR_FRAME_START.with(|c| c.set(Some(now)));
    SECTIONS.with(|s| s.borrow_mut().clear());
    frames_enabled().then(|| (now, thread_cpu_ms()))
}

/// Finish timing one frame begun with [`frame_begin`].
pub fn frame_end(t0: Option<(Instant, f64)>, label: &str) {
    let Some((t0, cpu0)) = t0 else { return };
    let now = Instant::now();
    let dur = now.duration_since(t0).as_secs_f64() * 1000.0;
    let cpu = thread_cpu_ms() - cpu0;
    let gap = LAST_FRAME_START.with(|last| {
        let prev = last.replace(Some(t0));
        prev.map(|p| t0.duration_since(p).as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    });
    let t = PROF
        .get()
        .map(|p| t0.duration_since(p.t0).as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let sections = SECTIONS.with(|s| {
        s.borrow()
            .iter()
            .map(|(n, ms)| format!("{n}={ms:.2}"))
            .collect::<Vec<_>>()
            .join(" ")
    });
    eprintln!("FRAME_PROFILE t={t:.1} dur={dur:.3} gap={gap:.3} cpu={cpu:.3} {label} [{sections}]");
}

/// Log a timestamped checkpoint (no-op unless profiling is enabled).
pub fn mark(label: &str) {
    let Some(prof) = PROF.get() else {
        return;
    };
    if !prof.enabled {
        return;
    }
    let ms = prof.t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!("STARTUP_PROFILE t=+{ms:8.1}ms {label}");
}

/// Best-effort reconstruction of the process start time as an `Instant`.
///
/// Reads field 22 (`starttime`, clock ticks since boot) from
/// `/proc/self/stat` and the boot-relative uptime from `/proc/uptime`.
/// `CLK_TCK` is 100 on Linux. Falls back to `Instant::now()` (i.e. the
/// `init()` call itself) if anything cannot be read.
fn process_start_instant() -> Instant {
    let now = Instant::now();
    let elapsed = process_age().unwrap_or(Duration::ZERO);
    now.checked_sub(elapsed).unwrap_or(now)
}

fn process_age() -> Option<Duration> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The comm field is parenthesised and may contain spaces/parens, so
    // split after the last ')' — the remaining fields start at field 3.
    let after = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = after.split_whitespace().collect();
    // Field 22 overall == index 19 in the post-comm list.
    let start_ticks: f64 = fields.get(19)?.parse().ok()?;
    let uptime_s: f64 = std::fs::read_to_string("/proc/uptime")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let age_s = uptime_s - start_ticks / 100.0;
    if age_s < 0.0 {
        return None;
    }
    Some(Duration::from_secs_f64(age_s))
}
