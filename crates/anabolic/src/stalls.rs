// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Records UI stalls in stalls.log in Anabolic's data folder, one line each
//! with the page:
//!
//! - a late frame: one that was due at once (the previous frame asked for
//!   it, or a background thread woke the UI) but started late. The wait is
//!   measured from the first request the frame answers to the start of its
//!   pass, so an idle gap that ends with a wake-up is not a stall, and
//!   never reaches back into the frame before: that one's own length is
//!   the next kind. Only while the window shows: hidden or minimized,
//!   eframe answers a request a tenth of a second later on purpose, and
//!   nobody waits for the frame.
//! - a slow frame: one that took too long itself (wall time inside eframe:
//!   our update, tessellation and painting).
//!
//! Every request to paint has to pass through `crate::repaint` for this:
//! one made on egui's context directly leaves no time behind, and the frame
//! it causes would be measured from whatever came before (clippy.toml turns
//! such calls away).
//!
//! On Windows a watch thread adds where the UI thread was: when a pass has
//! run, or a request has waited, for as long as a stall, it takes the UI
//! thread's call stack (see `anabolic_core::ownstack`) and writes it as a
//! line of its own, again as the wait goes on. The line is on disk before
//! the stall ends, so it is there too when the stall never does. The
//! program's own frames are offsets into its file: its symbols name them.
//!
//! Waits are timed on a clock that stands still while the PC sleeps
//! (`now`): a night's sleep between a request and its frame is no stall.
//!
//! Lines go to the file from a writer thread: the UI never waits on disk.

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use eframe::egui;

/// A due frame later than this, or a frame longer than this, is a stall.
const THRESHOLD: f32 = 0.15;
/// Startup and window restores produce long gaps that are not stalls.
const GRACE: Duration = Duration::from_secs(5);
const MAX_LOG: u64 = 1024 * 1024;

#[derive(Default)]
pub struct Stalls {
    pub count: u32,
    pub longest: f32,
    started: Option<Instant>,
    was_minimized: bool,
    /// How long the first request this pass answers had waited when the
    /// pass began, in seconds.
    waited: Option<f32>,
    /// The pass before this one drew. One that did not (the window was
    /// minimized) leaves a gap behind that is no stall.
    drew: bool,
    resumed: bool,
    /// The window shows, on screen and not minimized: in this pass, and in
    /// the one before.
    shown: bool,
    was_shown: bool,
}

pub fn log_path() -> Option<PathBuf> {
    Some(crate::data_dir()?.join("stalls.log"))
}

/// When the UI was first asked to paint since its last pass, as `now`
/// tells it; 0 while nobody has asked.
static ASKED: AtomicU64 = AtomicU64::new(0);
/// When the UI thread's pass began, and when it last left one.
static PASS_BEGAN: AtomicU64 = AtomicU64::new(0);
static PASS_ENDED: AtomicU64 = AtomicU64::new(0);
/// The UI thread is inside a pass: in one of eframe's calls into the app.
static IN_PASS: AtomicBool = AtomicBool::new(false);
/// The window shows (see `Stalls::shown`).
static SHOWN: AtomicBool = AtomicBool::new(false);

/// Nanoseconds on a clock that stands still while the PC sleeps, which
/// `Instant` on Windows does not. Never 0: that is "not set" above.
fn now() -> u64 {
    #[cfg(windows)]
    let ns =
        unsafe { windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTimePrecise() }
            * 100;
    #[cfg(not(windows))]
    let ns = {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
    };
    ns.max(1)
}

/// The UI thread at work, until dropped: held through each of eframe's
/// calls into the app, so the watch can tell a long pass from a quiet UI.
pub struct Busy(());

pub fn busy() -> Busy {
    // In this order with `watch::stir`, and no weaker: the watch must not
    // go to sleep between the two having seen neither.
    IN_PASS.store(true, Ordering::SeqCst);
    #[cfg(windows)]
    watch::stir();
    Busy(())
}

impl Drop for Busy {
    fn drop(&mut self) {
        PASS_ENDED.store(now(), Ordering::SeqCst);
        IN_PASS.store(false, Ordering::SeqCst);
    }
}

/// Notes that the UI is being asked to paint, now. Only the first request
/// since the last pass counts: a later one, made while the UI is already
/// overdue, must not make the wait look shorter.
pub fn asked() {
    note(&ASKED, now());
    // Out of sight the watch has no wait to time (see `waited_for`).
    #[cfg(windows)]
    if SHOWN.load(Ordering::Relaxed) {
        watch::stir();
    }
}

fn note(slot: &AtomicU64, now: u64) {
    let _ = slot.compare_exchange(0, now.max(1), Ordering::SeqCst, Ordering::Relaxed);
}

/// How late a due frame started: `waited` is how long the first request it
/// answers had waited when its pass began (None: egui asked for it itself,
/// while it drew the frame before), `gap` the time from the end of the
/// frame before.
fn lateness(waited: Option<f32>, gap: f32) -> f32 {
    // A frame cannot start before the one before it ends: what a request
    // waited through that frame is that frame's length, not this one's wait.
    waited.map_or(gap, |w| w.min(gap)).max(0.0)
}

impl Stalls {
    /// Call once per pass, drawn or not, first thing, and hold what it
    /// returns through the call: takes the request the pass answers, so one
    /// made during the pass counts for the next. `shown`: the window is on
    /// screen and not minimized.
    pub fn pass(&mut self, shown: bool) -> Busy {
        let now = now();
        PASS_BEGAN.store(now, Ordering::SeqCst);
        SHOWN.store(shown, Ordering::Relaxed);
        let busy = busy();
        #[cfg(windows)]
        watch::start();
        // Here and not in `frame`: what the pass does before it draws is
        // its own length, not the request's wait.
        let asked = ASKED.swap(0, Ordering::SeqCst);
        self.waited = (asked != 0).then(|| now.saturating_sub(asked) as f32 / 1e9);
        self.resumed = !std::mem::take(&mut self.drew);
        self.was_shown = std::mem::replace(&mut self.shown, shown);
        busy
    }

    /// Call once per drawn frame, first thing, after `pass`. `prev_frame` is
    /// how long the previous frame took in seconds, as eframe reports it.
    pub fn frame(&mut self, ctx: &egui::Context, prev_frame: Option<f32>, page: &str) {
        let started = *self.started.get_or_insert_with(Instant::now);
        self.drew = true;
        let waited = self.waited.take();
        if started.elapsed() >= GRACE {
            test_stall();
        }
        let (stable, unstable, minimized) = ctx.input(|i| {
            (
                i.stable_dt,
                i.unstable_dt,
                i.viewport().minimized.unwrap_or(false),
            )
        });
        let was_minimized = std::mem::replace(&mut self.was_minimized, minimized);
        if minimized || was_minimized || started.elapsed() < GRACE {
            return;
        }
        let prev_frame = prev_frame.unwrap_or(0.0);
        // Window events (close, resize, focus) wake egui from inside the event
        // loop at an unknown time, like input: the gap before them was idle.
        let causes = ctx.repaint_causes();
        let window_event = causes.iter().any(|c| {
            [
                "wgpu_integration",
                "epi_integration",
                "egui-winit",
                "egui_winit",
            ]
            .iter()
            .any(|f| c.file.contains(f))
        });
        // A test script's steps (debug builds) come at times of their own,
        // as input does.
        #[cfg(debug_assertions)]
        let window_event = window_event || causes.iter().any(|c| c.file.ends_with("shot.rs"));
        // egui trusts the gap since the previous frame only when that frame
        // asked for an immediate repaint, or a wake-up came meanwhile.
        let due = (stable - unstable).abs() < 1e-4
            && !window_event
            && !self.resumed
            && self.shown
            && self.was_shown;
        let late = if due {
            lateness(waited, unstable - prev_frame)
        } else {
            0.0
        };
        if late < THRESHOLD && prev_frame < THRESHOLD {
            return;
        }
        self.count += 1;
        self.longest = self.longest.max(late).max(prev_frame);
        let causes: Vec<String> = causes
            .iter()
            .take(3)
            .map(|c| {
                format!(
                    "{}:{}",
                    c.file.rsplit(['/', '\\']).next().unwrap_or(c.file),
                    c.line
                )
            })
            .collect();
        log(format!(
            "{}  late {:>5.0} ms  previous frame {:>6.1} ms  page {page}  woken by {}{}\n",
            local_time(),
            late * 1000.0,
            prev_frame * 1000.0,
            if causes.is_empty() {
                "input".to_string()
            } else {
                causes.join(", ")
            },
            // At normal priority the game's threads go first: a wait then
            // may be Anabolic's turn not coming, not its own doing.
            if anabolic_core::hardening::gives_way() {
                "  standing back for a game"
            } else {
                ""
            },
        ));
    }
}

/// ANABOLIC_TEST_STALL=<ms>: the UI thread sleeps that long, once, in the
/// first frame past the start's grace. For the tests of this recorder.
fn test_stall() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(ms) = std::env::var("ANABOLIC_TEST_STALL")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            std::thread::sleep(Duration::from_millis(ms.min(60_000)));
        }
    });
}

/// What the UI thread is being waited for, for the watch: since when (as
/// `now` tells it), and whether it is inside a pass. None while it has
/// nothing to do.
#[cfg(any(windows, test))]
fn waited_for(
    in_pass: bool,
    began: u64,
    asked: u64,
    ended: u64,
    shown: bool,
) -> Option<(u64, bool)> {
    if in_pass {
        return Some((began, true));
    }
    // A request made during the pass before could be answered only once
    // that pass had ended. Out of sight a request is no wait: eframe puts
    // it off on purpose, and nobody is looking.
    (shown && asked != 0).then(|| (asked.max(ended), false))
}

#[cfg(windows)]
mod watch {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::Thread;
    use std::time::Duration;

    use anabolic_core::ownstack::{Sampler, Watched};

    use super::{ASKED, GRACE, IN_PASS, PASS_BEGAN, PASS_ENDED, SHOWN, THRESHOLD};

    /// When into a wait its stack is taken: at the length that makes it a
    /// stall, then ever further apart while it lasts.
    const AFTER_MS: [u64; 6] = [(THRESHOLD * 1000.0) as u64, 400, 1000, 3000, 10_000, 30_000];
    /// Frames written of a stack.
    const FRAMES: usize = 64;
    /// The watch itself woke this late, in nanoseconds: the whole program
    /// was stopped (a debugger, no CPU time for anyone), and where the UI
    /// thread is now says nothing about the wait.
    const HELD_UP: u64 = 1_000_000_000;

    static WATCH: OnceLock<Option<Thread>> = OnceLock::new();
    /// The watch sleeps until told that there is something to wait for.
    static ASLEEP: AtomicBool = AtomicBool::new(false);

    /// Starts the watch over the calling thread: the UI's, from its first
    /// pass.
    pub fn start() {
        WATCH.get_or_init(|| {
            let sampler = Sampler::new(Watched::this_thread()?);
            let thread = std::thread::Builder::new()
                .name("anabolic-stallwatch".into())
                .spawn(move || run(sampler))
                .ok()?;
            Some(thread.thread().clone())
        });
    }

    /// Wakes the watch when it sleeps: something has begun that may last.
    pub fn stir() {
        if ASLEEP.load(Ordering::SeqCst)
            && ASLEEP.swap(false, Ordering::SeqCst)
            && let Some(Some(watch)) = WATCH.get()
        {
            watch.unpark();
        }
    }

    fn waited_for() -> Option<(u64, bool)> {
        super::waited_for(
            IN_PASS.load(Ordering::SeqCst),
            PASS_BEGAN.load(Ordering::SeqCst),
            ASKED.load(Ordering::SeqCst),
            PASS_ENDED.load(Ordering::SeqCst),
            SHOWN.load(Ordering::Relaxed),
        )
    }

    fn run(mut sampler: Sampler) {
        // The start is slow by its nature, and measured elsewhere.
        std::thread::sleep(GRACE);
        let mut watched = None;
        let mut taken = 0;
        loop {
            let Some(wait) = waited_for() else {
                ASLEEP.store(true, Ordering::SeqCst);
                // Asked again meanwhile: `stir` may have seen the watch awake.
                if waited_for().is_none() {
                    std::thread::park();
                }
                ASLEEP.store(false, Ordering::SeqCst);
                continue;
            };
            if watched != Some(wait) {
                watched = Some(wait);
                taken = 0;
            }
            let Some(&after) = AFTER_MS.get(taken) else {
                // Every stack of this wait is taken: until it is over.
                std::thread::park_timeout(Duration::from_secs(1));
                continue;
            };
            let due = wait.0 + after * 1_000_000;
            let now = super::now();
            if now < due {
                std::thread::park_timeout(Duration::from_nanos(due - now));
                if super::now() > due + HELD_UP {
                    taken = AFTER_MS.len();
                }
                continue;
            }
            // Still the same wait: the pass may have ended this instant.
            if waited_for() != Some(wait) {
                continue;
            }
            let stack = sampler.sample();
            taken += 1;
            if stack.is_empty() {
                continue;
            }
            let ms = (super::now() - wait.0) / 1_000_000;
            let words = sampler.describe(&stack[..stack.len().min(FRAMES)]);
            super::log(format!(
                "{}  stack {ms:>6} ms into {}  {}\n",
                super::local_time(),
                if wait.1 { "a pass" } else { "the wait for one" },
                words.join(" < "),
            ));
        }
    }
}

fn log(line: String) {
    static WRITER: OnceLock<Option<Sender<String>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let path = log_path()?;
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("anabolic-stalls".into())
            .spawn(move || {
                for line in rx {
                    if let Some(dir) = path.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG) {
                        let _ = std::fs::rename(&path, path.with_extension("old.log"));
                    }
                    if let Ok(mut f) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                    {
                        let _ = f.write_all(line.as_bytes());
                    }
                }
            })
            .ok()?;
        Some(tx)
    });
    if let Some(tx) = writer {
        let _ = tx.send(line);
    }
}

fn local_time() -> String {
    use anabolic_core::sysinfo::{local_time, now_filetime};
    let now = now_filetime();
    let ms = now / 10_000 % 1000;
    format!("{}.{ms:03}", local_time(now).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_counts_from_the_request_and_not_into_the_frame_before() {
        // Woken 20 ms before its pass, at the end of a ten-minute idle gap.
        assert_eq!(lateness(Some(0.02), 600.0), 0.02);
        // Asked 300 ms before its pass, while the frame before was still
        // drawing; that one ended 5 ms before.
        assert_eq!(lateness(Some(0.3), 0.005), 0.005);
        // egui's own request: due when the frame before ended.
        assert_eq!(lateness(None, 0.4), 0.4);
        // Two clocks: the frame before can seem to end after this one began.
        assert_eq!(lateness(None, -0.001), 0.0);
    }

    #[test]
    fn the_watch_waits_from_the_pass_or_from_when_a_request_could_be_answered() {
        // Inside a pass: since it began, whatever was asked meanwhile.
        assert_eq!(waited_for(true, 100, 150, 90, true), Some((100, true)));
        // Between passes with nothing asked: a quiet UI.
        assert_eq!(waited_for(false, 100, 0, 200, true), None);
        // Asked while idle: since then.
        assert_eq!(waited_for(false, 100, 500, 200, true), Some((500, false)));
        // Asked during the pass before: since that pass ended.
        assert_eq!(waited_for(false, 100, 150, 200, true), Some((200, false)));
        // Hidden or minimized: a request is put off on purpose, a pass that
        // does not end is still one.
        assert_eq!(waited_for(false, 100, 500, 200, false), None);
        assert_eq!(waited_for(true, 100, 150, 90, false), Some((100, true)));
    }

    #[test]
    fn a_later_request_does_not_shorten_the_wait() {
        let slot = AtomicU64::new(0);
        note(&slot, 1_000);
        note(&slot, 9_000);
        assert_eq!(slot.swap(0, Ordering::Relaxed), 1_000);
        // Taken: the next request starts a new wait, and time 0 is a time.
        note(&slot, 0);
        assert_eq!(slot.load(Ordering::Relaxed), 1);
    }
}
