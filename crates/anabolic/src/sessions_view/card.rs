// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! A session as a picture to share: its numbers, its pace over the
//! session and what its stutters were spent on, with the machine's parts
//! and nothing that says whose machine it is (no computer or user name,
//! no monitor, none of the other programs that ran). It is drawn off
//! screen (see `picture`), so it is the same picture whatever the
//! window's size, and shown before it is saved or copied.

use std::path::PathBuf;
use std::sync::Arc;

use anabolic_core::sessions;
use crossbeam_channel::{Receiver, bounded};
use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, FontId, Id, Layout, Modal, Painter, Pos2, Rect,
    RichText, Stroke, Ui, Vec2, pos2, vec2,
};

use super::{Report, ms, when};
use crate::{fmt, theme, widgets};

/// The card in points, and how many pixels each is drawn with: sharp on
/// any screen it is looked at on.
const SIZE: Vec2 = vec2(1200.0, 630.0);
const SCALE: f32 = 2.0;
const MARGIN: f32 = 48.0;
/// Where it comes from, for whoever sees the picture.
const HOME: &str = "github.com/RaptorTwentyOne/Anabolic";
/// Video memory kept out of the card's own counts from here, as in the
/// report.
const DID_NOT_FIT: u64 = 64 << 20;

/// One line of text, cut with an ellipsis where it would pass `width`.
fn line(
    p: &Painter,
    pos: Pos2,
    anchor: Align2,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    let galley = p.layout_job(job);
    let rect = anchor.anchor_size(pos, galley.size());
    p.galley(rect.min, galley, color);
    rect
}

/// A frame's length for the large numbers: "84 ms", "6.9 ms".
fn frame(v: f32) -> String {
    if v >= 10.0 {
        format!("{v:.0} ms")
    } else {
        format!("{v:.1} ms")
    }
}

/// The interval stutters keep: "every 5.5 s", by the minute for a slow one.
fn every(secs: f32) -> String {
    if secs < 100.0 {
        format!("every {secs:.1} s")
    } else {
        format!("every {}", sessions::span(secs))
    }
}

/// How often it stuttered, as the report says it.
fn how_often(s: &sessions::Session) -> String {
    let rate = s.per_minute();
    if s.stutter_count == 0 || rate <= 0.0 {
        String::new()
    } else if rate >= 0.95 {
        format!(", {rate:.1} a minute")
    } else {
        format!(", one every {}", sessions::span(60.0 / rate))
    }
}

/// The machine's parts in one line. Nothing in it names the machine or
/// whose it is.
fn machine(m: &sessions::Machine) -> String {
    let mut parts = Vec::new();
    if !m.cpu.is_empty() {
        parts.push(m.cpu.trim().to_string());
    }
    if !m.gpu.is_empty() {
        // The driver by the version its maker gives it, where there is one.
        let driver = m.gpu_driver.split(" (").next().unwrap_or_default().trim();
        parts.push(if driver.is_empty() {
            m.gpu.trim().to_string()
        } else {
            format!("{}, driver {driver}", m.gpu.trim())
        });
    }
    if m.memory > 0 {
        parts.push(format!("{} of memory", fmt::bytes(m.memory)));
    }
    if !m.os.is_empty() {
        parts.push(m.os.trim().to_string());
    }
    parts.join("  ·  ")
}

/// What the machine did meanwhile: a name, what is said of it, and
/// whether that is bad news.
fn facts(s: &sessions::Session) -> Vec<(&'static str, String, bool)> {
    let d = &s.during;
    let mut out = Vec::new();
    let with_heat = |busy: f32, heat: Option<f32>| {
        let mut text = format!("{busy:.0} % on average");
        if let Some(heat) = heat {
            text.push_str(&format!(", {heat:.0} °C at most"));
        }
        text
    };
    out.push(("Processor", with_heat(d.cpu_avg, d.cpu_temp_max), false));
    out.push(("Graphics card", with_heat(d.gpu_avg, d.gpu_temp_max), false));
    if d.vram_total > 0 {
        let short = d.spilled_peak >= DID_NOT_FIT;
        let mut text = format!(
            "{} of {} at most",
            fmt::bytes(d.vram_peak),
            fmt::bytes(d.vram_total)
        );
        if short {
            text.push_str(&format!(", {} did not fit", fmt::bytes(d.spilled_peak)));
        }
        out.push(("Video memory", text, short));
    }
    if s.sound.dropouts > 0 {
        out.push((
            "Sound",
            format!(
                "dropped out {}, {} at the longest",
                match s.sound.dropouts {
                    1 => "once".to_string(),
                    n => format!("{n} times"),
                },
                ms(s.sound.longest_ms)
            ),
            true,
        ));
    }
    let e = &d.energy;
    if let Some(watts) = e.watts() {
        let of = match (e.cpu_watts(), e.gpu_watts()) {
            (Some(_), Some(_)) => "CPU and GPU",
            (Some(_), None) => "CPU",
            _ => "GPU",
        };
        out.push((
            "Energy",
            format!(
                "{}, {watts:.0} W on average ({of})",
                sessions::energy(e.wh())
            ),
            false,
        ));
    }
    out
}

/// Draws the card: `ui` covers it from its top left corner.
fn paint(ui: &Ui, r: &Report) {
    let s = &r.session;
    let p = ui.painter();
    let (left, right) = (MARGIN, SIZE.x - MARGIN);
    let width = right - left;
    let plain = FontId::proportional;

    // Whose session, and when.
    line(
        p,
        pos2(left, 36.0),
        Align2::LEFT_TOP,
        &s.program,
        theme::semibold(32.0),
        theme::TEXT,
        width - 320.0,
    );
    let mut about = vec![
        when(s.began),
        format!("{} played", sessions::span(s.played)),
    ];
    if let Some(w) = &s.window {
        about.push(format!(
            "{} × {} at {} Hz{}",
            w.width,
            w.height,
            w.refresh_hz,
            if w.fullscreen { ", fullscreen" } else { "" }
        ));
    }
    if !s.api.is_empty() {
        about.push(s.api.clone());
    }
    line(
        p,
        pos2(left, 82.0),
        Align2::LEFT_TOP,
        &about.join("  ·  "),
        plain(15.0),
        theme::TEXT_WEAK,
        width - 320.0,
    );

    // Whose picture, and where that comes from.
    line(
        p,
        pos2(right, 40.0),
        Align2::RIGHT_TOP,
        "ANABOLIC",
        theme::brand(24.0),
        theme::ACCENT,
        300.0,
    );
    line(
        p,
        pos2(right, 84.0),
        Align2::RIGHT_TOP,
        HOME,
        plain(13.0),
        theme::TEXT_DIM,
        300.0,
    );

    // The numbers.
    let stutters = if s.stutter_count == 0 {
        theme::GOOD
    } else {
        theme::BAD
    };
    let numbers: [(String, String, Color32); 6] = [
        (
            format!("{:.0}", s.fps),
            "fps on average".into(),
            theme::TEXT,
        ),
        (
            format!("{:.0}", s.low1_fps()),
            "fps, 1 % low".into(),
            theme::TEXT,
        ),
        (
            format!("{:.0}", s.low01_fps()),
            "fps, 0.1 % low".into(),
            theme::TEXT,
        ),
        (
            s.stutter_count.to_string(),
            format!(
                "{}{}",
                if s.stutter_count == 1 {
                    "stutter"
                } else {
                    "stutters"
                },
                how_often(s)
            ),
            stutters,
        ),
        (frame(s.longest_ms), "longest frame".into(), theme::TEXT),
        (frame(s.median_ms), "usual frame".into(), theme::TEXT),
    ];
    let column = width / numbers.len() as f32;
    for (i, (value, caption, color)) in numbers.iter().enumerate() {
        let x = left + column * i as f32;
        line(
            p,
            pos2(x, 126.0),
            Align2::LEFT_TOP,
            value,
            theme::semibold(40.0),
            *color,
            column - 12.0,
        );
        line(
            p,
            pos2(x, 178.0),
            Align2::LEFT_TOP,
            caption,
            plain(14.0),
            theme::TEXT_WEAK,
            column - 12.0,
        );
    }

    // Its pace over the session.
    let graph = Rect::from_min_max(pos2(left, 216.0), pos2(right, 392.0));
    super::pace_graph(p, graph, s);
    if s.frames > 0 {
        line(
            p,
            graph.right_top() + vec2(-6.0, 12.0),
            Align2::RIGHT_TOP,
            if s.stutter_count == 0 {
                "frames a second over the session"
            } else {
                "frames a second over the session, a red mark at each stutter"
            },
            plain(theme::CAPTION),
            theme::TEXT_DIM,
            600.0,
        );
    }

    // What the stutters were spent on, and what the machine did meanwhile.
    let top = 416.0;
    let heading = |x: f32, text: &str| {
        line(
            p,
            pos2(x, top),
            Align2::LEFT_TOP,
            text,
            theme::semibold(14.0),
            theme::TEXT_WEAK,
            500.0,
        );
    };
    let split = left + 640.0;
    let row = |i: usize| top + 30.0 + 25.0 * i as f32;
    if s.frames == 0 {
        heading(left, "No frames were recorded");
    } else if s.stutter_count == 0 {
        line(
            p,
            pos2(left, top),
            Align2::LEFT_TOP,
            "No stutters",
            theme::semibold(22.0),
            theme::GOOD,
            600.0,
        );
        line(
            p,
            pos2(left, top + 36.0),
            Align2::LEFT_TOP,
            &format!(
                "{} frames, none of them late enough to be felt.",
                fmt::count(s.frames)
            ),
            plain(15.0),
            theme::TEXT_WEAK,
            600.0,
        );
    } else if !s.sampled {
        heading(left, "What the stutters were spent on");
        line(
            p,
            pos2(left, row(0)),
            Align2::LEFT_TOP,
            "The processors were not sampled, so that is not known.",
            plain(15.0),
            theme::TEXT_WEAK,
            600.0,
        );
    } else {
        heading(left, "What the stutters were spent on");
        let known = s.stutters.len() as u32;
        let told = r
            .groups
            .iter()
            // A cause of a few stutters among many says little.
            .filter(|g| g.count * 10 >= known || g.count >= 3)
            .take(4);
        for (i, group) in told.enumerate() {
            let y = row(i);
            line(
                p,
                pos2(left, y),
                Align2::LEFT_TOP,
                &format!("{} of {known}", group.count),
                theme::semibold(15.0),
                theme::BAD,
                96.0,
            );
            let beat = group
                .pattern
                .map_or(String::new(), |b| format!("  ·  {}", every(b.every_secs)));
            line(
                p,
                pos2(left + 100.0, y),
                Align2::LEFT_TOP,
                &format!("{}{beat}", group.title),
                plain(15.0),
                theme::TEXT,
                split - left - 124.0,
            );
        }
    }
    heading(split, "Meanwhile");
    for (i, (name, text, bad)) in facts(s).into_iter().enumerate() {
        let y = row(i);
        line(
            p,
            pos2(split, y),
            Align2::LEFT_TOP,
            name,
            plain(15.0),
            theme::TEXT_WEAK,
            120.0,
        );
        line(
            p,
            pos2(split + 124.0, y),
            Align2::LEFT_TOP,
            &text,
            plain(15.0),
            if bad { theme::BAD } else { theme::TEXT },
            right - split - 124.0,
        );
    }

    // The machine it ran on.
    p.hline(left..=right, 576.0, Stroke::new(1.0, theme::BORDER));
    line(
        p,
        pos2(left, 589.0),
        Align2::LEFT_TOP,
        &machine(&s.machine),
        plain(13.0),
        theme::TEXT_DIM,
        width,
    );
}

/// The picture of a session's card.
fn draw(r: &Report) -> ColorImage {
    crate::picture::draw(SIZE, SCALE, theme::PANEL, |ui| paint(ui, r))
}

/// A name for the picture's file: "Anabolic game.exe 2026-12-25 14.30.png".
fn file_name(r: &Report) -> String {
    let program: String = r
        .session
        .program
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    format!(
        "Anabolic {} {}.png",
        program.trim_end_matches(".exe"),
        when(r.session.began).replace(':', ".")
    )
}

/// What came of asking where to save: the file written, nothing when no
/// place was chosen, or why it could not be written.
type Saved = Result<Option<PathBuf>, String>;

/// Asks where to save the picture and writes it there, on a thread of its
/// own (the dialog runs its own message loop).
fn save_as(image: Arc<ColorImage>, name: String, ctx: egui::Context) -> Receiver<Saved> {
    let (tx, rx) = bounded(1);
    let owner = anabolic_core::instance::own_window().map(|h| h.0 as isize);
    let _ = std::thread::Builder::new()
        .name("card-save".into())
        .spawn(move || {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree,
            };
            use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
            use windows::Win32::UI::Shell::{
                FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FileSaveDialog, IFileSaveDialog,
                SIGDN_FILESYSPATH,
            };
            use windows::core::{HSTRING, w};
            let picked = unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                (|| -> windows::core::Result<String> {
                    let dialog: IFileSaveDialog =
                        CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
                    dialog.SetTitle(w!("Save the session's picture"))?;
                    dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                        pszName: w!("PNG picture"),
                        pszSpec: w!("*.png"),
                    }])?;
                    dialog.SetDefaultExtension(w!("png"))?;
                    dialog.SetFileName(&HSTRING::from(name))?;
                    dialog.SetOptions(
                        dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT,
                    )?;
                    dialog.Show(owner.map(|h| HWND(h as *mut _)))?;
                    let item = dialog.GetResult()?;
                    let path = item.GetDisplayName(SIGDN_FILESYSPATH)?;
                    let text = path.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(path.0.cast()));
                    Ok(text)
                })()
            };
            // Closing the dialog without a choice is an error to COM and
            // nothing to say here.
            let saved = match picked {
                Ok(path) if !path.is_empty() => write(&image, PathBuf::from(path)).map(Some),
                _ => Ok(None),
            };
            let _ = tx.send(saved);
            crate::repaint(&ctx);
        });
    rx
}

/// Writes the picture as a PNG file.
fn write(image: &ColorImage, path: PathBuf) -> Result<PathBuf, String> {
    let file = crate::picture::png(image)?;
    std::fs::write(&path, file).map_err(|e| e.to_string())?;
    Ok(path)
}

/// A session's card while its window is open.
pub struct Card {
    report: Arc<Report>,
    drawing: Option<Receiver<ColorImage>>,
    image: Option<Arc<ColorImage>>,
    texture: Option<egui::TextureHandle>,
    saving: Option<Receiver<Saved>>,
    /// What came of saving or copying, and whether it went well.
    said: Option<(bool, String)>,
}

impl Card {
    /// Starts drawing the card of a session, on a thread of its own.
    pub(super) fn open(report: Arc<Report>, ctx: &egui::Context) -> Self {
        let (tx, rx) = bounded(1);
        let (of, ctx) = (report.clone(), ctx.clone());
        let spawned = std::thread::Builder::new()
            .name("session-card".into())
            .spawn(move || {
                let _ = tx.send(draw(&of));
                crate::repaint(&ctx);
            });
        Self {
            report,
            drawing: spawned.is_ok().then_some(rx),
            image: None,
            texture: None,
            saving: None,
            said: spawned
                .is_err()
                .then(|| (false, "The picture could not be drawn.".to_string())),
        }
    }

    /// The session it is of.
    pub(super) fn of(&self) -> &str {
        &self.report.id
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.drawing
            && let Ok(image) = rx.try_recv()
        {
            // For trying it without a window to click in: the file is
            // written where the variable says.
            #[cfg(debug_assertions)]
            if let Some(path) = std::env::var_os("ANABOLIC_CARD_OUT") {
                let _ = write(&image, PathBuf::from(path));
            }
            self.image = Some(Arc::new(image));
            self.drawing = None;
        }
        if let Some(rx) = &self.saving
            && let Ok(saved) = rx.try_recv()
        {
            self.saving = None;
            self.said = match saved {
                Ok(Some(path)) => Some((true, format!("Saved as {}", path.display()))),
                Ok(None) => None,
                Err(e) => Some((false, format!("It could not be saved: {e}"))),
            };
        }
    }
}

/// The card's window: the picture, and saving or copying it. False once
/// it is closed.
pub(super) fn show(ctx: &egui::Context, card: &mut Card) -> bool {
    card.poll();
    let mut close = false;
    let response = Modal::new(Id::new("session-card")).show(ctx, |ui| {
        let width = (ctx.content_rect().width() - 96.0).clamp(420.0, 900.0);
        ui.set_width(width);
        ui.horizontal(|ui| {
            ui.label(widgets::strong(
                "This session as a picture",
                theme::SUBTITLE,
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button(widgets::icon(theme::icon::CLOSE, 12.0))
                    .on_hover_text("Close (Esc)")
                    .clicked()
                {
                    close = true;
                }
            });
        });
        ui.add_space(8.0);
        let shown = vec2(width, (width * SIZE.y / SIZE.x).round());
        match &card.image {
            Some(image) => {
                let texture = card.texture.get_or_insert_with(|| {
                    ctx.load_texture(
                        "session-card",
                        ColorImage::clone(image),
                        egui::TextureOptions::LINEAR,
                    )
                });
                let (rect, _) = ui.allocate_exact_size(shown, egui::Sense::hover());
                egui::Image::from_texture((texture.id(), shown)).paint_at(ui, rect);
                ui.painter().rect_stroke(
                    rect,
                    0.0,
                    Stroke::new(1.0, theme::BORDER_STRONG),
                    egui::StrokeKind::Outside,
                );
            }
            None => {
                let (rect, _) = ui.allocate_exact_size(shown, egui::Sense::hover());
                ui.painter().rect_filled(rect, 0.0, theme::PANEL);
                if card.drawing.is_some() {
                    ui.put(
                        Rect::from_center_size(rect.center(), vec2(24.0, 24.0)),
                        egui::Spinner::new(),
                    );
                }
            }
        }
        ui.add_space(8.0);
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "{:.0} × {:.0} pixels. The machine's parts are on it; its name and yours, \
                     the monitor and the other programs that ran are not.",
                    SIZE.x * SCALE,
                    SIZE.y * SCALE
                ))
                .size(theme::META)
                .color(theme::TEXT_WEAK),
            )
            .wrap(),
        );
        // Its line is there from the start: the buttons below do not move
        // under the pointer when one of them writes it.
        let (well, text) = match &card.said {
            Some((well, text)) => (*well, text.as_str()),
            None => (true, ""),
        };
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(RichText::new(text).color(if well {
                theme::GOOD
            } else {
                theme::BAD
            }))
            .wrap(),
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let ready = card.image.clone().filter(|_| card.saving.is_none());
            if ui
                .add_enabled(ready.is_some(), egui::Button::new("Save as…"))
                .on_hover_text("A PNG file, where you choose")
                .clicked()
                && let Some(image) = &ready
            {
                card.said = None;
                card.saving = Some(save_as(image.clone(), file_name(&card.report), ctx.clone()));
            }
            if ui
                .add_enabled(ready.is_some(), egui::Button::new("Copy the picture"))
                .on_hover_text("To paste into a chat or a post")
                .clicked()
                && let Some(image) = &ready
            {
                ctx.copy_image(ColorImage::clone(image));
                card.said = Some((true, "Copied: paste it where you want it.".into()));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        });
    });
    !(close || response.should_close())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anabolic_core::evidence::{DriverWork, Evidence, Place, ThreadWork};
    use anabolic_core::sessions::{
        During, Energy, Machine, Session, SessionStutter, Sound, Timeline, Window,
    };

    /// An evening of a made-up game: an hour and three quarters, with a
    /// hitch every few minutes.
    fn evening() -> Session {
        let slices = 105;
        let fps: Vec<f32> = (0..slices)
            .map(|i| 138.0 + 9.0 * ((i as f32) * 0.7).sin() - if i % 17 == 9 { 34.0 } else { 0.0 })
            .collect();
        let stutters: Vec<SessionStutter> = (0..23)
            .map(|i| SessionStutter {
                at: 150.0 + 262.0 * i as f32,
                frame_ms: 48.0 + (i % 5) as f32 * 9.0,
                typical_ms: 6.9,
                // Every third one a driver's, the others the game's own
                // work on a thread that does not present.
                evidence: Some(if i % 3 == 2 {
                    Evidence {
                        frame_ms: 48.0,
                        typical_ms: 6.9,
                        drivers: vec![DriverWork {
                            driver: "example.sys".into(),
                            ms: 32.0,
                            usual_ms: 0.5,
                            on_program_ms: 30.0,
                            longest_us: 9000.0,
                            ..Default::default()
                        }],
                        ..Default::default()
                    }
                } else {
                    Evidence {
                        frame_ms: 48.0,
                        typical_ms: 6.9,
                        own_ms: 45.0,
                        own_usual_ms: 5.0,
                        threads: vec![ThreadWork {
                            tid: 4242,
                            ms: 42.0,
                            usual_ms: 2.0,
                            places: vec![Place {
                                module: "game.exe".into(),
                                ms: 40.0,
                                kernel: false,
                            }],
                            ..Default::default()
                        }],
                        ..Default::default()
                    }
                }),
                ..Default::default()
            })
            .collect();
        Session {
            version: 1,
            program: "ExampleGame.exe".into(),
            began: 1_798_200_000,
            ended: 1_798_206_400,
            played: 6300.0,
            api: "Direct3D 12".into(),
            window: Some(Window {
                monitor: "Left out".into(),
                refresh_hz: 144,
                width: 2560,
                height: 1440,
                fullscreen: true,
            }),
            frames: 869_400,
            fps: 138.0,
            median_ms: 6.9,
            low1_ms: 10.4,
            low01_ms: 19.6,
            longest_ms: 84.0,
            timeline: Timeline {
                secs: 60,
                cpu: vec![31; slices],
                gpu: vec![96; slices],
                worst_ms: vec![12.0; slices],
                fps,
            },
            stutter_count: stutters.len() as u32,
            stutters,
            during: During {
                cpu_avg: 31.0,
                gpu_avg: 96.0,
                cpu_temp_max: Some(78.0),
                gpu_temp_max: Some(69.0),
                vram_peak: 11 << 30,
                vram_total: 16 << 30,
                energy: Energy {
                    cpu_wh: 168.0,
                    cpu_secs: 6300.0,
                    gpu_wh: 455.0,
                    gpu_secs: 6300.0,
                },
                ..Default::default()
            },
            machine: Machine {
                os: "Windows 11 Pro 25H2 (build 26200.1)".into(),
                cpu: "Example 16-Core Processor".into(),
                gpu: "Example Graphics 16 GB".into(),
                gpu_driver: "600.10 (32.0.15.6010)".into(),
                memory: 64 << 30,
            },
            sampled: true,
            sound: Sound {
                dropouts: 3,
                longest_ms: 41.0,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn the_card_says_the_session_and_not_whose_machine_it_is() {
        let report = Report::new("evening".into(), evening());
        assert_eq!(
            machine(&report.session.machine),
            "Example 16-Core Processor  ·  Example Graphics 16 GB, driver 600.10  ·  64.0 GB of \
             memory  ·  Windows 11 Pro 25H2 (build 26200.1)"
        );
        assert_eq!(how_often(&report.session), ", one every 5 min");
        assert_eq!(
            (frame(84.2), frame(6.94)),
            ("84 ms".into(), "6.9 ms".into())
        );
        assert_eq!(
            (every(5.47), every(262.0)),
            ("every 5.5 s".into(), "every 4 min".into())
        );
        let causes: Vec<(&str, u32)> = report
            .groups
            .iter()
            .map(|g| (g.title.as_str(), g.count))
            .collect();
        assert_eq!(
            causes,
            vec![
                ("Its own work on another thread (game.exe)", 16),
                ("Driver example.sys", 7)
            ]
        );
        let told: Vec<(&str, String, bool)> = facts(&report.session);
        assert_eq!(
            told,
            vec![
                (
                    "Processor",
                    "31 % on average, 78 °C at most".to_string(),
                    false
                ),
                (
                    "Graphics card",
                    "96 % on average, 69 °C at most".to_string(),
                    false
                ),
                (
                    "Video memory",
                    "11.0 GB of 16.0 GB at most".to_string(),
                    false
                ),
                (
                    "Sound",
                    "dropped out 3 times, 41.0 ms at the longest".to_string(),
                    true
                ),
                (
                    "Energy",
                    "623 Wh, 356 W on average (CPU and GPU)".to_string(),
                    false
                ),
            ]
        );
        assert_eq!(
            file_name(&report),
            format!(
                "Anabolic ExampleGame {}.png",
                when(1_798_200_000).replace(':', ".")
            )
        );
    }

    #[test]
    fn the_card_is_drawn_whole() {
        let report = Report::new("evening".into(), evening());
        let image = draw(&report);
        assert_eq!(image.size, [2400, 1260]);
        let count = |x0: usize, y0: usize, x1: usize, y1: usize, like: fn(Color32) -> bool| {
            (y0..y1)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter(|&(x, y)| like(image.pixels[y * 2400 + x]))
                .count()
        };
        // The name on the left in the text's colour, the brand on the
        // right in its own, the red marks of the stutters along the
        // graph's top, and the corners left as background.
        assert!(count(96, 72, 900, 150, |c| c == theme::TEXT) > 2000);
        assert!(count(1700, 80, 2304, 140, |c| c == theme::ACCENT) > 1500);
        assert!(count(96, 432, 2304, 460, |c| c == theme::BAD) > 200);
        assert_eq!(count(0, 0, 40, 40, |c| c != theme::PANEL), 0);
        assert_eq!(count(2360, 1220, 2400, 1260, |c| c != theme::PANEL), 0);
        // To look at it: ANABOLIC_CARD_OUT=<file.png> keeps the picture.
        if let Some(path) = std::env::var_os("ANABOLIC_CARD_OUT") {
            write(&image, PathBuf::from(path)).unwrap();
        }
    }
}
