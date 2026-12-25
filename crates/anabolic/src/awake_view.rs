// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Performance > Sleep: who keeps this PC awake now and why, whether it
//! would sleep by itself at all, what may wake it and what woke it the
//! last times. Read while the page shows, on a thread of its own.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anabolic_core::awake::{self, Ask, Asker, Awake, Effect, Request, Wake, WakeTimer};
use anabolic_core::sysinfo::local_time;
use anabolic_core::{ProcState, Snapshot};
use crossbeam_channel::{Receiver, bounded};
use eframe::egui::{self, Align, Frame, Label, Layout, Margin, RichText, Stroke, Ui, vec2};

use crate::proc_table::UiCmd;
use crate::{fmt, theme, widgets};

/// How often who asks is read again while the page shows: a request
/// comes with a video that plays and goes when it ends.
const EVERY: Duration = Duration::from_secs(5);
/// How often everything is: the devices allowed to wake the PC and the
/// log's wakes take a quarter of a second to read and seldom change.
const ALL: Duration = Duration::from_secs(120);
/// The wakes shown until more are asked for.
const WAKES: usize = 8;

#[derive(Default)]
pub struct AwakeView {
    read: Option<Arc<Awake>>,
    reading: Option<Receiver<Awake>>,
    read_at: Option<Instant>,
    /// When everything was last read.
    all_at: Option<Instant>,
    /// The requests that hold nothing off are folded away until asked for.
    show_other: bool,
    show_wakes: bool,
}

impl AwakeView {
    /// Reads on a thread of its own. `all`: everything, not only what
    /// changes from one moment to the next.
    fn start(&mut self, ctx: &egui::Context, all: bool) {
        let before = if all { None } else { self.read.clone() };
        let all = before.is_none();
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("awake".into())
            .spawn(move || {
                let read = match (sample(), &before) {
                    (Some(sample), _) => sample,
                    (None, Some(before)) => awake::again(before),
                    (None, None) => awake::read(),
                };
                let _ = tx.send(read);
                crate::repaint(&ctx);
            });
        if spawned.is_ok() {
            self.reading = Some(rx);
            self.read_at = Some(Instant::now());
            if all {
                self.all_at = self.read_at;
            }
        }
    }

    /// Reads when due; call every frame, with whether the page is on
    /// screen.
    pub fn tick(&mut self, ctx: &egui::Context, shown: bool) {
        if let Some(rx) = &self.reading
            && let Ok(read) = rx.try_recv()
        {
            self.read = Some(Arc::new(read));
            self.reading = None;
        }
        if !shown || self.reading.is_some() {
            return;
        }
        if self.read_at.is_none_or(|at| at.elapsed() >= EVERY) {
            let all = self.all_at.is_none_or(|at| at.elapsed() >= ALL);
            self.start(ctx, all);
        }
    }

    pub fn get(&self) -> Option<&Awake> {
        self.read.as_deref()
    }
}

/// ANABOLIC_TEST_AWAKE in a debug build: this machine's reading with a
/// made-up wake timer and wakes added, for a PC that has none to show the
/// page with.
fn sample() -> Option<Awake> {
    #[cfg(debug_assertions)]
    if std::env::var_os("ANABOLIC_TEST_AWAKE").is_some() {
        use anabolic_core::awake::WokeBy;
        let mut read = awake::read();
        let hour = 36_000_000_000i64;
        read.timers.get_or_insert_default().push(WakeTimer {
            asker: Asker::Service {
                path: r"\Device\HarddiskVolume3\Windows\System32\svchost.exe".into(),
                pid: 4,
                name: Some("Schedule".into()),
            },
            reason: Some(
                "Windows will execute 'NT TASK\\Example\\Nightly' scheduled task that requested \
                 waking the computer."
                    .into(),
            ),
            due: read.at + 5 * hour + hour / 3,
            period_ms: 0,
        });
        let day = 24 * hour;
        read.wakes = vec![
            Wake {
                slept: read.at - 9 * hour,
                woke: read.at - 2 * hour,
                by: WokeBy::PowerButton,
                hibernated: false,
            },
            Wake {
                slept: read.at - day - 8 * hour,
                woke: read.at - day - 5 * hour,
                by: WokeBy::Device("Example Ethernet Controller".into()),
                hibernated: false,
            },
            Wake {
                slept: read.at - 2 * day - 9 * hour,
                woke: read.at - 2 * day - 6 * hour,
                by: WokeBy::Timer {
                    what: "Windows will execute 'NT TASK\\Example\\Nightly' scheduled task that \
                           requested waking the computer."
                        .into(),
                    owner: "svchost.exe".into(),
                },
                hibernated: true,
            },
        ];
        return Some(read);
    }
    None
}

/// The Performance page's line for the view.
pub fn summary(read: Option<&Awake>) -> String {
    match read {
        Some(read) => read.summary(),
        None => "What holds it awake".into(),
    }
}

fn weak(text: impl Into<String>) -> RichText {
    RichText::new(text).color(theme::TEXT_WEAK)
}

fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text).color(theme::TEXT_DIM)
}

/// A FILETIME as local "2026-03-02 05:30".
fn minute(filetime: i64) -> String {
    local_time(filetime).map_or_else(String::new, |t| t.chars().take(16).collect())
}

/// The span between two FILETIMEs in words.
fn between(from: i64, to: i64) -> String {
    fmt::days(Duration::from_secs((to - from).max(0) as u64 / 10_000_000))
}

/// What a process is called now; None when it is gone.
fn process_name(snap: &Snapshot, pid: u32) -> Option<String> {
    snap.processes
        .iter()
        .find(|p| p.pid == pid && p.state != ProcState::Exited)
        .map(|p| p.name.to_string())
}

/// The programs with sound running on an endpoint, by name.
pub fn sound_names(snap: &Snapshot, pids: &[u32]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for &pid in pids {
        let name = if pid == 0 {
            "Windows' own sounds".to_string()
        } else {
            process_name(snap, pid).unwrap_or_else(|| format!("process {pid}"))
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn bar(effect: Effect) -> egui::Color32 {
    match effect {
        Effect::NoSleep | Effect::AwayMode => theme::ELEVATED_TEXT,
        Effect::ScreenOn => theme::CPU,
        Effect::Neither => theme::BORDER_STRONG,
    }
}

/// One request, in a card with its effect's colour down the side.
fn card(ui: &mut Ui, r: &Request, a: &Awake, snap: &Snapshot, out: &mut Vec<UiCmd>) {
    let effect = r.effect(a.modern);
    let shown = Frame::new()
        .fill(theme::PANEL)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(theme::RADIUS_PANEL)
        .inner_margin(Margin {
            left: 16,
            right: 12,
            top: 9,
            bottom: 9,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(Label::new(widgets::strong(r.asker.name(), theme::SUBTITLE)).truncate());
                if r.times > 1 {
                    ui.label(dim(format!("{} requests", r.times)));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let asks: Vec<&str> = r.asks.iter().map(|a| a.label()).collect();
                    ui.label(
                        RichText::new(format!("{}  ·  {}", r.asker.kind(), asks.join(", ")))
                            .size(theme::CAPTION)
                            .color(theme::TEXT_DIM),
                    )
                    .on_hover_text(
                        "What it asks of Windows, as `powercfg /requests` heads them: \
                         System, Display, Away mode, Execution.",
                    );
                });
            });
            match &r.reason {
                Some(reason) => {
                    ui.add(Label::new(RichText::new(reason).color(theme::TEXT)).wrap());
                }
                None if r.asker.nameless() => {
                    ui.add(
                        Label::new(weak(
                            "It asks the old way, without a name and without a reason: Windows \
                             cannot say which driver it is. `powercfg /requests` lists it as \
                             Legacy Kernel Caller.",
                        ))
                        .wrap(),
                    );
                }
                None => {
                    ui.label(dim("It gives no reason."));
                }
            }
            for s in &r.sound {
                let names = sound_names(snap, &s.pids);
                ui.add(
                    Label::new(weak(format!(
                        "{} on {}: {}",
                        if s.recording {
                            "Recording"
                        } else {
                            "Sound running"
                        },
                        if s.endpoint.is_empty() {
                            "it"
                        } else {
                            &s.endpoint
                        },
                        names.join(", ")
                    )))
                    .wrap(),
                );
            }
            // Said where it is not what one would take the request for.
            if effect == Effect::NoSleep && !r.asks.contains(&Ask::System) {
                ui.add(
                    Label::new(dim(
                        "A request to run on. On a PC that sleeps the old way (S3), as this \
                         one, Windows holds sleep off for it as for a System request.",
                    ))
                    .wrap(),
                );
            }
            if effect == Effect::Neither {
                for ask in &r.asks {
                    ui.add(Label::new(dim(ask.meaning())).wrap());
                }
            }
            // Listed by what it does to sleep: that it asks for the screen
            // too is said here.
            if effect != Effect::ScreenOn && r.asks.contains(&Ask::Display) {
                ui.add(Label::new(dim("It keeps the screen on as well.")).wrap());
            }
            match &r.asker {
                Asker::Program { pid, .. } | Asker::Service { pid, .. } => {
                    let there = process_name(snap, *pid).is_some();
                    ui.horizontal(|ui| {
                        if there && widgets::link(ui, "Show the process").clicked() {
                            out.push(UiCmd::GoToPid(*pid));
                        }
                        ui.label(dim(format!("process {pid}")));
                    });
                }
                Asker::Driver { device, .. } if !device.is_empty() => {
                    ui.add(Label::new(dim(device)).truncate())
                        .on_hover_text("The device's instance path, as Device Manager has it.");
                }
                Asker::Driver { .. } => {}
            }
        });
    let rect = shown.response.rect;
    ui.painter().rect_filled(
        egui::Rect::from_min_size(rect.min + vec2(1.0, 6.0), vec2(3.0, rect.height() - 12.0)),
        1.5,
        bar(effect),
    );
    ui.add_space(6.0);
}

/// The requests of one effect under a heading; nothing when there are
/// none.
fn group(
    ui: &mut Ui,
    a: &Awake,
    effect: Effect,
    title: &str,
    about: &str,
    snap: &Snapshot,
    out: &mut Vec<UiCmd>,
) {
    let requests = a.with(effect);
    if requests.is_empty() {
        return;
    }
    ui.add_space(8.0);
    widgets::section(ui, &format!("{title} ({})", requests.len()));
    if !about.is_empty() {
        ui.add(Label::new(dim(about)).wrap());
    }
    ui.add_space(4.0);
    for r in requests {
        card(ui, r, a, snap, out);
    }
}

fn fact(ui: &mut Ui, key: &str, value: String) {
    ui.label(weak(key));
    ui.add(Label::new(value).wrap().selectable(true));
    ui.end_row();
}

/// What the power plan does without input.
fn plan(ui: &mut Ui, a: &Awake, out: &mut Vec<UiCmd>) {
    let Some(plan) = &a.plan else {
        return;
    };
    ui.add_space(10.0);
    widgets::section(ui, "Without input");
    ui.add(
        Label::new(dim(format!(
            "What the power plan in use ({}) does by itself{}.",
            plan.name,
            if plan.on_battery {
                ", on battery as now"
            } else {
                ""
            }
        )))
        .wrap(),
    );
    ui.add_space(2.0);
    let after = |secs: Option<u32>| match secs {
        Some(0) => "Never".to_string(),
        Some(secs) => format!("After {}", awake::span(secs)),
        None => "Not told".to_string(),
    };
    egui::Grid::new("awake-plan")
        .num_columns(2)
        .spacing([16.0, 4.0])
        .max_col_width(560.0)
        .show(ui, |ui| {
            fact(ui, "The screen turns off", after(plan.screen_off));
            if a.can_sleep || a.modern {
                fact(ui, "The PC sleeps", after(plan.sleep));
            } else {
                fact(
                    ui,
                    "The PC sleeps",
                    "This PC's firmware offers no sleep".to_string(),
                );
            }
            if a.can_hibernate {
                fact(ui, "It hibernates", after(plan.hibernate));
            } else {
                fact(ui, "It hibernates", "Hibernation is off".to_string());
            }
            fact(
                ui,
                "How it sleeps",
                if a.modern {
                    "The modern way: standby with the network on (S0)".to_string()
                } else if a.can_sleep {
                    "The old way: everything off but the memory (S3)".to_string()
                } else {
                    "Not at all".to_string()
                },
            );
        });
    ui.add_space(4.0);
    if ui.button("Open Windows' power settings").clicked() {
        out.push(UiCmd::OpenUrl("ms-settings:powersleep".into()));
    }
}

fn timer(ui: &mut Ui, t: &WakeTimer, a: &Awake) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(minute(t.due)).color(theme::TEXT));
        ui.label(weak(format!("in {}", between(a.at, t.due))));
        ui.label(RichText::new(t.asker.name()).color(theme::TEXT));
        if t.period_ms > 0 {
            ui.label(dim("and again after"));
        }
    });
    if let Some(reason) = &t.reason {
        ui.indent(("timer-why", t.due, t.asker.name()), |ui| {
            ui.add(Label::new(weak(reason)).wrap());
        });
    }
}

/// What may wake it: the timers set to, and the devices allowed to.
fn may_wake(ui: &mut Ui, a: &Awake) {
    ui.add_space(12.0);
    widgets::section(ui, "What may wake it");
    ui.add_space(2.0);
    let allowed = a.plan.as_ref().and_then(|p| p.wake_timers);
    match &a.timers {
        Some(timers) if timers.is_empty() => {
            ui.label(weak("No timer is set to wake it."));
        }
        Some(timers) => {
            ui.label(weak(format!(
                "{} set to wake it:",
                if timers.len() == 1 {
                    "1 timer is".to_string()
                } else {
                    format!("{} timers are", timers.len())
                }
            )));
            for t in timers {
                timer(ui, t, a);
            }
        }
        None => {
            ui.label(dim(
                "The timers set to wake it are told to administrators only.",
            ));
        }
    }
    if let Some(setting) = allowed {
        ui.add(
            Label::new(dim(match setting {
                0 => "The power plan does not allow wake timers: none of them wakes this PC."
                    .to_string(),
                2 => "The power plan allows only Windows' important wake timers, such as a \
                      restart for an update."
                    .to_string(),
                other => format!(
                    "Wake timers by the power plan: {}.",
                    awake::wake_timers_label(other).to_lowercase()
                ),
            }))
            .wrap(),
        );
    }
    ui.add_space(8.0);
    if a.armed.is_empty() {
        ui.label(weak("No device is allowed to wake it."));
    } else {
        ui.label(weak(format!(
            "{} allowed to wake it:",
            if a.armed.len() == 1 {
                "1 device is".to_string()
            } else {
                format!("{} devices are", a.armed.len())
            }
        )));
        ui.indent("awake-armed", |ui| {
            for name in &a.armed {
                ui.add(Label::new(RichText::new(name).color(theme::TEXT)).truncate());
            }
        });
        ui.add(
            Label::new(dim(
                "To change one: Device Manager, the device's Power Management tab, \"Allow \
                 this device to wake the computer\".",
            ))
            .wrap(),
        );
    }
}

/// What woke it the last times.
fn woke(ui: &mut Ui, view: &mut AwakeView, a: &Awake) {
    ui.add_space(12.0);
    widgets::section(ui, "What woke it before");
    ui.add_space(2.0);
    if let Some(e) = &a.wakes_unknown {
        ui.add(
            Label::new(RichText::new(format!("Not known: {e}.")).color(theme::ELEVATED_TEXT))
                .wrap(),
        );
        return;
    }
    if a.wakes.is_empty() {
        let since = a
            .log_from
            .map(|from| {
                format!(
                    " in the {} the System log reaches back",
                    between(from, a.at)
                )
            })
            .unwrap_or_default();
        ui.add(Label::new(weak(format!("No sleep is on record{since}."))).wrap());
        if a.modern {
            ui.add(
                Label::new(dim(
                    "Windows writes down what woke a PC from sleep of the old kind and from \
                     hibernation. For standby of the modern kind `powercfg /sleepstudy` tells \
                     each session.",
                ))
                .wrap(),
            );
        }
        return;
    }
    let shown = if view.show_wakes {
        a.wakes.len()
    } else {
        a.wakes.len().min(WAKES)
    };
    egui::Grid::new("awake-wakes")
        .num_columns(3)
        .spacing([18.0, 5.0])
        .max_col_width(520.0)
        .show(ui, |ui| {
            ui.label(dim("Woke"));
            ui.label(dim("After"));
            ui.label(dim("Woken by"));
            ui.end_row();
            for w in &a.wakes[..shown] {
                wake(ui, w);
            }
        });
    if a.wakes.len() > shown && ui.button(format!("All {}", a.wakes.len())).clicked() {
        view.show_wakes = true;
    }
}

fn wake(ui: &mut Ui, w: &Wake) {
    ui.label(RichText::new(minute(w.woke)).color(theme::TEXT));
    ui.label(weak(format!(
        "{} {}",
        between(w.slept, w.woke),
        if w.hibernated {
            "of hibernation"
        } else {
            "asleep"
        }
    )))
    .on_hover_text(format!("It went to sleep at {}.", minute(w.slept)));
    ui.add(Label::new(w.by.sentence()).wrap().selectable(true));
    ui.end_row();
}

pub fn show(ui: &mut Ui, view: &mut AwakeView, snap: &Snapshot, out: &mut Vec<UiCmd>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Sleep").font(theme::brand(theme::TITLE)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add_enabled(view.reading.is_none(), egui::Button::new("Read again"))
                .clicked()
            {
                view.start(ui.ctx(), true);
            }
            if let Some(a) = &view.read {
                ui.label(weak(format!(
                    "read at {}",
                    local_time(a.at).map_or_else(String::new, |t| t[11..].to_string())
                )));
            }
        });
    });
    ui.add(
        Label::new(weak(
            "Who keeps this PC awake and why, whether it would sleep by itself, what may wake \
             it and what woke it before: what powercfg tells in four commands. Nothing is \
             changed here.",
        ))
        .wrap(),
    );
    ui.add_space(10.0);
    let Some(a) = view.read.clone() else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(weak("Reading…"));
        });
        return;
    };
    let width = ui.available_width().min(900.0);
    ui.allocate_ui(vec2(width, 0.0), |ui| {
        ui.add(Label::new(RichText::new(a.verdict()).size(theme::SUBTITLE)).wrap());
        for note in &a.notes {
            ui.add_space(4.0);
            let admin = a.requests.is_none() && note.contains("administrator");
            ui.horizontal_wrapped(|ui| {
                if admin {
                    ui.label(widgets::icon(theme::icon::LOCK, 13.0).color(theme::ELEVATED_TEXT));
                }
                ui.add(Label::new(RichText::new(note).color(theme::ELEVATED_TEXT)).wrap());
            });
            if admin && ui.button(crate::platform::ELEVATE).clicked() {
                out.push(UiCmd::RelaunchElevated);
            }
        }
        group(
            ui,
            &a,
            Effect::NoSleep,
            "Holding sleep off",
            "While one of these asks, the PC does not go to sleep by itself. Sleep you choose \
             yourself (the power button, the Start menu, closing the lid) still happens.",
            snap,
            out,
        );
        group(
            ui,
            &a,
            Effect::AwayMode,
            "Turning sleep into away mode",
            "While one of these asks, what looks like sleep is not: the screen and the sound \
             go off and the PC runs on.",
            snap,
            out,
        );
        group(
            ui,
            &a,
            Effect::ScreenOn,
            "Keeping the screen on",
            "",
            snap,
            out,
        );
        let other = a.with(Effect::Neither);
        if !other.is_empty() {
            ui.add_space(8.0);
            let title = format!("Asking for something else ({})", other.len());
            let header = egui::CollapsingHeader::new(RichText::new(title).strong())
                .id_salt("awake-other")
                .open(Some(view.show_other))
                .show(ui, |ui| {
                    ui.add(Label::new(dim("None of these holds sleep off.")).wrap());
                    ui.add_space(4.0);
                    for r in other {
                        card(ui, r, &a, snap, out);
                    }
                });
            if header.header_response.clicked() {
                view.show_other = !view.show_other;
            }
        }
        plan(ui, &a, out);
        may_wake(ui, &a);
        woke(ui, view, &a);
        ui.add_space(12.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_to_the_minute_and_spans_in_words() {
        let hour = 36_000_000_000i64;
        assert_eq!(between(0, 3 * hour + hour / 2), "3 h 30 min");
        assert_eq!(between(0, 49 * hour), "2 d 1 h");
        // A clock set back between the two is no negative span.
        assert_eq!(between(hour, 0), "0 s");
        assert_eq!(minute(0), "");
        assert_eq!(minute(134_000_000_000_000_000).len(), 16);
    }
}
