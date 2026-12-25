// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The Stutters page's sessions: the recordings kept, each with its pace,
//! its stutters and what they were spent on, what the machine was doing
//! meanwhile, and how it differs from the same game's session before.
//! Files are read and deleted on threads of their own; the page draws what
//! has arrived.

use std::path::PathBuf;
use std::sync::Arc;

use anabolic_core::sessions::{self, Ended, Entry, Group, Live, Session, Started, Store, Summary};
use crossbeam_channel::Receiver;
use eframe::egui::{
    self, Align, Color32, Label, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, vec2,
};

use crate::proc_table::UiCmd;
use crate::{fmt, theme, widgets};

mod card;

/// Stutters listed before "show all" is asked for.
const STUTTERS_SHOWN: usize = 40;
/// The words beside the switch, here and in the settings.
pub const BY_ITSELF: &str = "Record games by themselves";
pub const BY_ITSELF_WHY: &str = "While a game is in front (a window that fills its screen, or a \
                                 program a rule calls a game), its session is recorded: its pace, \
                                 its stutters with what each was spent on, and how often its \
                                 sound dropped out. Nothing is counted \
                                 while it is not in front, and the session ends when the game \
                                 does. Meanwhile Windows samples what runs on each processor, \
                                 a thousand times a second, and Anabolic stands back: it gives \
                                 up its high priority. No game is opened or touched.";

/// A session read from its file, with what is said about it worked out
/// once.
pub struct Report {
    id: String,
    session: Session,
    summary: Summary,
    verdict: Vec<String>,
    groups: Vec<Group>,
    /// Each stutter's cause in a sentence, in the stutters' order.
    causes: Vec<String>,
}

impl Report {
    fn new(id: String, session: Session) -> Self {
        Self {
            id,
            summary: session.summary(),
            verdict: session.verdict(),
            groups: session.causes(),
            causes: session
                .stutters
                .iter()
                .map(|s| s.cause().sentence())
                .collect(),
            session,
        }
    }
}

#[derive(Default)]
pub struct SessionsView {
    /// The sessions kept, the newest first; None until read.
    list: Option<Arc<Vec<Entry>>>,
    reading: Option<Receiver<Vec<Entry>>>,
    /// Something changed on disk since the list was read.
    stale: bool,
    /// The session open, by id.
    open: Option<String>,
    report: Option<Result<Arc<Report>, String>>,
    loading: Option<(String, Receiver<Result<Report, String>>)>,
    /// The session to set the open one against; None is the one before.
    against: Option<String>,
    every_stutter: bool,
    /// Delete was pressed: asked once more.
    deleting: bool,
    /// A session just kept, to be told about once the list has it.
    kept: Option<String>,
    /// The open session's card, while its window is up.
    card: Option<card::Card>,
}

/// Seconds since 1970 as "2026-12-24 21:14".
fn when(unix: u64) -> String {
    let filetime = unix as i64 * 10_000_000 + 116_444_736_000_000_000;
    anabolic_core::sysinfo::local_time(filetime)
        .map(|t| t.chars().take(16).collect())
        .unwrap_or_default()
}

/// Seconds into a session as "4:07" or "1:02:45".
fn into(secs: f32) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn ms(v: f32) -> String {
    if v >= 100.0 {
        format!("{v:.0} ms")
    } else {
        format!("{v:.1} ms")
    }
}

fn fps(ms: f32) -> f32 {
    if ms > 0.0 { 1000.0 / ms } else { 0.0 }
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

/// The commonest cause of a session's stutters with how many had it:
/// "Its own work on another thread (game.exe), every 5.5 s (9 of 12)".
fn most(s: &Summary) -> String {
    let beat = s
        .every_secs
        .map_or(String::new(), |e| format!("every {e:.1} s"));
    match &s.cause {
        Some(cause) => format!(
            "{cause}{}{}",
            if beat.is_empty() {
                String::new()
            } else {
                format!(", {beat}")
            },
            if s.cause_stutters > 0 && s.cause_stutters < s.stutters {
                format!(" ({} of {})", s.cause_stutters, s.stutters)
            } else {
                String::new()
            }
        ),
        None => {
            let mut chars = beat.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

/// What a kept session comes to, in a line.
pub fn told(s: &Summary) -> String {
    let stutters = match s.stutters {
        0 => "No stutters.".to_string(),
        n => format!(
            "{n} {}{}.",
            if n == 1 { "stutter" } else { "stutters" },
            match &s.cause {
                Some(cause) => format!(
                    "{}: {}{}",
                    // Only what holds: the commonest cause may be a few.
                    if s.cause_stutters == 0 || s.cause_stutters >= n {
                        String::new()
                    } else if s.cause_stutters * 2 > n {
                        ", most of them".to_string()
                    } else {
                        format!(", {} of them", s.cause_stutters)
                    },
                    lower_first(cause),
                    s.every_secs
                        .map_or(String::new(), |e| format!(", every {e:.1} s"))
                ),
                None => String::new(),
            }
        ),
    };
    format!(
        "{} at {:.0} fps (1 % low {:.0}). {stutters}",
        sessions::span(s.played),
        s.fps,
        s.low1_fps()
    )
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

impl SessionsView {
    fn dir() -> Option<PathBuf> {
        crate::data_dir().map(|d| d.join("sessions"))
    }

    fn read(&mut self, ctx: &egui::Context) {
        let Some(dir) = Self::dir() else {
            self.list = Some(Arc::default());
            return;
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("sessions-list".into())
            .spawn(move || {
                let _ = tx.send(Store::new(dir).list());
                crate::repaint(&ctx);
            });
        if spawned.is_ok() {
            self.reading = Some(rx);
            self.stale = false;
        }
    }

    fn load(&mut self, id: &str, ctx: &egui::Context) {
        let Some(dir) = Self::dir() else {
            return;
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = ctx.clone();
        let wanted = id.to_string();
        let spawned = std::thread::Builder::new()
            .name("session-load".into())
            .spawn(move || {
                let read = Store::new(dir)
                    .load(&wanted)
                    .map(|session| Report::new(wanted, session));
                let _ = tx.send(read);
                crate::repaint(&ctx);
            });
        if spawned.is_ok() {
            self.loading = Some((id.to_string(), rx));
        }
    }

    fn delete(&mut self, id: String, ctx: &egui::Context) {
        let Some(dir) = Self::dir() else {
            return;
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("session-delete".into())
            .spawn(move || {
                let store = Store::new(dir);
                store.delete(&id);
                let _ = tx.send(store.list());
                crate::repaint(&ctx);
            });
        if spawned.is_ok() {
            self.reading = Some(rx);
        }
    }

    /// Opens a session (from a notification, or the one just kept).
    pub fn show_session(&mut self, id: String) {
        if self.open.as_deref() != Some(&id) {
            self.open = Some(id);
            self.report = None;
            self.loading = None;
            self.against = None;
            self.every_stutter = false;
            self.deleting = false;
        }
    }

    /// The list is read again when it is next shown: asked for as the
    /// list is opened, since a session may have been kept from outside
    /// since it was read (`anabolic-cli session`, or another Anabolic).
    pub fn read_again(&mut self) {
        self.stale = true;
    }

    /// A recording ended: the list has changed if it was kept.
    pub fn ended(&mut self, ended: &Ended) {
        if let Some(id) = &ended.kept {
            self.stale = true;
            self.kept = Some(id.clone());
        }
    }

    /// Takes in what the threads have read, with the page closed too.
    /// The session just kept, once the list has it.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Entry> {
        if let Some(rx) = &self.reading
            && let Ok(list) = rx.try_recv()
        {
            self.list = Some(Arc::new(list));
            self.reading = None;
        }
        if let Some((id, rx)) = &self.loading
            && let Ok(read) = rx.try_recv()
        {
            if self.open.as_deref() == Some(id) {
                self.report = Some(read.map(Arc::new));
            }
            self.loading = None;
        }
        // Read again only for someone: the page when it is shown (`show`
        // asks), or a session to tell about.
        if self.kept.is_some() && self.stale && self.reading.is_none() {
            self.read(ctx);
        }
        let id = self.kept.as_ref()?;
        if self.reading.is_some() || self.stale {
            return None;
        }
        let found = self
            .list
            .as_ref()
            .and_then(|l| l.iter().find(|e| &e.id == id).cloned());
        self.kept = None;
        found
    }
}

/// The recording under way, in a line, with the way to end it.
pub fn live_strip(ui: &mut Ui, live: &Live, out: &mut Vec<UiCmd>) {
    egui::Frame::new()
        .fill(theme::RAISED)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    widgets::icon(theme::icon::RECORD, 13.0).color(if live.paused {
                        theme::TEXT_WEAK
                    } else {
                        theme::BAD
                    }),
                );
                ui.label(widgets::strong(
                    format!("Recording {}", live.program),
                    theme::BODY,
                ));
                let mut parts = vec![sessions::span(live.secs)];
                if live.frames > 0 {
                    parts.push(format!("{:.0} fps", live.fps));
                    parts.push(format!("1 % low {:.0} fps", fps(live.low1_ms)));
                    parts.push(match live.stutters {
                        0 => "no stutters".to_string(),
                        1 => "1 stutter".to_string(),
                        n => format!("{n} stutters"),
                    });
                    match live.sound {
                        0 => {}
                        1 => parts.push("1 sound dropout".to_string()),
                        n => parts.push(format!("{n} sound dropouts")),
                    }
                } else {
                    parts.push("no frames yet".into());
                }
                ui.label(RichText::new(parts.join("  ·  ")).color(theme::TEXT_WEAK));
                if live.paused {
                    ui.label(
                        RichText::new("waiting: it is not in front").color(theme::ELEVATED_TEXT),
                    );
                }
                if let Some(why) = &live.unsampled {
                    ui.label(
                        RichText::new(format!("processors not sampled: {why}"))
                            .color(theme::ELEVATED_TEXT),
                    )
                    .on_hover_text(
                        "The pace and the stutters are recorded; what each stutter was spent on \
                         is not.",
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .button("Stop and keep")
                        .on_hover_text(match live.started {
                            Started::Game => {
                                "Ends the recording; this game is not recorded by itself again \
                                 until it is started anew"
                            }
                            Started::Asked => "Ends the recording and opens its session",
                        })
                        .clicked()
                    {
                        out.push(UiCmd::StopSession);
                    }
                });
            });
        });
}

/// The switch that makes Anabolic record every game.
fn by_itself(ui: &mut Ui, on: &mut bool, elevated: bool) {
    ui.add_enabled_ui(elevated, |ui| {
        ui.checkbox(on, BY_ITSELF).on_hover_text(BY_ITSELF_WHY);
    });
    if !elevated {
        ui.label(
            RichText::new("needs Anabolic running as administrator")
                .size(theme::META)
                .color(theme::TEXT_DIM),
        );
    }
}

pub fn show(
    ui: &mut Ui,
    view: &mut SessionsView,
    record: &mut bool,
    elevated: bool,
    out: &mut Vec<UiCmd>,
) {
    if (view.list.is_none() || view.stale) && view.reading.is_none() {
        view.read(ui.ctx());
    }
    if let Some(id) = view.open.clone() {
        let loaded = matches!(&view.report, Some(Ok(r)) if r.id == id);
        let failed = matches!(&view.report, Some(Err(_)));
        if !loaded && !failed && view.loading.is_none() {
            view.load(&id, ui.ctx());
        }
        report_page(ui, view, out);
        // The card belongs to the session that is open.
        if view
            .card
            .as_ref()
            .is_some_and(|c| view.open.as_deref() != Some(c.of()))
        {
            view.card = None;
        }
        if let Some(card) = &mut view.card
            && !card::show(ui.ctx(), card)
        {
            view.card = None;
        }
        return;
    }
    view.card = None;
    let Some(list) = view.list.clone() else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Reading the sessions…").color(theme::TEXT_WEAK));
        });
        return;
    };
    ui.horizontal(|ui| {
        caption(
            ui,
            if list.is_empty() {
                "A session is one program's frames from start to end, kept so that an evening \
                 that stuttered can be looked at afterwards and set against the ones before."
                    .to_string()
            } else {
                format!(
                    "{} kept, the newest first; the oldest go after {}. Click one to open it.",
                    match list.len() {
                        1 => "1 session".to_string(),
                        n => format!("{n} sessions"),
                    },
                    sessions::KEPT
                )
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            by_itself(ui, record, elevated);
        });
    });
    ui.add_space(6.0);
    if list.is_empty() {
        ui.add_space(10.0);
        ui.label(widgets::strong("No sessions yet", theme::SUBTITLE));
        ui.add_space(2.0);
        caption(
            ui,
            "To record one now, pick a program under Now and press Record a session; press Stop \
             when you have seen enough. To have every game recorded while you play, switch on \
             \"Record games by themselves\" above.",
        );
        return;
    }
    list_table(ui, view, &list);
}

/// The width left for a table's last column, which holds a sentence: as
/// wide as the page allows, so that it is cut where the window ends and
/// says so.
fn rest(ui: &Ui, columns: &[(&str, f32, Align)]) -> f32 {
    let others: f32 = columns[..columns.len() - 1].iter().map(|c| c.1).sum();
    let gaps = ui.spacing().item_spacing.x * columns.len() as f32;
    (ui.available_width().min(1400.0) - others - gaps).max(240.0)
}

fn list_table(ui: &mut Ui, view: &mut SessionsView, list: &[Entry]) {
    let mut columns: [(&str, f32, Align); 9] = [
        ("Program", 210.0, Align::Min),
        ("Began", 130.0, Align::Min),
        ("Played", 80.0, Align::Max),
        ("FPS", 60.0, Align::Max),
        ("1 % low", 70.0, Align::Max),
        ("0.1 % low", 76.0, Align::Max),
        ("Stutters", 70.0, Align::Max),
        ("A minute", 70.0, Align::Max),
        ("Most stutters", 0.0, Align::Min),
    ];
    columns[8].1 = rest(ui, &columns);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            widgets::header(ui, &columns);
            let w = |n: usize| columns[n].1;
            for (i, e) in list.iter().enumerate() {
                let s = &e.summary;
                let response = ui
                    .scope(|ui| {
                        widgets::row(ui, i, |ui| {
                            widgets::cell(ui, w(0), Align::Min, |ui| {
                                ui.add(Label::new(RichText::new(&s.program)).truncate());
                            });
                            widgets::text(
                                ui,
                                w(1),
                                Align::Min,
                                RichText::new(when(s.began)).color(theme::TEXT_WEAK),
                            );
                            widgets::text(ui, w(2), Align::Max, sessions::span(s.played));
                            widgets::text(ui, w(3), Align::Max, format!("{:.0}", s.fps));
                            widgets::text(ui, w(4), Align::Max, format!("{:.0}", s.low1_fps()));
                            widgets::text(ui, w(5), Align::Max, format!("{:.0}", s.low01_fps()));
                            widgets::text(
                                ui,
                                w(6),
                                Align::Max,
                                RichText::new(if s.stutters == 0 {
                                    String::new()
                                } else {
                                    s.stutters.to_string()
                                })
                                .color(theme::BAD),
                            );
                            widgets::text(
                                ui,
                                w(7),
                                Align::Max,
                                RichText::new(if s.stutters == 0 {
                                    String::new()
                                } else {
                                    format!("{:.1}", s.per_minute())
                                })
                                .color(theme::TEXT_WEAK),
                            );
                            let most = most(s);
                            widgets::cell(ui, w(8), Align::Min, |ui| {
                                ui.add(
                                    Label::new(RichText::new(&most).color(theme::TEXT_WEAK))
                                        .truncate(),
                                )
                                .on_hover_text(&most);
                            });
                        });
                    })
                    .response
                    .interact(Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if response.clicked() {
                    view.show_session(e.id.clone());
                }
            }
            ui.add_space(10.0);
        });
}

fn report_page(ui: &mut Ui, view: &mut SessionsView, out: &mut Vec<UiCmd>) {
    let mut close = false;
    let report = match &view.report {
        Some(Ok(r)) if view.open.as_deref() == Some(&r.id) => Some(r.clone()),
        _ => None,
    };
    ui.horizontal(|ui| {
        if ui
            .button(widgets::icon_text(ui, theme::icon::BACK, "Sessions"))
            .on_hover_text("Back to the list")
            .clicked()
        {
            close = true;
        }
        let Some(r) = &report else {
            return;
        };
        ui.add_space(6.0);
        ui.label(widgets::strong(&*r.session.program, theme::SUBTITLE));
        ui.label(
            RichText::new(format!(
                "{}  ·  {}{}",
                when(r.session.began),
                sessions::span(r.session.ended.saturating_sub(r.session.began) as f32),
                match r.session.started {
                    Started::Game => "  ·  recorded by itself",
                    Started::Asked => "",
                }
            ))
            .color(theme::TEXT_WEAK),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if view.deleting {
                if ui.button("Keep").clicked() {
                    view.deleting = false;
                }
                if ui
                    .add(egui::Button::new("Delete").fill(theme::BAD_FILL))
                    .clicked()
                {
                    view.deleting = false;
                    view.delete(r.id.clone(), ui.ctx());
                    close = true;
                }
                ui.label(RichText::new("Delete this session?").color(theme::TEXT_WEAK));
            } else {
                if ui
                    .button("Delete")
                    .on_hover_text("Removes this session's file")
                    .clicked()
                {
                    view.deleting = true;
                }
                if ui
                    .button("As a picture…")
                    .on_hover_text(
                        "The session on one card, to save or to paste: its numbers, its pace \
                         and what the stutters were spent on. Nothing on it says whose machine \
                         it is.",
                    )
                    .clicked()
                {
                    view.card = Some(card::Card::open(r.clone(), ui.ctx()));
                }
                if ui
                    .button("Copy the report")
                    .on_hover_text("The whole session as text, to paste where you ask for help")
                    .clicked()
                {
                    let earlier = before(view, r)
                        .map(|e| vec![e.summary.clone()])
                        .unwrap_or_default();
                    out.push(UiCmd::Copy(
                        r.session.text(&when(r.session.began), &earlier),
                    ));
                }
            }
        });
    });
    ui.add_space(6.0);
    if close {
        view.open = None;
        view.report = None;
        view.loading = None;
        view.deleting = false;
        return;
    }
    let Some(r) = report else {
        match &view.report {
            Some(Err(e)) => {
                ui.label(
                    RichText::new(format!("The session could not be read: {e}")).color(theme::BAD),
                );
            }
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Reading the session…").color(theme::TEXT_WEAK));
                });
            }
        }
        return;
    };
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            numbers(ui, &r);
            ui.add_space(8.0);
            verdict(ui, &r);
            ui.add_space(12.0);
            timeline(ui, &r);
            if r.session.stutter_count > 0 {
                ui.add_space(14.0);
                by_cause(ui, &r);
                ui.add_space(14.0);
                each_stutter(ui, view, &r);
            }
            ui.add_space(14.0);
            against(ui, view, &r);
            ui.add_space(14.0);
            during(ui, &r);
            for note in &r.session.notes {
                ui.add_space(8.0);
                caption(ui, note.as_str());
            }
            ui.add_space(12.0);
        });
}

/// The same program's sessions before this one, the latest first.
fn earlier<'a>(view: &'a SessionsView, r: &Report) -> Vec<&'a Entry> {
    view.list
        .iter()
        .flat_map(|l| l.iter())
        .filter(|e| {
            e.id != r.id
                && e.summary.began < r.session.began
                && e.summary.program.eq_ignore_ascii_case(&r.session.program)
        })
        .collect()
}

/// The session this one is set against: the one chosen, else the one before.
fn before<'a>(view: &'a SessionsView, r: &Report) -> Option<&'a Entry> {
    let earlier = earlier(view, r);
    view.against
        .as_ref()
        .and_then(|id| earlier.iter().find(|e| &e.id == id).copied())
        .or(earlier.first().copied())
}

fn numbers(ui: &mut Ui, r: &Report) {
    let s = &r.session;
    let big = |text: String| widgets::strong(text, theme::SUBTITLE);
    ui.horizontal(|ui| {
        widgets::stat(ui, 110.0, "Average", big(format!("{:.0} fps", s.fps)));
        widgets::stat(
            ui,
            110.0,
            "1 % low",
            big(format!("{:.0} fps", s.low1_fps())),
        );
        widgets::stat(
            ui,
            110.0,
            "0.1 % low",
            big(format!("{:.0} fps", s.low01_fps())),
        );
        widgets::stat(
            ui,
            110.0,
            "Stutters",
            big(s.stutter_count.to_string()).color(if s.stutter_count == 0 {
                theme::GOOD
            } else {
                theme::BAD
            }),
        );
        widgets::stat(ui, 110.0, "A minute", big(format!("{:.1}", s.per_minute())));
        widgets::stat(ui, 120.0, "Longest frame", big(ms(s.longest_ms)));
        widgets::stat(ui, 120.0, "Usual frame", big(ms(s.median_ms)));
        widgets::stat(ui, 120.0, "Played", big(sessions::span(s.played)));
    })
    .response
    .interact(Sense::hover())
    .on_hover_text(
        "1 % low: the frame rate 99 % of the frames kept above; 0.1 % low: 99.9 % of them. \
         Counted over the whole session, pauses left out.",
    );
}

/// What most stutters had in common, in sentences.
fn verdict(ui: &mut Ui, r: &Report) {
    // The first two lines are the numbers above.
    let said: Vec<&String> = r.verdict.iter().skip(2).collect();
    if r.session.frames == 0 {
        caption(ui, "No frames were recorded.");
    } else if r.session.stutter_count == 0 {
        ui.label(RichText::new("No stutters.").color(theme::GOOD));
    }
    for line in said {
        ui.add(Label::new(RichText::new(line).size(theme::BODY)).wrap());
    }
}

/// The session over time: its frame rate with every stutter marked, and
/// how busy the processors and the graphics card were.
fn timeline(ui: &mut Ui, r: &Report) {
    let s = &r.session;
    let t = &s.timeline;
    let n = t.fps.len();
    if n == 0 || t.secs == 0 {
        return;
    }
    let total = n as f32 * t.secs as f32;
    widgets::section(ui, "Over the session");
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let words = |ui: &mut Ui, text: &str, color: Color32| {
            ui.label(RichText::new(text).size(theme::META).color(color));
        };
        words(
            ui,
            "Frames a second, with a red mark at each stutter. Below, how busy the",
            theme::TEXT_WEAK,
        );
        words(ui, "processors", theme::CPU);
        words(ui, "and the", theme::TEXT_WEAK);
        words(ui, "graphics card", theme::GPU);
        words(ui, "were.", theme::TEXT_WEAK);
    });
    let width = ui.available_width().min(1400.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, 196.0), Sense::hover());
    let pace = Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.top() + 136.0));
    let load = Rect::from_min_max(Pos2::new(rect.left(), pace.bottom() + 6.0), rect.max);
    let painter = ui.painter_at(rect);
    let x = |secs: f32| rect.left() + secs / total * rect.width();
    let at = |i: usize| x((i as f32 + 0.5) * t.secs as f32);
    let grid = Stroke::new(1.0, theme::GRID);
    pace_graph(&painter, pace, s);
    painter.rect_filled(load, 2.0, theme::BG);
    painter.hline(load.x_range(), load.center().y, grid);

    let percent = |values: &[u8], color: Color32| {
        if values.len() < 2 {
            return;
        }
        let points: Vec<Pos2> = values
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                Pos2::new(
                    at(i),
                    load.bottom() - f32::from(v.min(100)) / 100.0 * (load.height() - 2.0) - 1.0,
                )
            })
            .collect();
        painter.add(egui::Shape::line(points, Stroke::new(1.25, color)));
    };
    percent(&t.cpu, theme::CPU);
    percent(&t.gpu, theme::GPU);

    painter.text(
        load.left_top() + vec2(6.0, 3.0),
        egui::Align2::LEFT_TOP,
        "100 %",
        egui::FontId::proportional(theme::CAPTION),
        theme::TEXT_DIM,
    );
    painter.rect_stroke(
        load,
        2.0,
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );

    if let Some(pointer) = response.hover_pos() {
        let i = (((pointer.x - rect.left()) / rect.width() * n as f32) as usize).min(n - 1);
        painter.vline(
            at(i),
            rect.y_range(),
            Stroke::new(1.0, theme::BORDER_STRONG),
        );
        let from = i as f32 * t.secs as f32;
        let stutters = s
            .stutters
            .iter()
            .filter(|st| st.at >= from && st.at < from + t.secs as f32)
            .count();
        let mut text = if t.fps[i] > 0.0 {
            format!(
                "{}  ·  {:.0} fps  ·  longest frame {}",
                into(from),
                t.fps[i],
                ms(t.worst_ms.get(i).copied().unwrap_or(0.0))
            )
        } else {
            format!("{}  ·  nothing drawn", into(from))
        };
        if stutters > 0 {
            text += &format!(
                "  ·  {stutters} {}",
                if stutters == 1 { "stutter" } else { "stutters" }
            );
        }
        if let (Some(cpu), Some(gpu)) = (t.cpu.get(i), t.gpu.get(i)) {
            text += &format!("\nProcessors {cpu} %  ·  graphics card {gpu} %");
        }
        response.on_hover_text_at_pointer(text);
    }
}

/// A session's frame rate over its length in `pace`, with a red mark at
/// each stutter: the report's graph, and the card's.
fn pace_graph(painter: &egui::Painter, pace: Rect, s: &Session) {
    let t = &s.timeline;
    let n = t.fps.len();
    painter.rect_filled(pace, 2.0, theme::BG);
    if n == 0 || t.secs == 0 {
        return;
    }
    let total = n as f32 * t.secs as f32;
    let x = |secs: f32| pace.left() + secs / total * pace.width();
    let at = |i: usize| x((i as f32 + 0.5) * t.secs as f32);
    let grid = Stroke::new(1.0, theme::GRID);
    for i in 1..4 {
        painter.hline(
            pace.x_range(),
            pace.top() + pace.height() * i as f32 / 4.0,
            grid,
        );
    }

    // The pace, in runs: where nothing was drawn (the game not in front)
    // the line breaks.
    let top =
        crate::graph::nice_ceiling(t.fps.iter().copied().fold(0.0, f32::max) * 1.08).max(10.0);
    let y = |v: f32| pace.bottom() - (v / top).min(1.0) * (pace.height() - 12.0);
    let line = Stroke::new(1.5, theme::TEXT);
    let fill = theme::TEXT.gamma_multiply(0.10);
    let mut run: Vec<Pos2> = Vec::new();
    let flush = |run: &mut Vec<Pos2>| {
        match run.len() {
            0 => {}
            1 => {
                painter.vline(run[0].x, run[0].y..=pace.bottom(), line);
            }
            _ => {
                painter.add(crate::graph::area_mesh(run, pace.bottom(), fill));
                painter.add(egui::Shape::line(run.clone(), line));
            }
        }
        run.clear();
    };
    // A run reaches from its first slice's start to its last one's end.
    let edge = |i: usize| x(i as f32 * t.secs as f32);
    for (i, &v) in t.fps.iter().enumerate() {
        if v > 0.0 {
            if run.is_empty() {
                run.push(Pos2::new(edge(i), y(v)));
            }
            run.push(Pos2::new(at(i), y(v)));
            if t.fps.get(i + 1).is_none_or(|&next| next <= 0.0) {
                run.push(Pos2::new(edge(i + 1), y(v)));
            }
        } else {
            flush(&mut run);
        }
    }
    flush(&mut run);
    for st in &s.stutters {
        let sx = x(st.at.clamp(0.0, total));
        painter.vline(
            sx,
            pace.top()..=pace.top() + 9.0,
            Stroke::new(1.5, theme::BAD),
        );
    }

    let small = egui::FontId::proportional(theme::CAPTION);
    painter.text(
        pace.left_top() + vec2(6.0, 12.0),
        egui::Align2::LEFT_TOP,
        format!("{top:.0} fps"),
        small.clone(),
        theme::TEXT_DIM,
    );
    painter.text(
        pace.left_bottom() + vec2(6.0, -3.0),
        egui::Align2::LEFT_BOTTOM,
        "0:00",
        small.clone(),
        theme::TEXT_DIM,
    );
    painter.text(
        pace.right_bottom() + vec2(-6.0, -3.0),
        egui::Align2::RIGHT_BOTTOM,
        into(total),
        small,
        theme::TEXT_DIM,
    );
    painter.rect_stroke(
        pace,
        2.0,
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );
}

fn by_cause(ui: &mut Ui, r: &Report) {
    widgets::section(ui, "Stutters by what they were spent on");
    if !r.session.sampled {
        caption(
            ui,
            "The processors were not sampled during this session, so the stutters are counted \
             but not explained.",
        );
        return;
    }
    let mut columns: [(&str, f32, Align); 5] = [
        ("Stutters", 70.0, Align::Max),
        ("Spent on", 330.0, Align::Min),
        ("Late by", 80.0, Align::Max),
        ("Beat", 90.0, Align::Max),
        ("For instance", 0.0, Align::Min),
    ];
    columns[4].1 = rest(ui, &columns);
    widgets::header(ui, &columns);
    for (i, g) in r.groups.iter().enumerate() {
        let sentence = g.example.sentence();
        widgets::row(ui, i, |ui| {
            widgets::text(ui, columns[0].1, Align::Max, g.count.to_string());
            widgets::cell(ui, columns[1].1, Align::Min, |ui| {
                ui.add(Label::new(RichText::new(&g.title)).truncate())
                    .on_hover_text(&g.title);
            });
            widgets::text(
                ui,
                columns[2].1,
                Align::Max,
                RichText::new(ms(g.late_ms)).color(theme::BAD),
            );
            widgets::text(
                ui,
                columns[3].1,
                Align::Max,
                RichText::new(
                    g.pattern
                        .map_or(String::new(), |p| format!("every {:.1} s", p.every_secs)),
                )
                .color(theme::ELEVATED_TEXT),
            );
            widgets::cell(ui, columns[4].1, Align::Min, |ui| {
                ui.add(Label::new(RichText::new(&sentence).color(theme::TEXT_WEAK)).truncate())
                    .on_hover_text(&sentence);
            });
        });
    }
    if r.groups.iter().any(|g| g.pattern.is_some()) {
        ui.add_space(2.0);
        caption(
            ui,
            "A beat means they came at equal intervals: something that runs on a timer.",
        );
    }
}

fn each_stutter(ui: &mut Ui, view: &mut SessionsView, r: &Report) {
    let s = &r.session;
    ui.horizontal(|ui| {
        widgets::section(ui, "Each stutter");
        let kept = s.stutters.len();
        if kept > STUTTERS_SHOWN {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if view.every_stutter {
                    format!("Show the first {STUTTERS_SHOWN}")
                } else {
                    format!("Show all {kept}")
                };
                if ui.button(label).clicked() {
                    view.every_stutter = !view.every_stutter;
                }
            });
        }
    });
    if s.stutter_count as usize > s.stutters.len() {
        caption(
            ui,
            format!(
                "{} in all; the first {} were looked at one by one.",
                s.stutter_count,
                s.stutters.len()
            ),
        );
    }
    let mut columns: [(&str, f32, Align); 5] = [
        ("Into it", 70.0, Align::Max),
        ("At", 80.0, Align::Min),
        ("Frame", 70.0, Align::Max),
        ("Usual", 70.0, Align::Max),
        ("Spent on", 0.0, Align::Min),
    ];
    columns[4].1 = rest(ui, &columns);
    widgets::header(ui, &columns);
    let shown = if view.every_stutter {
        s.stutters.len()
    } else {
        s.stutters.len().min(STUTTERS_SHOWN)
    };
    for (i, st) in s.stutters.iter().take(shown).enumerate() {
        let mut why = r.causes.get(i).cloned().unwrap_or_default();
        if !st.started.is_empty() {
            why += &format!("  ·  started then: {}", st.started.join(", "));
        }
        let clock = std::time::UNIX_EPOCH
            + std::time::Duration::from_secs_f64(s.began as f64 + f64::from(st.at));
        widgets::row(ui, i, |ui| {
            widgets::text(ui, columns[0].1, Align::Max, into(st.at));
            widgets::text(
                ui,
                columns[1].1,
                Align::Min,
                RichText::new(fmt::clock(clock, false)).color(theme::TEXT_WEAK),
            );
            widgets::text(
                ui,
                columns[2].1,
                Align::Max,
                RichText::new(ms(st.frame_ms)).color(theme::BAD),
            );
            widgets::text(
                ui,
                columns[3].1,
                Align::Max,
                RichText::new(ms(st.typical_ms)).color(theme::TEXT_WEAK),
            );
            widgets::cell(ui, columns[4].1, Align::Min, |ui| {
                ui.add(Label::new(RichText::new(&why).color(theme::TEXT_WEAK)).truncate())
                    .on_hover_text(&why);
            });
        });
    }
}

/// How this session differs from one of the same program before it.
fn against(ui: &mut Ui, view: &mut SessionsView, r: &Report) {
    widgets::section(ui, "Against an earlier session");
    let earlier = earlier(view, r);
    let Some(chosen) = before(view, r) else {
        caption(
            ui,
            format!(
                "This is the first session of {} kept. The next one is set against it: the \
                 frame rate, the stutters, and what changed on the machine in between (the \
                 graphics driver, Windows).",
                r.session.program
            ),
        );
        return;
    };
    let label = |e: &Entry| {
        format!(
            "{}  ·  {:.0} fps  ·  {:.1} stutters a minute",
            when(e.summary.began),
            e.summary.fps,
            e.summary.per_minute()
        )
    };
    let mut pick = None;
    ui.horizontal(|ui| {
        caption(ui, "Set against");
        egui::ComboBox::from_id_salt("session-against")
            .selected_text(label(chosen))
            .width(330.0)
            .show_ui(ui, |ui| {
                for e in &earlier {
                    if ui.selectable_label(e.id == chosen.id, label(e)).clicked() {
                        pick = Some(e.id.clone());
                    }
                }
            });
    });
    ui.add_space(2.0);
    for line in sessions::compare(&r.summary, &chosen.summary) {
        // What changed on the machine is the likeliest reason: it stands out.
        let color = if line.contains(" changed: ") {
            theme::ELEVATED_TEXT
        } else {
            theme::TEXT
        };
        ui.add(Label::new(RichText::new(line).color(color)).wrap());
    }
    if let Some(id) = pick {
        view.against = Some(id);
    }
}

fn during(ui: &mut Ui, r: &Report) {
    let s = &r.session;
    let d = &s.during;
    let fact = |ui: &mut Ui, key: &str, value: String| {
        ui.label(RichText::new(key).color(theme::TEXT_WEAK));
        ui.add(Label::new(value).wrap().selectable(true));
        ui.end_row();
    };
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            widgets::section(ui, "During the session");
            ui.add_space(2.0);
            egui::Grid::new("session-during")
                .num_columns(2)
                .spacing([16.0, 4.0])
                .max_col_width(430.0)
                .show(ui, |ui| {
                    fact(
                        ui,
                        "Processors",
                        format!(
                            "{:.0} % busy on average, {:.0} % at most; the program itself {:.0} %",
                            d.cpu_avg, d.cpu_max, d.own_cpu_avg
                        ),
                    );
                    fact(
                        ui,
                        "Graphics card",
                        format!(
                            "{:.0} % busy on average, {:.0} % at most{}",
                            d.gpu_avg,
                            d.gpu_max,
                            d.gpu_temp_max
                                .map_or(String::new(), |t| format!("; {t:.0} °C at most"))
                        ),
                    );
                    if d.vram_total > 0 {
                        fact(
                            ui,
                            "Video memory",
                            format!(
                                "{} of {} at most{}",
                                fmt::bytes(d.vram_peak),
                                fmt::bytes(d.vram_total),
                                if d.spilled_peak >= 64 << 20 {
                                    format!(
                                        "; {} of the program's was kept in system memory",
                                        fmt::bytes(d.spilled_peak)
                                    )
                                } else {
                                    String::new()
                                }
                            ),
                        );
                    }
                    if d.memory_total > 0 {
                        fact(
                            ui,
                            "Memory",
                            format!(
                                "{} of {} at most; the program {}",
                                fmt::bytes(d.memory_peak),
                                fmt::bytes(d.memory_total),
                                fmt::bytes(d.own_memory_peak)
                            ),
                        );
                    }
                    if let Some(t) = d.cpu_temp_max {
                        fact(ui, "Processor heat", format!("{t:.0} °C at most"));
                    }
                    if let Some(energy) = d.energy.sentence() {
                        fact(ui, "Energy", energy);
                    }
                    if !d.background.is_empty() {
                        fact(
                            ui,
                            "Other programs",
                            d.background
                                .iter()
                                .map(|b| format!("{} {:.1} %", b.name, b.cpu))
                                .collect::<Vec<_>>()
                                .join(", "),
                        );
                    }
                    if !d.drivers.is_empty() {
                        fact(
                            ui,
                            "Longest DPC or interrupt",
                            d.drivers
                                .iter()
                                .map(|x| format!("{} {:.0} µs", x.driver, x.highest_us))
                                .collect::<Vec<_>>()
                                .join(", "),
                        );
                    }
                    if s.lost_events > 0 {
                        fact(
                            ui,
                            "Events lost",
                            format!(
                                "{}: the traces could not keep up at times",
                                fmt::count(u64::from(s.lost_events))
                            ),
                        );
                    }
                });
        });
        ui.add_space(28.0);
        ui.vertical(|ui| {
            widgets::section(ui, "The machine");
            ui.add_space(2.0);
            let m = &s.machine;
            egui::Grid::new("session-machine")
                .num_columns(2)
                .spacing([16.0, 4.0])
                .max_col_width(430.0)
                .show(ui, |ui| {
                    if !m.os.is_empty() {
                        fact(ui, "Windows", m.os.clone());
                    }
                    if !m.cpu.is_empty() {
                        fact(ui, "Processor", m.cpu.clone());
                    }
                    if m.memory > 0 {
                        fact(ui, "Memory", fmt::bytes(m.memory));
                    }
                    if !m.gpu.is_empty() {
                        fact(ui, "Graphics card", m.gpu.clone());
                    }
                    if !m.gpu_driver.is_empty() {
                        fact(ui, "Its driver", m.gpu_driver.clone());
                    }
                    if let Some(w) = &s.window {
                        fact(
                            ui,
                            "Drawn at",
                            format!(
                                "{} x {} at {} Hz, {}{}",
                                w.width,
                                w.height,
                                w.refresh_hz,
                                if w.fullscreen {
                                    "full screen"
                                } else {
                                    "in a window"
                                },
                                if s.api.is_empty() {
                                    String::new()
                                } else {
                                    format!(", {}", s.api)
                                }
                            ),
                        );
                    }
                });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_into_a_session_read_as_a_clock_does() {
        assert_eq!(into(0.4), "0:00");
        assert_eq!(into(247.9), "4:07");
        assert_eq!(into(3765.0), "1:02:45");
    }

    #[test]
    fn a_kept_session_is_told_in_a_line() {
        let mut s = Summary {
            played: 2520.0,
            fps: 143.2,
            low1_ms: 10.3,
            stutters: 14,
            cause: Some("Its own work on another thread (game.exe)".into()),
            cause_stutters: 9,
            every_secs: Some(5.47),
            ..Default::default()
        };
        assert_eq!(
            told(&s),
            "42 min at 143 fps (1 % low 97). 14 stutters, most of them: its own work on another \
             thread (game.exe), every 5.5 s."
        );
        assert_eq!(
            most(&s),
            "Its own work on another thread (game.exe), every 5.5 s (9 of 14)"
        );
        // A cause few of them share is not most of them.
        s.cause_stutters = 3;
        s.every_secs = None;
        assert_eq!(
            told(&s),
            "42 min at 143 fps (1 % low 97). 14 stutters, 3 of them: its own work on another \
             thread (game.exe)."
        );
        // Not sampled: only the beat of them all is known.
        s.cause = None;
        s.cause_stutters = 0;
        s.every_secs = Some(2.5);
        assert_eq!(most(&s), "Every 2.5 s");
        assert_eq!(told(&s), "42 min at 143 fps (1 % low 97). 14 stutters.");
        s.stutters = 0;
        s.cause = None;
        s.every_secs = None;
        assert_eq!(told(&s), "42 min at 143 fps (1 % low 97). No stutters.");
    }
}
