// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The Stutters page: the programs drawing frames (games) with their frame
//! rate and frame times, every stutter with what else happened at that
//! moment, and the drivers that hold the processors in interrupts and DPCs.
//! All of it from ETW: present events the graphics runtime writes and the
//! kernel's DPC/ISR timing. No game is opened or touched. Beside what
//! happens now it keeps sessions: one program's frames from start to end
//! (see `sessions_view`). Sound that dropped out is listed with the
//! stutters, as Windows' audio engine saw it.
//!
//! On Linux nothing reports frames system-wide; the page times interrupt
//! handlers and softirqs (Linux's DPCs) from the kernel's tracepoints.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anabolic_core::audio::{AudioStats, Dropout};
use anabolic_core::frames::{FrameStats, ProcessFrames, Stutter};
use anabolic_core::latency::{DriverLatency, Kind, LatencySpike, LatencyStats};
use anabolic_core::timer::{TimerResolution, words as timer_words};
use anabolic_core::{ProcState, Snapshot};
use eframe::egui::{
    self, Align, Color32, Label, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui,
    vec2,
};

use crate::proc_table::UiCmd;
use crate::{fmt, theme, widgets};

/// Moments kept to explain stutters with: ten minutes at one a second.
const MOMENTS: usize = 600;
/// Stutters listed, newest first.
const STUTTERS_SHOWN: usize = 40;
/// Sound dropouts listed, newest first.
const DROPOUTS_SHOWN: usize = 30;
/// A dropout this close to a late frame came with it.
const WITH_A_STUTTER: Duration = Duration::from_millis(500);
/// Drivers listed, worst first.
const DRIVERS_SHOWN: usize = 24;

/// The latency view's words: Windows times DPCs and ISRs per driver, Linux
/// softirqs and interrupt handlers.
#[cfg(windows)]
mod words {
    pub const INTRO: &str = "From the events the graphics runtime and the kernel write; no game \
                             is opened or touched.";
    pub const WATCH: &str = "Stutters and sound dropouts are caught while you play with \
                             Anabolic in the background or the notification area; look here \
                             afterwards. Costs about 0.2 % of one processor.";
    pub const SECTION: &str = "Drivers holding the processors";
    pub const WHAT: &str = "Interrupts (ISR) and deferred calls (DPC) run ahead of every \
                            program, games included; while one runs, its processor does nothing \
                            else. Over a millisecond, audio can crackle and frames slip.";
    pub const LONGEST: &str = "The longest DPC or interrupt per logical processor";
    pub const HANDLER: &str = "Driver";
    pub const DEFERRED: &str = "DPC/s";
    pub const WHERE: &str = "File";
}

#[cfg(target_os = "linux")]
mod words {
    pub const INTRO: &str = "From the kernel's own interrupt timing; no game is opened or touched.";
    pub const WATCH: &str = "Interrupt timing keeps being recorded while you play with Anabolic \
                             in the background or the notification area; look here afterwards.";
    pub const SECTION: &str = "Interrupts holding the processors";
    pub const WHAT: &str = "Interrupt handlers, and the softirqs that finish their work (network, \
                            disks, timers), run ahead of every program, games included; while \
                            one runs, its processor does nothing else. Over a millisecond, audio \
                            can crackle and frames slip.";
    pub const LONGEST: &str = "The longest softirq or interrupt per logical processor";
    pub const HANDLER: &str = "Handler";
    pub const DEFERRED: &str = "Softirqs/s";
    pub const WHERE: &str = "Interrupt lines";
}

/// What the machine was doing over one refresh.
struct Moment {
    /// When the refresh was taken; it covers the interval before.
    at: SystemTime,
    interval: Duration,
    cpu: f32,
    disk: f64,
    /// The busiest processes: pid, name, CPU %.
    top: Vec<(u32, Arc<str>, f32)>,
    /// Processes that started during it.
    started: Vec<Arc<str>>,
    /// Processes keeping part of their video memory in system memory, as
    /// a card's was full: pid, name, bytes.
    spilling: Vec<(u32, Arc<str>, u64)>,
}

/// What the page shows: what is drawn now, or the sessions kept.
#[cfg(windows)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Showing {
    #[default]
    Now,
    Sessions,
}

#[derive(Default)]
pub struct StuttersPage {
    #[cfg(windows)]
    pub showing: Showing,
    #[cfg(windows)]
    pub sessions: crate::sessions_view::SessionsView,
    /// The program whose frame times are drawn.
    pub selected: Option<u32>,
    moments: VecDeque<Moment>,
    last_seq: u64,
    /// The timer's resolution and who asked for it, read on request.
    timer: Option<Result<TimerResolution, String>>,
    timer_reading: Option<crossbeam_channel::Receiver<Result<TimerResolution, String>>>,
}

impl StuttersPage {
    fn read_timer(&mut self, ctx: &egui::Context) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("timer-resolution".into())
            .spawn(move || {
                let _ = tx.send(anabolic_core::timer::read());
                crate::repaint(&ctx);
            });
        if spawned.is_ok() {
            self.timer_reading = Some(rx);
        }
    }

    /// Remembers what each refresh saw while frames are traced, so a
    /// stutter can be told what else ran then.
    pub fn observe(&mut self, snap: &Snapshot) {
        if snap.system.frames.is_none() || snap.seq == self.last_seq {
            return;
        }
        self.last_seq = snap.seq;
        let mut top: Vec<(u32, Arc<str>, f32)> = snap
            .processes
            .iter()
            .filter(|p| p.pid != 0 && p.state != ProcState::Exited && p.cpu >= 0.5)
            .map(|p| (p.pid, p.name.clone(), p.cpu))
            .collect();
        top.sort_by(|a, b| b.2.total_cmp(&a.2));
        top.truncate(4);
        let started = snap
            .processes
            .iter()
            .filter(|p| p.first_seen == snap.seq && snap.seq > 1)
            .map(|p| p.name.clone())
            .take(4)
            .collect();
        let mut spilling: Vec<(u32, Arc<str>, u64)> = snap
            .processes
            .iter()
            .filter(|p| p.gpu_spilled > 0 && p.state != ProcState::Exited)
            .map(|p| (p.pid, p.name.clone(), p.gpu_spilled))
            .collect();
        spilling.sort_by_key(|s| std::cmp::Reverse(s.2));
        spilling.truncate(3);
        self.moments.push_back(Moment {
            at: SystemTime::now(),
            interval: snap.interval,
            cpu: snap.system.cpu.total,
            disk: snap.system.disk_read_rate + snap.system.disk_write_rate,
            top,
            started,
            spilling,
        });
        while self.moments.len() > MOMENTS {
            self.moments.pop_front();
        }
    }

    /// The refresh that covers `at`.
    fn moment(&self, at: SystemTime) -> Option<&Moment> {
        // Present events reach us up to a second late.
        self.moments
            .iter()
            .find(|m| m.at + Duration::from_secs(1) >= at && m.at - m.interval <= at)
    }
}

fn ms(v: f32) -> String {
    if v >= 100.0 {
        format!("{v:.0} ms")
    } else {
        format!("{v:.1} ms")
    }
}

fn micros(us: f32) -> String {
    if us >= 1000.0 {
        format!("{:.2} ms", us / 1000.0)
    } else {
        format!("{us:.0} µs")
    }
}

/// Over a millisecond audio crackles and frames slip; half that is worth a
/// look.
fn latency_color(us: f32) -> Color32 {
    if us >= 1000.0 {
        theme::BAD
    } else if us >= 500.0 {
        theme::ELEVATED_TEXT
    } else {
        theme::TEXT
    }
}

fn caption(ui: &mut Ui, text: impl Into<String>) {
    ui.add(
        Label::new(
            RichText::new(text.into())
                .size(theme::META)
                .color(theme::TEXT_WEAK),
        )
        .wrap(),
    );
}

fn display(p: &ProcessFrames) -> String {
    match &p.window {
        Some(w) => {
            let name = w
                .monitor
                .trim_start_matches(r"\\.\")
                .replace("DISPLAY", "Display ");
            format!(
                "{name}{}  ·  {} Hz{}",
                if w.primary { " (main)" } else { "" },
                w.refresh_hz,
                if w.fullscreen {
                    "  ·  full screen"
                } else {
                    ""
                }
            )
        }
        None => "no window of its own".into(),
    }
}

fn programs(
    ui: &mut Ui,
    page: &mut StuttersPage,
    frames: &FrameStats,
    recording: bool,
    out: &mut Vec<UiCmd>,
) {
    widgets::section(ui, "Programs drawing frames");
    if frames.processes.is_empty() {
        caption(
            ui,
            "Nothing is drawing frames steadily right now. Start a game (or anything that \
             animates) and it shows up here within a second or two.",
        );
        return;
    }
    let columns: [(&str, f32, Align); 9] = [
        ("Program", 210.0, Align::Min),
        ("API", 90.0, Align::Min),
        ("FPS", 60.0, Align::Max),
        ("Average", 76.0, Align::Max),
        ("1 % low", 70.0, Align::Max),
        ("99 %", 70.0, Align::Max),
        ("Longest", 76.0, Align::Max),
        ("Stutters", 70.0, Align::Max),
        ("Display", 300.0, Align::Min),
    ];
    widgets::header(ui, &columns);
    for (i, p) in frames.processes.iter().enumerate() {
        let selected = page.selected == Some(p.pid);
        let w = |n: usize| columns[n].1;
        let response = ui
            .scope(|ui| {
                widgets::row(ui, i, |ui| {
                    widgets::cell(ui, w(0), Align::Min, |ui| {
                        let mut text = RichText::new(format!("{}  ({})", p.name, p.pid));
                        if selected {
                            text = text.color(theme::ACCENT);
                        }
                        if p.window.as_ref().is_some_and(|w| w.foreground) {
                            text = text.strong();
                        }
                        ui.add(Label::new(text).truncate());
                    });
                    widgets::text(
                        ui,
                        w(1),
                        Align::Min,
                        RichText::new(p.api.label()).color(theme::TEXT_WEAK),
                    );
                    widgets::text(ui, w(2), Align::Max, format!("{:.0}", p.fps));
                    widgets::text(ui, w(3), Align::Max, ms(p.avg_ms));
                    widgets::text(ui, w(4), Align::Max, format!("{:.0} fps", p.low_fps));
                    widgets::text(ui, w(5), Align::Max, ms(p.p99_ms));
                    widgets::text(ui, w(6), Align::Max, ms(p.max_ms));
                    widgets::text(
                        ui,
                        w(7),
                        Align::Max,
                        RichText::new(if p.stutters == 0 {
                            String::new()
                        } else {
                            p.stutters.to_string()
                        })
                        .color(theme::BAD),
                    );
                    widgets::text(
                        ui,
                        w(8),
                        Align::Min,
                        RichText::new(display(p)).color(theme::TEXT_WEAK),
                    );
                });
            })
            .response
            .interact(Sense::click());
        if response.clicked() {
            page.selected = Some(p.pid);
        }
    }
    let shown = page
        .selected
        .and_then(|pid| frames.processes.iter().find(|p| p.pid == pid))
        .or_else(|| {
            frames
                .processes
                .iter()
                .find(|p| p.window.as_ref().is_some_and(|w| w.foreground))
        })
        .or(frames.processes.first());
    if let Some(p) = shown {
        ui.add_space(8.0);
        frame_graph(ui, p, frames, recording, out);
    }
}

/// The last frames of one program, one bar each; stutters in red, the
/// monitor's refresh interval as a line.
fn frame_graph(
    ui: &mut Ui,
    p: &ProcessFrames,
    frames: &FrameStats,
    recording: bool,
    out: &mut Vec<UiCmd>,
) {
    let refresh = p.window.as_ref().map(|w| w.refresh_hz).filter(|&hz| hz > 0);
    let interval = refresh.map(|hz| 1000.0 / hz as f32);
    let about = format!(
        "{}: the last {} frames{}  ·  taller is slower; red ones are stutters",
        p.name,
        p.frame_times.len(),
        match (refresh, interval) {
            (Some(hz), Some(i)) => format!("  ·  its display refreshes every {i:.1} ms ({hz} Hz)"),
            _ => String::new(),
        }
    );
    let width = ui.available_width().min(1400.0);
    // The button first, from the right: the words take what is left.
    ui.allocate_ui_with_layout(
        vec2(width, 22.0),
        egui::Layout::right_to_left(Align::Center),
        |ui| {
            #[cfg(windows)]
            if ui
                .add_enabled(
                    !recording,
                    egui::Button::new(widgets::icon_text(
                        ui,
                        theme::icon::RECORD,
                        "Record a session",
                    )),
                )
                .on_hover_text(format!(
                    "Records {} from now until you press Stop or it exits: its pace, every \
                     stutter and what each was spent on. Kept under Sessions.",
                    p.name
                ))
                .on_disabled_hover_text("A session is being recorded; stop it first.")
                .clicked()
            {
                out.push(UiCmd::RecordSession(p.pid));
            }
            #[cfg(not(windows))]
            let _ = (recording, &out);
            ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                ui.add(
                    Label::new(
                        RichText::new(about)
                            .size(theme::META)
                            .color(theme::TEXT_WEAK),
                    )
                    .truncate(),
                );
            });
        },
    );
    let (rect, response) = ui.allocate_exact_size(vec2(width, 150.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, theme::BG);
    let times = &p.frame_times;
    // Scale to the slow frames, not the average, so a stutter stands out
    // and does not flatten everything else.
    let raw = (p.p99_ms * 1.6)
        .max(interval.unwrap_or(0.0) * 2.5)
        .max(p.avg_ms * 2.0);
    // Steps of 10 ms up to 100: 1-2-5 steps would leave a 60 fps game
    // using a third of the height.
    let top = if raw <= 100.0 {
        ((raw / 10.0).ceil() * 10.0).max(10.0)
    } else {
        crate::graph::nice_ceiling(raw)
    };
    let grid = Stroke::new(1.0, theme::GRID);
    for i in 1..4 {
        painter.hline(
            rect.x_range(),
            rect.top() + rect.height() * i as f32 / 4.0,
            grid,
        );
    }
    let y = |v: f32| rect.bottom() - (v / top).min(1.0) * rect.height();
    if !times.is_empty() {
        let n = times.len().min(rect.width() as usize).max(1);
        let skip = times.len() - n;
        let dx = rect.width() / n as f32;
        // A stutter is far above its neighbours.
        let stutter_ms: Vec<f32> = frames
            .stutters
            .iter()
            .filter(|s| s.pid == p.pid)
            .map(|s| s.frame_ms)
            .collect();
        for (i, &v) in times.iter().skip(skip).enumerate() {
            let x = rect.left() + i as f32 * dx;
            let late = stutter_ms.iter().any(|&s| (s - v).abs() < 0.05);
            let color = if late {
                theme::BAD
            } else {
                theme::GPU.gamma_multiply(0.85)
            };
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(x, y(v)),
                    Pos2::new((x + dx - 0.5).max(x + 1.0), rect.bottom()),
                ),
                0.0,
                color,
            );
        }
    }
    if let Some(i) = interval {
        painter.hline(rect.x_range(), y(i), Stroke::new(1.0, theme::TEXT_DIM));
    }
    painter.text(
        rect.left_top() + vec2(6.0, 4.0),
        egui::Align2::LEFT_TOP,
        format!("{top:.0} ms"),
        egui::FontId::proportional(theme::CAPTION),
        theme::TEXT_DIM,
    );
    painter.rect_stroke(
        rect,
        2.0,
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );
    response.on_hover_text(format!(
        "Average {}  ·  99 % of frames within {}  ·  longest {}",
        ms(p.avg_ms),
        ms(p.p99_ms),
        ms(p.max_ms)
    ));
}

/// The DPCs and interrupts that ended while the late frame was due.
fn spikes_during<'a>(s: &Stutter, spikes: &'a [LatencySpike]) -> Vec<&'a LatencySpike> {
    let from = s.at - Duration::from_secs_f32(s.frame_ms / 1000.0 + 0.005);
    let to = s.at + Duration::from_millis(5);
    let mut found: Vec<&LatencySpike> = spikes
        .iter()
        .filter(|x| x.at >= from && x.at <= to)
        .collect();
    found.sort_by(|a, b| b.us.total_cmp(&a.us));
    found.truncate(2);
    found
}

/// The sound that dropped out while the late frame was due or within half
/// a second of it, the longest first. A recording's trouble is left out.
fn sound_during<'a>(s: &Stutter, dropouts: &'a [Dropout]) -> Option<&'a Dropout> {
    let from = s.at - Duration::from_secs_f32(s.frame_ms / 1000.0) - WITH_A_STUTTER;
    let to = s.at + WITH_A_STUTTER;
    dropouts
        .iter()
        .filter(|d| !d.capture && d.at >= from && d.at <= to)
        .max_by(|a, b| a.ms.unwrap_or(0.0).total_cmp(&b.ms.unwrap_or(0.0)))
}

/// How long a dropout went on, as far as Windows said.
fn lasted(d: &Dropout) -> Option<String> {
    let length = d.ms?;
    Some(if d.more {
        format!("over {}", ms(length))
    } else {
        ms(length)
    })
}

/// What else was going on when a stutter happened, in a line.
fn explain(
    s: &Stutter,
    page: &StuttersPage,
    latency: Option<&LatencyStats>,
    audio: Option<&AudioStats>,
) -> String {
    let mut parts = Vec::new();
    // Known while a session is recorded: what ran while the frame was late.
    if let Some(evidence) = &s.evidence {
        parts.push(evidence.cause().sentence());
    }
    // Heard as well as seen: more than the drawing was held up.
    if let Some(d) = audio.and_then(|a| sound_during(s, &a.dropouts)) {
        parts.push(match lasted(d) {
            Some(length) => format!("sound dropped out for {length}"),
            None => "sound dropped out".to_string(),
        });
    }
    if let Some(l) = latency {
        for x in spikes_during(s, &l.spikes) {
            parts.push(format!(
                "{} {} {} on CPU {}",
                x.driver,
                match x.kind {
                    Kind::Dpc => "DPC",
                    Kind::Isr => "interrupt",
                },
                micros(x.us),
                x.cpu
            ));
        }
    }
    if let Some(m) = page.moment(s.at) {
        // Video memory full: what the card reads from system memory instead
        // comes across PCIe, many times slower.
        match m.spilling.iter().find(|(pid, _, _)| *pid == s.pid) {
            Some((_, _, bytes)) => parts.push(format!(
                "video memory full: {} of its own in system memory",
                fmt::bytes(*bytes)
            )),
            None => {
                if let Some((_, name, bytes)) = m.spilling.first() {
                    parts.push(format!(
                        "video memory full: {name} keeps {} in system memory",
                        fmt::bytes(*bytes)
                    ));
                }
            }
        }
        if !m.started.is_empty() {
            parts.push(format!(
                "{} started",
                m.started
                    .iter()
                    .map(|n| &**n)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let others: Vec<String> = m
            .top
            .iter()
            .filter(|(pid, _, _)| *pid != s.pid)
            .take(2)
            .map(|(_, name, cpu)| format!("{name} {cpu:.0} %"))
            .collect();
        parts.push(format!(
            "CPU {:.0} %{}",
            m.cpu,
            if others.is_empty() {
                String::new()
            } else {
                format!(" ({})", others.join(", "))
            }
        ));
        if m.disk >= 1024.0 * 1024.0 {
            parts.push(format!("disk {}", fmt::rate_always(m.disk)));
        }
        if m.interval > Duration::from_secs(2) {
            parts.push(format!("over {} s", m.interval.as_secs()));
        }
    }
    parts.join("  ·  ")
}

fn stutters(
    ui: &mut Ui,
    page: &StuttersPage,
    frames: &FrameStats,
    latency: Option<&LatencyStats>,
    audio: Option<&AudioStats>,
) {
    widgets::section(ui, "Stutters");
    if frames.stutters.is_empty() {
        caption(
            ui,
            "None so far. A stutter is a frame that took more than twice as long as the ones \
             before it, while the pace was steady.",
        );
        return;
    }
    caption(
        ui,
        "Newest first. Beside each, what else happened then: sound that dropped out, a driver \
         that held a processor over a millisecond while the frame was due, processes that \
         started, and the busiest ones in that refresh. While a session is recorded, what the \
         frame was spent on comes first.",
    );
    let columns: [(&str, f32, Align); 5] = [
        ("Time", 100.0, Align::Min),
        ("Program", 170.0, Align::Min),
        ("Frame", 70.0, Align::Max),
        ("Typical", 70.0, Align::Max),
        ("At that moment", 700.0, Align::Min),
    ];
    widgets::header(ui, &columns);
    for (i, s) in frames
        .stutters
        .iter()
        .rev()
        .take(STUTTERS_SHOWN)
        .enumerate()
    {
        let why = explain(s, page, latency, audio);
        widgets::row(ui, i, |ui| {
            widgets::text(
                ui,
                columns[0].1,
                Align::Min,
                RichText::new(fmt::clock(s.at, true)).color(theme::TEXT_WEAK),
            );
            widgets::text(ui, columns[1].1, Align::Min, &*s.name);
            widgets::text(
                ui,
                columns[2].1,
                Align::Max,
                RichText::new(ms(s.frame_ms)).color(theme::BAD),
            );
            widgets::text(
                ui,
                columns[3].1,
                Align::Max,
                RichText::new(ms(s.typical_ms)).color(theme::TEXT_WEAK),
            );
            widgets::cell(ui, columns[4].1, Align::Min, |ui| {
                ui.add(Label::new(RichText::new(&why).color(theme::TEXT_WEAK)).truncate())
                    .on_hover_text(&why);
            });
        });
    }
}

/// The programs a dropout is set beside, in a few words.
fn beside(d: &Dropout) -> String {
    if d.programs.is_empty() {
        return if d.capture {
            "no program was listed as recording".to_string()
        } else {
            "no program was listed as playing".to_string()
        };
    }
    let names = d
        .programs
        .iter()
        .map(|(_, name)| &**name)
        .collect::<Vec<_>>()
        .join(", ");
    if d.capture {
        format!("recording: {names}")
    } else {
        names
    }
}

/// What is known beside the dropouts themselves: who plays now, and what
/// was heard but is not counted.
fn sound_asides(audio: &AudioStats) -> Vec<String> {
    let mut asides = Vec::new();
    if !audio.playing.is_empty() {
        asides.push(format!(
            "Playing now: {}",
            audio
                .playing
                .iter()
                .map(|name| &**name)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    match audio.idle_streams {
        0 => {}
        1 => asides.push("1 stream is left running unused, which is no dropout".into()),
        n => asides.push(format!(
            "{n} streams are left running unused, which is no dropout"
        )),
    }
    if audio.at_an_edge > 0 {
        asides.push(format!(
            "{} not counted: a program began or stopped playing just then",
            audio.at_an_edge
        ));
    }
    if audio.lost_events > 0 {
        asides.push(format!("{} events were lost", audio.lost_events));
    }
    asides
}

fn sound(ui: &mut Ui, audio: Option<&AudioStats>, error: Option<&str>) {
    let Some(audio) = audio else {
        widgets::section(ui, "Sound dropouts");
        caption(
            ui,
            match error {
                Some(e) => format!("Not listened for: {e}"),
                None => "Starting to listen…".to_string(),
            },
        );
        return;
    };
    let title = match audio.count {
        0 => "Sound dropouts".to_string(),
        n => format!("Sound dropouts ({n})"),
    };
    widgets::section(ui, &title);
    caption(
        ui,
        if audio.dropouts.is_empty() {
            "None so far. Windows' audio engine says when a program's sound was not there in \
             time, when recorded sound was not taken in time, and when the sound device's own \
             stream broke."
        } else {
            "Newest first, as Windows' audio engine saw them. It says which stream ran dry, not \
             whose it was: beside each are the programs that were playing then."
        },
    );
    let asides = sound_asides(audio);
    if !asides.is_empty() {
        caption(ui, asides.join("  ·  "));
    }
    if audio.dropouts.is_empty() {
        return;
    }
    let columns: [(&str, f32, Align); 4] = [
        ("Time", 100.0, Align::Min),
        ("Lasted", 80.0, Align::Max),
        ("What Windows saw", 400.0, Align::Min),
        ("Playing then", 530.0, Align::Min),
    ];
    widgets::header(ui, &columns);
    for (i, d) in audio.dropouts.iter().rev().take(DROPOUTS_SHOWN).enumerate() {
        let who = beside(d);
        widgets::row(ui, i, |ui| {
            widgets::text(
                ui,
                columns[0].1,
                Align::Min,
                RichText::new(fmt::clock(d.at, true)).color(theme::TEXT_WEAK),
            );
            widgets::text(
                ui,
                columns[1].1,
                Align::Max,
                match lasted(d) {
                    Some(length) => RichText::new(length).color(theme::BAD),
                    None => RichText::new("—").color(theme::TEXT_WEAK),
                },
            );
            widgets::cell(ui, columns[2].1, Align::Min, |ui| {
                ui.add(Label::new(d.what).truncate()).on_hover_text(d.what);
            });
            widgets::cell(ui, columns[3].1, Align::Min, |ui| {
                ui.add(Label::new(RichText::new(&who).color(theme::TEXT_WEAK)).truncate())
                    .on_hover_text(&who);
            });
        });
    }
}

/// Five buckets as a stacked bar: green under 0.1 ms to red over 2 ms.
fn histogram(ui: &mut Ui, width: f32, d: &DriverLatency) {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 10.0), Sense::hover());
    let buckets: Vec<u64> = (0..5)
        .map(|b| d.dpc.histogram[b] + d.isr.histogram[b])
        .collect();
    let total: u64 = buckets.iter().sum();
    if total == 0 {
        return;
    }
    let colors = [
        theme::GOOD.gamma_multiply(0.7),
        theme::GOOD,
        theme::ELEVATED_TEXT,
        theme::DISK_WRITE,
        theme::BAD,
    ];
    // Rare long ones would vanish at their true share: at least 2 px each,
    // taken from the short ones.
    let mut widths: Vec<f32> = buckets
        .iter()
        .map(|&n| {
            if n == 0 {
                0.0
            } else {
                (rect.width() * n as f32 / total as f32).max(2.0)
            }
        })
        .collect();
    let longer: f32 = widths[1..].iter().sum();
    widths[0] = (rect.width() - longer).max(0.0).min(widths[0]);
    let mut x = rect.left();
    let painter = ui.painter();
    for (b, w) in widths.into_iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        let right = (x + w).min(rect.right());
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(x, rect.top()), Pos2::new(right, rect.bottom())),
            0.0,
            colors[b],
        );
        x = right;
    }
    response.on_hover_text(format!(
        "Under 0.1 ms: {}  ·  0.1–0.5 ms: {}  ·  0.5–1 ms: {}  ·  1–2 ms: {}  ·  over 2 ms: {}",
        fmt::count(buckets[0]),
        fmt::count(buckets[1]),
        fmt::count(buckets[2]),
        fmt::count(buckets[3]),
        fmt::count(buckets[4]),
    ));
}

/// The system timer's resolution, and the programs that asked for a finer
/// one (TimerResolution tools, `powercfg /energy`).
#[cfg_attr(not(windows), allow(dead_code))]
fn timer(ui: &mut Ui, page: &mut StuttersPage) {
    if let Some(rx) = &page.timer_reading
        && let Ok(read) = rx.try_recv()
    {
        page.timer = Some(read);
        page.timer_reading = None;
    }
    if page.timer.is_none() && page.timer_reading.is_none() {
        page.read_timer(ui.ctx());
    }
    ui.horizontal(|ui| {
        widgets::section(ui, "Timer resolution");
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let reading = page.timer_reading.is_some();
            if ui
                .add_enabled(!reading, egui::Button::new("Read again"))
                .clicked()
            {
                page.read_timer(ui.ctx());
            }
            if reading {
                ui.spinner();
            }
        });
    });
    caption(
        ui,
        "How often Windows' clock interrupt fires. Programs ask for a finer one to sleep and \
         pace frames on time, and the finest request wins (on Windows 11, among programs in \
         view). A finer timer also wakes the processor more often: more power and heat at idle.",
    );
    ui.add_space(4.0);
    let t = match &page.timer {
        None => return,
        Some(Err(e)) => {
            ui.label(RichText::new(e).color(theme::BAD));
            return;
        }
        Some(Ok(t)) => t,
    };
    ui.horizontal(|ui| {
        ui.label(
            widgets::strong(timer_words(t.current_ms), theme::SUBTITLE).color(if t.raised() {
                theme::ELEVATED_TEXT
            } else {
                theme::TEXT
            }),
        );
        ui.label(
            RichText::new(format!(
                "now  ·  Windows' default {}, the finest {}",
                timer_words(t.coarsest_ms),
                timer_words(t.finest_ms)
            ))
            .color(theme::TEXT_WEAK),
        );
    });
    if let Some(why) = &t.requests_unknown {
        caption(ui, format!("Who asked for it: {why}."));
        return;
    }
    if t.requests.is_empty() {
        caption(ui, "No program asks for a finer timer.");
        return;
    }
    // One line per program and request: Chrome asks once per process.
    let mut lines: Vec<(f64, &str, usize)> = Vec::new();
    for r in &t.requests {
        match lines
            .iter_mut()
            .find(|(ms, n, _)| *ms == r.ms && *n == r.name)
        {
            Some(line) => line.2 += 1,
            None => lines.push((r.ms, &r.name, 1)),
        }
    }
    egui::Grid::new("timer-requests")
        .num_columns(2)
        .spacing([16.0, 3.0])
        .show(ui, |ui| {
            for (ms, name, n) in lines {
                let finest = (ms - t.current_ms).abs() < 0.005 || ms < t.current_ms;
                ui.label(RichText::new(timer_words(ms)).color(if finest {
                    theme::ELEVATED_TEXT
                } else {
                    theme::TEXT_WEAK
                }));
                ui.label(if n > 1 {
                    format!("{name}  ×{n}")
                } else {
                    name.to_string()
                });
                ui.end_row();
            }
        });
    if t.requests.iter().any(|r| r.ms < t.finest_ms) {
        caption(
            ui,
            format!(
                "A request finer than {} gets {}, the finest the hardware does.",
                timer_words(t.finest_ms),
                timer_words(t.finest_ms)
            ),
        );
    }
}

fn drivers(ui: &mut Ui, latency: &LatencyStats, out: &mut Vec<UiCmd>) {
    ui.horizontal(|ui| {
        widgets::section(ui, words::SECTION);
        #[cfg(windows)]
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .button("Live kernel dump")
                .on_hover_text(
                    "The kernel's memory as it is now, for WinDbg: what a driver is doing while \
                     the PC stutters or hangs. Nothing stops.",
                )
                .clicked()
            {
                out.push(UiCmd::ConfirmKernelDump);
            }
        });
    });
    #[cfg(not(windows))]
    let _ = &out;
    caption(
        ui,
        format!(
            "{} Measured for {}{}{}.",
            words::WHAT,
            fmt::span(latency.measured),
            if latency.lost_events > 0 {
                format!(", {} events lost", fmt::count(latency.lost_events as u64))
            } else {
                String::new()
            },
            if latency.discarded > 0 {
                format!(
                    "; {} with an impossible start time left out",
                    fmt::count(latency.discarded)
                )
            } else {
                String::new()
            }
        ),
    );
    if latency.unnamed {
        caption(
            ui,
            "Windows hides driver addresses without administrator rights, so the drivers \
             cannot be named.",
        );
    }
    // The longest per processor, as a strip of bars.
    if !latency.per_cpu_highest_us.is_empty() {
        let n = latency.per_cpu_highest_us.len();
        let width = (ui.available_width().min(900.0) / n as f32).clamp(6.0, 24.0);
        let (rect, response) = ui.allocate_exact_size(vec2(width * n as f32, 28.0), Sense::hover());
        let painter = ui.painter();
        let top = 2000.0f32;
        for (i, &us) in latency.per_cpu_highest_us.iter().enumerate() {
            let h = (us / top).min(1.0) * rect.height();
            let x = rect.left() + i as f32 * width;
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(x + 1.0, rect.bottom() - h.max(1.0)),
                    Pos2::new(x + width - 1.0, rect.bottom()),
                ),
                1.0,
                if us < 500.0 {
                    theme::GOOD.gamma_multiply(0.7)
                } else {
                    latency_color(us)
                },
            );
        }
        let worst = latency
            .per_cpu_highest_us
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1));
        if let Some((cpu, us)) = worst {
            response.on_hover_text(format!(
                "{} (bars up to 2 ms). Worst: CPU {cpu}, {}.",
                words::LONGEST,
                micros(*us)
            ));
        }
        ui.add_space(4.0);
    }
    let columns: [(&str, f32, Align); 8] = [
        (words::HANDLER, 170.0, Align::Min),
        ("Longest", 80.0, Align::Max),
        ("Lately", 80.0, Align::Max),
        (words::DEFERRED, 70.0, Align::Max),
        ("Interrupts/s", 90.0, Align::Max),
        ("Of a core", 76.0, Align::Max),
        ("How long they take", 180.0, Align::Min),
        (words::WHERE, 360.0, Align::Min),
    ];
    widgets::header(ui, &columns);
    let shown = latency.drivers.len().min(DRIVERS_SHOWN);
    for (i, d) in latency.drivers.iter().take(shown).enumerate() {
        let longest = d.highest_us();
        let lately = d.dpc.recent_highest_us.max(d.isr.recent_highest_us);
        widgets::row(ui, i, |ui| {
            widgets::text(ui, columns[0].1, Align::Min, &*d.driver);
            widgets::text(
                ui,
                columns[1].1,
                Align::Max,
                RichText::new(micros(longest)).color(latency_color(longest)),
            );
            widgets::text(
                ui,
                columns[2].1,
                Align::Max,
                RichText::new(if lately > 0.0 {
                    micros(lately)
                } else {
                    String::new()
                })
                .color(latency_color(lately)),
            );
            widgets::text(
                ui,
                columns[3].1,
                Align::Max,
                format!("{:.0}", d.dpc.per_sec),
            );
            widgets::text(
                ui,
                columns[4].1,
                Align::Max,
                format!("{:.0}", d.isr.per_sec),
            );
            widgets::text(
                ui,
                columns[5].1,
                Align::Max,
                format!("{:.2} %", (d.dpc.busy + d.isr.busy) * 100.0),
            );
            widgets::cell(ui, columns[6].1, Align::Min, |ui| {
                histogram(ui, columns[6].1 - 12.0, d)
            });
            widgets::text(
                ui,
                columns[7].1,
                Align::Min,
                RichText::new(&*d.path).small().color(theme::TEXT_DIM),
            );
        });
    }
    // The table keeps its height as drivers come and go.
    widgets::blank_rows(
        ui,
        shown,
        DRIVERS_SHOWN.min(latency.drivers.len().max(8)),
        100.0,
    );
}

/// Whether this system reports games' frames (Windows' present events);
/// Linux has nothing of the kind.
const FRAMES: bool = cfg!(windows);

/// No frame times to show, only the interrupt timing.
fn interrupts_only(ui: &mut Ui, snap: &Snapshot, relaunching: bool, out: &mut Vec<UiCmd>) {
    if let Some(e) = snap.system.frame_trace_error.as_deref() {
        caption(ui, format!("No frame times: {e}."));
        ui.add_space(6.0);
    }
    if let Some(e) = snap.system.latency_trace_error.as_deref() {
        ui.horizontal(|ui| {
            ui.label(widgets::icon(theme::icon::LOCK, 13.0).color(theme::ELEVATED_TEXT));
            ui.label(
                RichText::new(format!("Interrupt timing could not start: {e}."))
                    .color(theme::ELEVATED_TEXT),
            );
            if ui
                .add_enabled(!relaunching, egui::Button::new(crate::platform::ELEVATE))
                .clicked()
            {
                out.push(UiCmd::RelaunchElevated);
            }
        });
        return;
    }
    let Some(latency) = snap.system.latency.clone() else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Starting the interrupt trace…").color(theme::TEXT_WEAK));
        });
        return;
    };
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            drivers(ui, &latency, out);
            ui.add_space(10.0);
        });
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    page: &mut StuttersPage,
    snap: &Snapshot,
    elevated: bool,
    watching: &mut bool,
    #[cfg_attr(not(windows), allow(unused_variables))] record: &mut bool,
    relaunching: bool,
    out: &mut Vec<UiCmd>,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(words::INTRO)
                .size(theme::META)
                .color(theme::TEXT_WEAK),
        );
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            ui.checkbox(watching, "Keep watching with this page closed")
                .on_hover_text(words::WATCH);
        });
    });
    ui.add_space(6.0);
    if !FRAMES {
        interrupts_only(ui, snap, relaunching, out);
        return;
    }
    #[cfg(windows)]
    {
        ui.horizontal(|ui| {
            for (showing, label, about) in [
                (
                    Showing::Now,
                    "Now",
                    "What draws frames right now, and the stutters as they happen",
                ),
                (
                    Showing::Sessions,
                    "Sessions",
                    "Recordings kept: a game's pace and stutters from start to end, with what \
                     each stutter was spent on",
                ),
            ] {
                if ui
                    .selectable_label(page.showing == showing, label)
                    .on_hover_text(about)
                    .clicked()
                {
                    page.showing = showing;
                    if showing == Showing::Sessions {
                        page.sessions.read_again();
                    }
                }
            }
        });
        ui.add_space(4.0);
        if let Some(live) = &snap.system.session {
            crate::sessions_view::live_strip(ui, live, out);
            ui.add_space(6.0);
        }
        if page.showing == Showing::Sessions {
            crate::sessions_view::show(ui, &mut page.sessions, record, elevated, out);
            return;
        }
    }
    let error = snap
        .system
        .frame_trace_error
        .as_deref()
        .or(snap.system.latency_trace_error.as_deref());
    if !elevated {
        ui.horizontal(|ui| {
            ui.label(widgets::icon(theme::icon::LOCK, 13.0).color(theme::ELEVATED_TEXT));
            ui.label(
                RichText::new(
                    "Frame times, sound dropouts and driver timing come from kernel tracing, \
                     which needs Anabolic running as administrator.",
                )
                .color(theme::ELEVATED_TEXT),
            );
            if ui
                .add_enabled(!relaunching, egui::Button::new("Restart as admin"))
                .clicked()
            {
                out.push(UiCmd::RelaunchElevated);
            }
        });
        return;
    }
    if let Some(e) = error {
        ui.label(RichText::new(format!("Tracing could not start: {e}")).color(theme::BAD));
    }
    let Some(frames) = snap.system.frames.clone() else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Starting the traces…").color(theme::TEXT_WEAK));
        });
        return;
    };
    let latency = snap.system.latency.clone();
    let audio = snap.system.audio.clone();
    let recording = snap.system.session.is_some();
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            programs(ui, page, &frames, recording, out);
            ui.add_space(14.0);
            stutters(ui, page, &frames, latency.as_deref(), audio.as_deref());
            ui.add_space(14.0);
            sound(
                ui,
                audio.as_deref(),
                snap.system.audio_trace_error.as_deref(),
            );
            ui.add_space(14.0);
            match &latency {
                Some(l) => drivers(ui, l, out),
                None => caption(ui, "Driver timing is starting…"),
            }
            ui.add_space(14.0);
            #[cfg(windows)]
            timer(ui, page);
            ui.add_space(10.0);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn sound_that_dropped_out_is_set_beside_the_late_frame() {
        use anabolic_core::audio::DropoutKind;
        let at = UNIX_EPOCH + Duration::from_secs(1_000_000);
        // A frame of 200 ms that ended at `at`.
        let s = Stutter {
            pid: 1,
            name: "game.exe".into(),
            at,
            frame_ms: 200.0,
            typical_ms: 7.0,
            end_ticks: 0,
            presenter: 0,
            chain: 0,
            evidence: None,
        };
        let dropout = |ms_before: i64, ms: Option<f32>, capture: bool| Dropout {
            at: if ms_before >= 0 {
                at - Duration::from_millis(ms_before as u64)
            } else {
                at + Duration::from_millis(-ms_before as u64)
            },
            ticks: 0,
            kind: DropoutKind::ProgramLate,
            capture,
            ms,
            more: false,
            what: "A program's stream was empty when the engine came",
            programs: vec![(1, "game.exe".into()), (2, "chat.exe".into())],
        };
        let dropouts = [
            // A second before the frame began: another matter.
            dropout(1_200, Some(900.0), false),
            // While it was being drawn, and just after it.
            dropout(150, Some(40.0), false),
            dropout(-400, Some(230.0), false),
            // A recording's trouble is not the game's sound.
            dropout(100, Some(500.0), true),
            // A second after.
            dropout(-1_000, Some(800.0), false),
        ];
        let found = sound_during(&s, &dropouts).expect("one came with it");
        assert_eq!(found.ms, Some(230.0));
        assert!(sound_during(&s, &dropouts[..1]).is_none());
        assert!(sound_during(&s, &dropouts[3..]).is_none());

        assert_eq!(lasted(&dropouts[1]).as_deref(), Some("40.0 ms"));
        assert_eq!(lasted(&dropout(0, None, false)), None);
        let long = Dropout {
            more: true,
            ..dropout(0, Some(2000.0), false)
        };
        assert_eq!(lasted(&long).as_deref(), Some("over 2000 ms"));

        assert_eq!(beside(&dropouts[1]), "game.exe, chat.exe");
        assert_eq!(beside(&dropouts[3]), "recording: game.exe, chat.exe");
        let nobody = Dropout {
            programs: Vec::new(),
            ..dropout(0, None, false)
        };
        assert_eq!(beside(&nobody), "no program was listed as playing");

        let stats = AudioStats {
            playing: vec!["game.exe".into(), "chat.exe".into()],
            idle_streams: 2,
            at_an_edge: 1,
            ..Default::default()
        };
        assert_eq!(
            sound_asides(&stats),
            [
                "Playing now: game.exe, chat.exe",
                "2 streams are left running unused, which is no dropout",
                "1 not counted: a program began or stopped playing just then",
            ]
        );
        assert!(sound_asides(&AudioStats::default()).is_empty());
    }

    #[test]
    fn spikes_line_up_with_the_late_frame() {
        let at = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let s = Stutter {
            pid: 1,
            name: "game.exe".into(),
            at,
            frame_ms: 40.0,
            typical_ms: 7.0,
            end_ticks: 0,
            presenter: 0,
            chain: 0,
            evidence: None,
        };
        let spike = |ms_before: u64, us: f32| LatencySpike {
            at: at - Duration::from_millis(ms_before),
            driver: "x.sys".into(),
            kind: Kind::Dpc,
            cpu: 0,
            us,
        };
        let spikes = [spike(30, 1500.0), spike(200, 3000.0), spike(10, 1100.0)];
        let found = spikes_during(&s, &spikes);
        // The one 200 ms earlier ended before the frame was due.
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].us, 1500.0);
    }

    #[test]
    fn clock_has_milliseconds() {
        let t = fmt::clock(UNIX_EPOCH + Duration::from_millis(1_700_000_000_123), true);
        assert!(t.ends_with(".123"), "{t}");
        assert_eq!(t.len(), 12);
    }
}
