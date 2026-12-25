// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The window itself: the notification area, where the window opens,
//! staying on top, the Find window and the questions asked before acting.

use super::*;

/// How long a hidden window waits for its notification area icon before
/// it shows itself.
const ICON_WAIT: Duration = Duration::from_secs(60);

/// The window is on screen (not hidden, minimized or not).
#[cfg(windows)]
pub(super) fn on_screen(frame: &eframe::Frame) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    match frame.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => unsafe {
            windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(HWND(h.hwnd.get() as *mut _))
        }
        .as_bool(),
        _ => true,
    }
}

/// The window's handle, which owns the questions Windows asks for it.
#[cfg(windows)]
pub(super) fn handle(frame: &eframe::Frame) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

#[cfg(not(windows))]
pub(super) fn handle(_frame: &eframe::Frame) -> isize {
    0
}

/// What a search found, in a line.
fn find_summary(report: &FindReport) -> String {
    let took = fmt::millis(report.took);
    match &report.users {
        Some(users) if users.is_empty() => format!(
            "Windows names no program that has “{}” open or loaded  ·  {took}",
            report.query
        ),
        Some(users) => {
            let (programs, they) = if users.len() == 1 {
                ("1 program has".to_string(), "it was")
            } else {
                (format!("{} programs have", users.len()), "they were")
            };
            let left = match report.skipped.len() {
                0 => String::new(),
                n => format!("  ·  {n} left alone"),
            };
            format!(
                "{programs} “{}” open or loaded, Windows says: only {they} looked into  ·  {} named handles read  ·  {took}{left}",
                report.query,
                fmt::count(report.handles as u64),
            )
        }
        None => format!(
            "{} matches for “{}”  ·  {} processes, {} named handles searched  ·  {took}  ·  {} skipped",
            report.matches.len(),
            report.query,
            report.processes,
            fmt::count(report.handles as u64),
            report.skipped.len()
        ),
    }
}

impl App {
    /// The notification area icon: there while it is wanted, its clicks,
    /// its tooltip, and what a closed window should not keep running.
    pub(super) fn tray_logic(&mut self, ctx: &egui::Context) {
        // Notifications come from the icon: there while an exit is awaited,
        // and for a moment after one is told.
        let want =
            self.settings.close_to_tray || self.start_in_tray || self.exit_watch.needs_icon();
        if !want {
            self.tray_failed = false;
            if !self.hidden {
                self.tray = None;
                self.icon_away = None;
            }
        } else if self.tray.is_none() && !self.tray_failed {
            self.tray = crate::tray::Tray::start(ctx.clone());
            self.tray_failed = self.tray.is_none();
        }
        // The icon can come after Anabolic does: started as Windows signs
        // in, Anabolic may be there before Explorer has a taskbar. A hidden
        // window waits a while for it; past that, or with no icon at all,
        // nothing could bring the window back, so it shows.
        let present = self.tray.as_ref().is_some_and(|t| t.present());
        let away = if present {
            self.icon_away = None;
            false
        } else {
            self.tray.is_none()
                || self.icon_away.get_or_insert_with(Instant::now).elapsed() >= ICON_WAIT
        };
        if self.hidden && away {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            self.hidden = false;
        }
        let Some(tray) = &self.tray else {
            return;
        };
        let events: Vec<crate::tray::TrayEvent> = tray.events().collect();
        // The memory alert starting while nobody looks at the window.
        let alert = self.alert.as_ref().map(|a| {
            let who = match &a.app {
                Some((name, bytes, count)) if *count > 1 => {
                    format!("{name} uses {} in {count} processes.", fmt::bytes(*bytes))
                }
                Some((name, bytes, _)) => format!("{name} uses {}.", fmt::bytes(*bytes)),
                None => "Open Anabolic to see who uses it.".into(),
            };
            (format!("{} at {:.0} %", a.what, a.pct), who)
        });
        if self.hidden
            && present
            && !self.alert_seen
            && let Some((title, text)) = &alert
        {
            tray.notify(title, text, true);
        }
        // Told once the icon can tell it.
        if present || !self.hidden {
            self.alert_seen = alert.is_some();
        }
        // A graphics card's memory filling up while nobody looks: said
        // once, like the memory alert.
        let vram = self
            .vram
            .shown(Instant::now())
            .map(|full| crate::vram_alert::told(full, self.snapshot.own_pid));
        if self.hidden
            && present
            && !self.vram.told
            && let Some(text) = &vram
        {
            tray.notify("Video memory full", text, true);
        }
        if (present || !self.hidden) && vram.is_some() {
            self.vram.told = true;
        }
        tray.cpu(
            self.settings
                .tray_cpu
                .then_some(self.snapshot.system.cpu.total),
        );
        if self.tip_at.elapsed() >= Duration::from_secs(2) {
            self.tip_at = Instant::now();
            let s = &self.snapshot.system;
            let memory = s.memory.used() as f64 * 100.0 / s.memory.total.max(1) as f64;
            tray.tip(&format!(
                "Anabolic  ·  CPU {:.0} %  ·  memory {memory:.0} %{}",
                s.cpu.total,
                if self.settings.record_history {
                    "  ·  recording"
                } else {
                    ""
                }
            ));
        }
        for event in events {
            match event {
                crate::tray::TrayEvent::Open => self.hidden = false,
                crate::tray::TrayEvent::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    crate::repaint(ctx);
                }
            }
        }
    }

    /// Holds the hotkey chosen in Settings, and lets it go or swaps it when
    /// the choice changes. Pressed, it brings the window back as a second
    /// start would, from the notification area too.
    pub(super) fn hotkey_logic(&mut self, ctx: &egui::Context) {
        let want = if self.serves_hotkey {
            self.settings.hotkey
        } else {
            crate::settings::Hotkey::Off
        };
        if self.hotkey_for != Some(want) {
            self.hotkey = None;
            self.hotkey_error = None;
            self.hotkey = want.keys().map(|(modifiers, key)| {
                let ctx = ctx.clone();
                anabolic_core::hotkey::Hotkey::register(modifiers, key, move || {
                    crate::come_forward(&ctx)
                })
            });
            self.hotkey_for = Some(want);
        }
        if let Some(Err(e)) = self.hotkey.as_ref().and_then(|h| h.answer()) {
            self.hotkey_error = Some(e);
            self.hotkey = None;
        }
    }

    /// Keeps the window off a full-screen game's monitor at startup, and on
    /// a monitor that exists (checked every couple of seconds). A Wayland
    /// compositor places windows itself.
    #[cfg(windows)]
    pub(super) fn place_window(&mut self) {
        if self.avoid_monitor.is_none() && self.placed_at.elapsed() < Duration::from_secs(2) {
            return;
        }
        let Some(hwnd) = anabolic_core::instance::own_window() else {
            return;
        };
        if let Some(game) = self.avoid_monitor.take() {
            anabolic_core::placement::avoid(hwnd, game);
        }
        self.placed_at = Instant::now();
        anabolic_core::placement::rescue(hwnd);
    }

    pub(super) fn open_find(&mut self) {
        self.find.open = true;
        self.find.focus = true;
    }

    /// Ctrl+K, with `query` already typed.
    pub(super) fn open_palette(&mut self, query: &str) {
        self.palette = Some(crate::palette::Palette::new(
            query,
            &self.snapshot,
            self.services.list.as_deref(),
        ));
    }

    pub(super) fn palette_window(&mut self, ctx: &egui::Context, out: &mut Vec<UiCmd>) {
        if !self.snapshot.processes.is_empty()
            && let Some(query) = self.pending_palette.take()
        {
            self.open_palette(&query);
        }
        let Some(palette) = &mut self.palette else {
            return;
        };
        use crate::palette::{DevicesShow, Go, Outcome, StartupShow};
        let go = match palette.show(ctx) {
            Outcome::Open => return,
            Outcome::Closed => {
                self.palette = None;
                return;
            }
            Outcome::Go(go) => go,
        };
        self.palette = None;
        match go {
            Go::Page(tab) => self.settings.tab = tab,
            Go::Perf(view) => {
                self.settings.tab = Tab::Performance;
                self.perf_view = view;
            }
            Go::Network(tab) => {
                self.settings.tab = Tab::Network;
                self.network.tab = tab;
            }
            Go::Startup(show) => {
                self.settings.tab = Tab::Startup;
                self.startup.show_everything = show == StartupShow::Everything;
                self.startup.show_boots = show == StartupShow::Boots;
            }
            Go::Crashes { changes } => {
                self.settings.tab = Tab::Crashes;
                self.crashes.changes = changes;
            }
            #[cfg(windows)]
            Go::Sessions => {
                self.settings.tab = Tab::Stutters;
                self.stutters.showing = crate::stutters_page::Showing::Sessions;
            }
            Go::Devices(show) => {
                use crate::devices_view::Which;
                self.settings.tab = Tab::Performance;
                self.perf_view = PerfView::Devices;
                self.devices.interrupts = show == DevicesShow::Interrupts;
                self.devices.packages = show == DevicesShow::Packages;
                match show {
                    DevicesShow::Usb => self.devices.which = Which::Usb,
                    DevicesShow::Every if self.devices.which == Which::Usb => {
                        self.devices.which = Which::Connected;
                    }
                    _ => {}
                }
            }
            Go::Process(key) => {
                self.go_to(key);
                self.settings.show_details = true;
            }
            Go::Service(name) => out.push(UiCmd::SelectService(name)),
            Go::RunTask => out.push(UiCmd::RunTask),
            Go::FindHandle => out.push(UiCmd::OpenFind),
            Go::CopyReport => out.push(UiCmd::CopyReport),
            Go::ReportProblem => self.report_problem(),
            Go::Shortcuts => self.help_open = true,
        }
    }

    pub(super) fn find_window(&mut self, ctx: &egui::Context, out: &mut Vec<UiCmd>) {
        /// What a search does to other programs.
        #[cfg(windows)]
        const FIND_NOTE: &str = "The full path of a file is asked of Windows itself, which names the programs that have it open or loaded: only they are \
             looked into. Any other search duplicates handles out of every program to read their names, and protected programs (security \
             software, a game with anti-cheat) may object to that: list them under Skip. Anti-cheat programs Anabolic knows are always left alone.";
        #[cfg(not(windows))]
        const FIND_NOTE: &str = "Searching duplicates handles out of every process to read their names. Protected programs \
             (anti-cheat, security software) may object; list them under Skip.";
        const SKIP_HINT: &str = "The programs a search leaves alone, by name, with commas between. Kept from one run to the next, and a search \
             that Explorer's menu starts leaves them alone as well.";
        const IN_USE_HINT: &str = "Windows names this program as one that has the file open or loaded. No handle to it was read there: the file is \
             loaded or mapped rather than held open (a library, a program that runs), or the program was not looked into.";
        if !self.find.open {
            return;
        }
        let mut open = true;
        let snapshot = self.snapshot.clone();
        egui::Window::new(widgets::strong("Find handle", theme::BODY))
            .open(&mut open)
            .collapsible(false)
            .default_size([1000.0, 520.0])
            .show(ctx, |ui| {
                let find = &mut self.find;
                let skip = &mut self.settings.find_skip;
                ui.horizontal(|ui| {
                    ui.label("Name contains");
                    let query = widgets::clearable(ui, &mut find.query, |t| {
                        TextEdit::singleline(t)
                            .hint_text("file, key or object name")
                            .desired_width(340.0)
                    });
                    if std::mem::take(&mut find.focus) {
                        query.request_focus();
                    }
                    ui.label("Skip").on_hover_text(SKIP_HINT);
                    widgets::clearable(ui, skip, |t| {
                        TextEdit::singleline(t)
                            .hint_text("e.g. game.exe, avp.exe")
                            .desired_width(260.0)
                    });
                    let go = query.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if find.pending {
                        ui.spinner();
                    } else if (ui
                        .add_enabled(!find.query.trim().is_empty(), egui::Button::new("Search"))
                        .clicked()
                        || go)
                        && !find.query.trim().is_empty()
                    {
                        out.push(UiCmd::FindHandles {
                            query: find.query.trim().to_string(),
                        });
                    }
                });
                ui.label(RichText::new(FIND_NOTE).small().color(theme::TEXT_WEAK));
                let Some(report) = &find.report else { return };
                let skipped: Vec<String> = report
                    .skipped
                    .iter()
                    .map(|(n, pid, why)| format!("{n} ({pid}): {why}"))
                    .collect();
                let summary = ui.label(RichText::new(find_summary(report)).small());
                if !skipped.is_empty() {
                    summary.on_hover_text(skipped.join("\n"));
                }
                let matches = &report.matches;
                // The programs the system names that no handle was read in.
                let others: Vec<_> = report
                    .users
                    .iter()
                    .flatten()
                    .filter(|user| !matches.iter().any(|m| m.pid == user.0))
                    .collect();
                const TITLES: [&str; 5] = ["Process", "PID", "Type", "Handle", "Name"];
                const COLUMNS: [crate::table::Spec; 5] = [
                    crate::table::Spec::new(170.0).clip(),
                    crate::table::Spec::new(60.0),
                    crate::table::Spec::new(90.0),
                    crate::table::Spec::new(80.0),
                    crate::table::Spec::new(300.0).clip(),
                ];
                crate::table::Columns::load(ui.ctx(), "find-results", &COLUMNS).show(
                    ui,
                    |table, columns| {
                        table
                            .striped(true)
                            .resizable(true)
                            .sense(egui::Sense::click())
                            .auto_shrink([false, false])
                            .cell_layout(Layout::left_to_right(Align::Center))
                            .header(22.0, |mut h| {
                                columns.titles(&mut h, |ui, c| {
                                    widgets::column_header(ui, TITLES[c], false)
                                });
                            })
                            .body(|body| {
                                columns.keep(body.widths());
                                body.rows(18.0, matches.len() + others.len(), |mut row| {
                                    let index = row.index();
                                    let m = matches.get(index);
                                    let (pid, process): (u32, &str) = match m {
                                        Some(m) => (m.pid, &m.process),
                                        None => {
                                            let other = others[index - matches.len()];
                                            (other.0, &other.1)
                                        }
                                    };
                                    let name = m.map_or(report.query.as_str(), |m| m.name.as_str());
                                    let key = snapshot
                                        .processes
                                        .iter()
                                        .find(|p| p.pid == pid && p.state != ProcState::Exited)
                                        .map(|p| p.key);
                                    for &c in columns.order() {
                                        row.col(|ui| match c {
                                            0 => {
                                                ui.add(egui::Label::new(process).truncate());
                                            }
                                            1 => {
                                                ui.label(
                                                    RichText::new(pid.to_string())
                                                        .color(theme::TEXT_WEAK),
                                                );
                                            }
                                            2 => match m {
                                                Some(m) => {
                                                    ui.label(&*m.type_name);
                                                }
                                                None => {
                                                    ui.label(
                                                        RichText::new("In use")
                                                            .color(theme::TEXT_WEAK),
                                                    )
                                                    .on_hover_text(IN_USE_HINT);
                                                }
                                            },
                                            3 => {
                                                if let Some(m) = m {
                                                    ui.label(
                                                        RichText::new(format!("0x{:X}", m.handle))
                                                            .monospace()
                                                            .color(theme::TEXT_WEAK),
                                                    );
                                                }
                                            }
                                            _ => {
                                                ui.add(egui::Label::new(name).truncate());
                                            }
                                        });
                                    }
                                    let response = row.response();
                                    if response.double_clicked()
                                        && let Some(key) = key
                                    {
                                        out.push(UiCmd::GoTo(key));
                                    }
                                    response.context_menu(|ui| {
                                        if let Some(key) = key
                                            && ui.button("Show process").clicked()
                                        {
                                            out.push(UiCmd::GoTo(key));
                                            ui.close();
                                        }
                                        if ui.button("Copy name").clicked() {
                                            out.push(UiCmd::Copy(name.to_string()));
                                            ui.close();
                                        }
                                        if let Some(m) = m {
                                            ui.separator();
                                            if ui
                                                .button(
                                                    RichText::new("Close handle…")
                                                        .color(theme::BAD),
                                                )
                                                .clicked()
                                            {
                                                out.push(UiCmd::ConfirmCloseHandle(m.clone()));
                                                ui.close();
                                            }
                                        }
                                    });
                                });
                            })
                    },
                );
            });
        self.find.open = open;
    }

    pub(super) fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some((dialog, _)) = &self.confirm {
            match dialog.show(ctx) {
                ConfirmChoice::Pending => {}
                ConfirmChoice::Confirm => {
                    if let Some((_, pending)) = self.confirm.take() {
                        match pending {
                            Pending::ResolveNames(key) => self.inspect_handles(key, true),
                            Pending::LoadModules(key) => self.load_modules(key),
                            Pending::MemoryMap(key) => self.memory_view.start(key, ctx),
                            Pending::Purge(what) => self
                                .actions
                                .run(anabolic_core::actions::Action::Purge(what)),
                            Pending::DriverPackages(list) => {
                                #[cfg(windows)]
                                self.devices.packages_changed();
                                self.actions.run(
                                    anabolic_core::actions::Action::RemoveDriverPackages(list),
                                );
                            }
                            Pending::Hosts(text) => self
                                .actions
                                .run(anabolic_core::actions::Action::WriteHosts(text)),
                            Pending::Interrupts { id, change } => self
                                .actions
                                .run(anabolic_core::actions::Action::Interrupts { id, change }),
                            Pending::KernelDump => {
                                if let Some(dir) = crate::data_dir().map(|d| d.join("dumps")) {
                                    self.toasts.info(
                                        "Writing a live kernel dump: it can take up to a minute.",
                                    );
                                    self.actions
                                        .run(anabolic_core::actions::Action::KernelDump {
                                            dir,
                                            user_pages: false,
                                        });
                                }
                            }
                            Pending::WaitChain(key) => self.analyze_waits(key),
                            Pending::WaitChainFrom(key, tid) => {
                                self.analyze_waits_from(key, Some(tid))
                            }
                            Pending::Stack(key, tid) => {
                                self.panes.stack_ok.insert(key);
                                self.read_stack(key, tid);
                            }
                            Pending::EndThread(key, tid) => self.actions.run(Action::Thread {
                                pid: key.pid,
                                tid,
                                op: anabolic_core::threads::ThreadOp::Terminate,
                            }),
                            Pending::CloseHandles {
                                pid,
                                process,
                                handles,
                                what,
                            } => {
                                self.actions.run(Action::CloseHandles {
                                    pid,
                                    process,
                                    handles,
                                    what,
                                });
                                // Read the holders again once that is done.
                                self.end_view.report = None;
                            }
                            Pending::CloseHandle(found) => self.actions.run(Action::CloseHandle {
                                pid: found.pid,
                                process: found.process.clone(),
                                handle: found.handle,
                                name: found.name.clone(),
                            }),
                            Pending::Block(path) => {
                                self.actions.run(Action::Firewall { path, block: true })
                            }
                            Pending::Dump(key, kind) => {
                                if let (Some(p), Some(dir)) = (
                                    self.snapshot.find(key),
                                    crate::data_dir().map(|d| d.join("dumps")),
                                ) {
                                    self.actions.run(Action::Dump {
                                        target: Target {
                                            key,
                                            name: p.name.clone(),
                                        },
                                        kind,
                                        dir,
                                        secrets: self.settings.dump_sign_in_secrets,
                                        then_end: false,
                                    });
                                    self.toasts.info(format!(
                                        "Writing a {} dump of {}\u{2026}",
                                        kind.label(),
                                        p.name
                                    ));
                                }
                            }
                            Pending::ServiceWithDependents { name, display, op } => {
                                self.services.busy.insert(name.clone());
                                self.service_watch.control(name, display, op);
                            }
                        }
                    }
                }
                ConfirmChoice::Cancel => self.confirm = None,
            }
        }
        if let Some(dialog) = &mut self.kill_dialog {
            match dialog.show(ctx) {
                KillChoice::Pending => {}
                KillChoice::Confirm { dont_ask_again } => {
                    if dont_ask_again {
                        self.settings.confirm_kill = false;
                    }
                    let targets = std::mem::take(&mut dialog.targets);
                    self.actions.run(Action::Terminate(targets));
                    self.kill_dialog = None;
                }
                KillChoice::Cancel => self.kill_dialog = None,
            }
        }
        if let Some(dialog) = &mut self.run_dialog {
            match dialog.show(ctx, &self.settings.run_history, self.elevated) {
                crate::dialogs::RunChoice::Pending => {}
                crate::dialogs::RunChoice::Browse => {
                    dialog.browsing = true;
                    self.actions.run(Action::BrowseProgram);
                }
                crate::dialogs::RunChoice::Run => {
                    let line = dialog.line.trim().to_string();
                    let elevated = cfg!(windows) && dialog.elevated;
                    self.settings.run_elevated = dialog.elevated;
                    let history = &mut self.settings.run_history;
                    history.retain(|h| h != &line);
                    history.insert(0, line.clone());
                    history.truncate(crate::settings::RUN_HISTORY);
                    self.actions.run(Action::Run {
                        command: line,
                        elevated,
                    });
                    self.run_dialog = None;
                }
                crate::dialogs::RunChoice::Cancel => self.run_dialog = None,
            }
        }
        if let Some(dialog) = &mut self.affinity_dialog {
            match dialog.show(ctx) {
                AffinityChoice::Pending => {}
                AffinityChoice::Apply(mask) => {
                    let target = dialog.target.clone();
                    self.actions.run(Action::SetAffinity(target, mask));
                    self.affinity_dialog = None;
                }
                AffinityChoice::Cancel => self.affinity_dialog = None,
            }
        }
        if let Some(dialog) = &mut self.limit_dialog {
            use crate::limits::LimitChoice;
            let group = anabolic_core::limits::process_group(dialog.target.key);
            match dialog.show(ctx) {
                LimitChoice::Pending => {}
                LimitChoice::Apply(limits) => {
                    self.actions.run(Action::Limit {
                        group,
                        targets: vec![dialog.target.clone()],
                        limits,
                    });
                    self.limit_dialog = None;
                }
                LimitChoice::Lift => {
                    self.actions.run(Action::Lift(group));
                    self.limit_dialog = None;
                }
                LimitChoice::Cancel => self.limit_dialog = None,
            }
        }
        if let Some(dialog) = &mut self.service_dialog {
            use crate::services_edit::ServiceChoice;
            let running = dialog.name.as_ref().is_some_and(|name| {
                self.services.list.as_ref().is_some_and(|list| {
                    list.services.iter().any(|s| {
                        s.name == *name && s.state != anabolic_core::services::State::Stopped
                    })
                })
            });
            match dialog.show(ctx, running) {
                ServiceChoice::Pending => {}
                ServiceChoice::Apply(change) => {
                    dialog.busy = true;
                    dialog.error = None;
                    self.service_watch.change(change);
                }
                ServiceChoice::Disable => {
                    if let Some(name) = dialog.name.clone() {
                        let display = dialog.display.clone();
                        self.handle(vec![UiCmd::Service {
                            name,
                            display,
                            op: ServiceOp::SetStart(anabolic_core::services::StartType::Disabled),
                        }]);
                    }
                    self.service_dialog = None;
                }
                ServiceChoice::Browse(field) => {
                    dialog.browsing = Some(field);
                    self.actions.run(Action::BrowseProgram);
                }
                ServiceChoice::Cancel => self.service_dialog = None,
            }
        }
    }

    /// Opens a service's properties, or the question before deleting it,
    /// while its settings are read.
    pub(super) fn open_service_dialog(
        &mut self,
        purpose: crate::services_edit::Purpose,
        name: Arc<str>,
    ) {
        let display = self
            .services
            .list
            .as_ref()
            .and_then(|l| l.services.iter().find(|s| s.name == name))
            .map_or_else(|| name.clone(), |s| s.display.clone());
        self.service_watch.detail(name.clone());
        self.service_dialog = Some(crate::services_edit::ServiceDialog::open(
            purpose,
            name,
            display,
            self.elevated,
        ));
    }

    /// A service was created, changed or deleted: the dialog closes with
    /// a word on how it went, or stays to put right what was refused.
    pub(super) fn service_changed(
        &mut self,
        name: Arc<str>,
        outcome: anabolic_core::services::ChangeOutcome,
    ) {
        use crate::services_edit::Purpose;
        let purpose = self.service_dialog.as_ref().map(|d| d.purpose);
        if let Some(dialog) = &mut self.service_dialog
            && dialog.busy
            && !outcome.written
        {
            dialog.busy = false;
            if let Err(text) = outcome.result {
                let next = next_step(&text, self.elevated);
                dialog.error = Some((text, next));
            }
            return;
        }
        self.service_dialog = None;
        if outcome.written {
            match purpose {
                Some(Purpose::Delete) if self.services.selected.as_ref() == Some(&name) => {
                    self.services.selected = None;
                }
                Some(Purpose::New) => self.services.selected = Some(name),
                _ => {}
            }
        }
        match outcome.result {
            Ok(text) => self.toasts.info(text),
            Err(text) => {
                let next = next_step(&text, self.elevated);
                self.toasts.error_with(text, next);
            }
        }
    }

    /// Once the UI is fully warmed up (fonts, GL, first textures), forbid
    /// Windows from trimming our working set below what we use now.
    pub(super) fn maybe_pin(&mut self) {
        if self.pinned.is_some() || self.started.elapsed() < Duration::from_secs(5) {
            return;
        }
        let ws = hardening::own_working_set() as usize;
        let target = ws + ws / 4 + 32 * 1024 * 1024;
        self.pinned = Some(hardening::pin_working_set(target).map(|_| target as u64));
    }
}

/// Without a window on Wayland (see `windowless`).
#[cfg(target_os = "linux")]
impl App {
    /// The window closed into the notification area, and Quit was not
    /// chosen since.
    pub fn away(&self) -> bool {
        self.away && !self.quitting
    }

    /// Goes on without a window: whenever something wakes `wait` (new
    /// data, the icon), or at least once per refresh. True when a window is
    /// asked for, false when Quit is chosen.
    pub fn run_away(&mut self, wait: fn(Duration) -> bool) -> bool {
        // The last window's context, for the passes that run without it.
        // Its wake-ups went to that window; nothing waits on them now.
        let ctx = self.ctx.clone();
        ctx.set_request_repaint_callback(|_| {});
        loop {
            let asked = wait(Duration::from_millis(self.settings.interval_ms.max(250)));
            ctx.begin_pass(egui::RawInput::default());
            self.tick(&ctx);
            let _ = ctx.end_pass();
            if self.quitting {
                return false;
            }
            if asked || !self.hidden {
                return true;
            }
        }
    }

    /// A new window for an App that went on without one: what belonged to
    /// the last window's context is made again for this one.
    pub fn reopened(&mut self, cc: &eframe::CreationContext<'_>) {
        theme::apply(&cc.egui_ctx);
        crate::windowless::attach(&cc.egui_ctx);
        self.mark = super::mark(&cc.egui_ctx);
        self.icons = IconCache::default();
        self.stalls = Default::default();
        self.ctx = cc.egui_ctx.clone();
        self.wayland = crate::windowless::on_wayland(cc);
        self.away = false;
        self.hidden = false;
    }

    /// Quit chosen without a window: what eframe does when its window
    /// closes, saving into `storage`.
    pub fn quit_away(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::App::save(self, storage);
        storage.flush();
        self.collector.shutdown();
    }
}
