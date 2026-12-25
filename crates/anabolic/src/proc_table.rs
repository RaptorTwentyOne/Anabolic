// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The process list: a virtualized table (only visible rows are laid out),
//! tree indentation or app groups, heat shading and the context menus.

use std::collections::HashSet;
use std::sync::Arc;

use anabolic_core::actions::Priority;
use anabolic_core::{InfoLevel, ProcKey, ProcState, ProcessDetails, ProcessInfo, Snapshot};
use eframe::egui::{self, Align, Color32, Label, Layout, RichText, Sense, Shape, Stroke, Ui, vec2};
use egui_extras::TableBuilder;

use crate::fmt;
use crate::icons::IconCache;
use crate::settings::{Col, Settings};
use crate::table;
use crate::theme;
use crate::tree::{self, BuildInput, Details, Group, Row};
use crate::widgets;

pub const ROW_HEIGHT: f32 = 20.0;
const INDENT: f32 = 14.0;
/// Refreshes a new or exited process stays highlighted for.
const HIGHLIGHT_TICKS: u64 = 2;

/// Everything the UI asks the app to do; views never act themselves.
pub enum UiCmd {
    Select(Option<ProcKey>),
    SelectGroup(Arc<str>),
    /// Switch to the process list and select (used from other tabs).
    GoTo(ProcKey),
    /// The same, by PID (a service's host process).
    GoToPid(u32),
    /// Start, stop or reconfigure a service.
    Service {
        name: Arc<str>,
        display: Arc<str>,
        op: anabolic_core::services::ServiceOp,
    },
    /// Select a service on the Services page.
    SelectService(Arc<str>),
    /// Open the dialog that creates a service.
    NewService,
    /// Open a service's properties to change them.
    EditService(Arc<str>),
    /// Ask before deleting a service.
    DeleteService(Arc<str>),
    /// Turn a startup entry on or off.
    SetStartup(Box<anabolic_core::startup::StartupItem>, bool),
    /// Start Anabolic again as administrator.
    RelaunchElevated,
    /// Open the Network page.
    ShowNetwork,
    /// What a process does, live, on the Activity page (with the processes
    /// under it in the tree view).
    LiveActivity(ProcKey),
    /// The same for every process of an Apps group.
    LiveActivityGroup(Arc<str>),
    /// Ask before cutting a program off the network.
    ConfirmBlock {
        path: String,
        name: Arc<str>,
    },
    /// Give a blocked program its network back.
    Unblock(String),
    /// Drop one TCP connection of a process (IPv4).
    CloseConnection {
        pid: u32,
        process: Arc<str>,
        remote: std::net::Ipv4Addr,
        remote_port: u16,
        local_port: u16,
    },
    /// Open the Services page on the services of one process.
    ShowServices(u32),
    /// Like `GoTo`, then show this thread in the Threads tab.
    GoToThread {
        key: ProcKey,
        tid: u32,
    },
    ToggleCollapse(ProcKey),
    ToggleGroup(Arc<str>),
    Kill {
        key: ProcKey,
        tree: bool,
    },
    KillGroup(Arc<str>),
    Suspend(ProcKey),
    Resume(ProcKey),
    SetPriority(ProcKey, Priority),
    Efficiency(ProcKey, bool),
    AffinityDialog(ProcKey),
    /// Limit CPU and memory, or change or lift a limit.
    LimitDialog(ProcKey),
    OpenLocation(String),
    Properties(String),
    SearchOnline(String),
    Copy(String),
    Sort(Col),
    ToggleColumn(Col),
    /// These columns of the process list, in this order.
    Columns(Vec<Col>),
    ResetColumns,
    InspectHandles {
        key: ProcKey,
        names: bool,
    },
    /// Ask before duplicating every handle of the process.
    ConfirmResolveNames(ProcKey),
    /// Ask before reading the process' module list (opens it for reading).
    ConfirmLoadModules(ProcKey),
    /// Ask before opening a process to read its memory map.
    ConfirmMemoryMap(ProcKey),
    /// Ask before giving memory back.
    ConfirmPurge(anabolic_core::memtools::Purge),
    /// Ask before writing a dump of the running kernel (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    ConfirmKernelDump,
    /// Record a session of this process from now on (Windows).
    #[cfg(windows)]
    RecordSession(u32),
    /// End the recording under way and keep its session.
    #[cfg(windows)]
    StopSession,
    /// Open a kept session on the Stutters page.
    #[cfg(windows)]
    ShowSession(String),
    /// Empty the system's DNS cache.
    FlushDns,
    /// Copy a report of this PC to the clipboard.
    CopyReport,
    /// Ask before removing driver packages: (published, original) names.
    #[cfg_attr(not(windows), allow(dead_code))]
    ConfirmDriverPackages(Vec<(String, String)>),
    /// Ask VirusTotal about these files, by path or hash.
    VirusTotal(Vec<String>),
    /// Ask before writing the hosts file.
    ConfirmHosts(String),
    /// Ask before changing how a device interrupts (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    ConfirmInterrupts {
        id: String,
        name: String,
        change: anabolic_core::interrupts::Change,
    },
    /// Ask before writing a memory dump of the process.
    ConfirmDump(ProcKey, anabolic_core::dump::DumpKind),
    /// Ask before following what the process' threads wait for.
    ConfirmWaitChain(ProcKey),
    /// Drop the wait chain analysis under way.
    StopWaitChain,
    /// Find out why the process does not go away.
    WhyAlive(ProcKey),
    /// Suspend, resume or end one thread, or set its priority.
    Thread {
        key: ProcKey,
        tid: u32,
        op: anabolic_core::threads::ThreadOp,
    },
    /// Ask before ending one thread.
    ConfirmEndThread {
        key: ProcKey,
        tid: u32,
    },
    /// Read a thread's call stack (asks once per process).
    ConfirmStack {
        key: ProcKey,
        tid: u32,
    },
    /// Ask before following what one thread waits for.
    ConfirmThreadWaitChain {
        key: ProcKey,
        tid: u32,
    },
    /// Signature, hash and build facts of a file.
    FileFacts(Arc<str>),
    /// Who else holds a kernel object.
    Holders {
        key: ProcKey,
        object: u64,
    },
    OpenUrl(String),
    /// Open the find window and search for this text.
    FindText(String),
    /// Keep running in the notification area when the window closes.
    CloseToTray(bool),
    /// Ask before closing handles inside another process (Windows: Linux
    /// lets no program close another's files).
    #[cfg_attr(not(windows), allow(dead_code))]
    ConfirmCloseHandles {
        pid: u32,
        process: Arc<str>,
        handles: Vec<u64>,
        what: String,
    },
    /// Open the rule editor for this program, at its current priority.
    NewRule {
        image: Arc<str>,
        base_priority: i32,
    },
    /// Load modules without asking (the System process: no process is opened).
    LoadModules(ProcKey),
    OpenFind,
    FindHandles {
        query: String,
    },
    ConfirmCloseHandle(anabolic_core::handles::FoundHandle),
    FindZombies,
    /// Open a page.
    ShowTab(crate::settings::Tab),
    /// Disk space, with what fills this drive or folder.
    ShowSpace(std::path::PathBuf),
    /// The Crashes page, with one program's crashes.
    ShowCrashes(String),
    /// The Performance page's devices, with this one in the pane.
    ShowDevice(String),
    /// Open a view of the Performance page.
    ShowPerf(crate::perf::PerfView),
    /// Show every process of a program (by name) in the Apps view.
    ShowApp(Arc<str>),
    /// A program's copies alone in the tree, under the program that started
    /// them.
    ShowCopies {
        name: Arc<str>,
        starter: Option<ProcKey>,
    },
    /// The process list, only what started in the last minutes.
    ShowNew,
    /// Switch to the Apps view, biggest memory first: RAM (true) or commit.
    AppsByMemory(bool),
    /// Ask before ending these processes.
    KillMany {
        title: String,
        subject: String,
        keys: Vec<ProcKey>,
    },
    /// No more warnings about this program running in many copies.
    IgnoreRunaway(Arc<str>),
    /// The Run new task window.
    RunTask,
    /// Tell when this process exits (true), or no longer.
    NotifyExit(ProcKey, bool),
    /// The listening ports on the Network page.
    ShowListening,
    /// The development ports on the Network page.
    ShowDevPorts,
    /// Watch a port, or give a watched one another name.
    WatchPort(crate::settings::PortWatch),
    /// No longer watch a port.
    UnwatchPort(u16),
    /// Ask before ending the process that holds a port.
    FreePort {
        port: u16,
        pid: u32,
    },
}

#[derive(Default)]
pub struct ProcTable {
    pub rows: Vec<Row>,
    pub groups: Vec<Group>,
    pub collapsed: HashSet<ProcKey>,
    pub expanded_groups: HashSet<Arc<str>>,
    pub selected: Option<ProcKey>,
    pub selected_group: Option<Arc<str>>,
    pub filter: String,
    /// The one-click filters turned on.
    pub quick: tree::QuickSet,
    /// Only the processes of this program (lowercase name), as "show them
    /// all" left it.
    pub only_app: Option<Arc<str>>,
    /// Live processes the filters keep; None without a filter.
    pub matched: Option<usize>,
    pub dirty: bool,
    pub scroll_to_selected: bool,
    /// Shift+F10: open the selected row's menu once the row is drawn.
    pub open_menu: std::cell::Cell<bool>,
}

impl ProcTable {
    /// Any filter at all: the text, the quick ones, one program.
    pub fn filtered(&self) -> bool {
        !self.filter.trim().is_empty() || !self.quick.is_empty() || self.only_app.is_some()
    }

    /// Drops every filter.
    pub fn unfilter(&mut self) {
        self.filter.clear();
        self.quick.clear();
        self.only_app = None;
        self.dirty = true;
    }

    pub fn rebuild(&mut self, snap: &Snapshot, details: &Details, settings: &Settings) {
        let filter = self.filter.trim().to_lowercase();
        let built = tree::build(&BuildInput {
            procs: &snap.processes,
            details,
            sort: settings.sort,
            descending: settings.descending,
            view: settings.view,
            collapsed: &self.collapsed,
            expanded_groups: &self.expanded_groups,
            filter: &filter,
            quick: self.quick,
            app: self.only_app.as_deref(),
            now: anabolic_core::sysinfo::now_filetime(),
        });
        self.rows = built.rows;
        self.groups = built.groups;
        self.matched = built.matched;
        self.dirty = false;
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|g| &*g.id == id)
    }

    pub fn selected_row(&self, snap: &Snapshot) -> Option<usize> {
        self.rows.iter().position(|r| match r.group {
            Some(g) => self.selected_group.as_deref() == Some(&*self.groups[g as usize].id),
            None => {
                self.selected_group.is_none()
                    && self.selected == Some(snap.processes[r.idx as usize].key)
            }
        })
    }
}

struct Ctx<'a> {
    snap: &'a Snapshot,
    cores: f32,
    total_memory: f64,
    /// The largest GPU memory here, bytes (at least 1 GB).
    gpu_memory: f64,
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    table: &mut ProcTable,
    snap: &Snapshot,
    details: &Details,
    icons: &mut IconCache,
    settings: &Settings,
    exit_watched: &[ProcKey],
    out: &mut Vec<UiCmd>,
) {
    if table.rows.is_empty() {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            let msg = if !table.filter.trim().is_empty() {
                format!("No process matches “{}”", table.filter.trim())
            } else if let Some(app) = &table.only_app
                && table.quick.is_empty()
            {
                format!("No {app} is running")
            } else if !table.quick.is_empty() {
                "No process matches the filters above".to_string()
            } else {
                "Waiting for the first sample…".to_string()
            };
            ui.label(RichText::new(msg).color(theme::TEXT_WEAK));
        });
        return;
    }

    // Columns by their place in `Col::ALL`.
    let spec: Vec<table::Spec> = Col::ALL
        .iter()
        .map(|c| table::Spec::new(c.initial_width()).clip().at_least(36.0))
        .collect();
    let number = |c: Col| Col::ALL.iter().position(|&x| x == c).unwrap_or(0);
    let order = settings.columns.iter().map(|&c| number(c)).collect();
    // Short of room, the list scrolls sideways rather than squeeze the
    // last column to nothing.
    let mut columns =
        table::Columns::ordered(ui.ctx(), "processes", &spec, order).filling_at_least(160.0);
    let scroll_to = std::mem::take(&mut table.scroll_to_selected)
        .then(|| table.selected_row(snap))
        .flatten();
    let table = &*table;
    columns.show(ui, |builder, columns| {
        let mut builder = builder
            .striped(true)
            .resizable(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .auto_shrink([false, false])
            .max_scroll_height(f32::INFINITY);
        if let Some(row) = scroll_to {
            builder = builder.scroll_to_row(row, None);
        }
        show_rows(
            builder,
            columns,
            table,
            snap,
            details,
            icons,
            settings,
            exit_watched,
            out,
        )
    });
    if let Some(order) = columns.moved() {
        out.push(UiCmd::Columns(order.iter().map(|&c| Col::ALL[c]).collect()));
    }
}

#[allow(clippy::too_many_arguments)]
fn show_rows(
    builder: TableBuilder<'_>,
    columns: &mut table::Columns<'_>,
    table: &ProcTable,
    snap: &Snapshot,
    details: &Details,
    icons: &mut IconCache,
    settings: &Settings,
    exit_watched: &[ProcKey],
    out: &mut Vec<UiCmd>,
) -> egui::scroll_area::ScrollAreaOutput<()> {
    let ctx = Ctx {
        snap,
        cores: snap.system.cores.len().max(1) as f32,
        total_memory: snap.system.memory.total.max(1) as f64,
        gpu_memory: snap
            .system
            .gpus
            .iter()
            .map(|g| g.dedicated_total)
            .max()
            .unwrap_or(0)
            .max(1 << 30) as f64,
    };
    // Away from the left edge, the names keep off the number before them.
    let name_inset = if columns.order().first() == Some(&0) {
        0.0
    } else {
        TEXT_INSET
    };
    builder
        .header(ROW_HEIGHT + 2.0, |mut header| {
            let titles = columns.header(&mut header, |ui, c| {
                header_cell(ui, Col::ALL[c], settings, name_inset)
            });
            for (c, response) in &titles {
                let c = Col::ALL[*c];
                if response.clicked() {
                    out.push(UiCmd::Sort(c));
                }
                if !c.tooltip().is_empty() {
                    response.clone().on_hover_text(c.tooltip());
                }
            }
            columns.menu(&titles, |ui, columns| {
                column_chooser(ui, settings, columns, out)
            });
        })
        .body(|body| {
            columns.keep(body.widths());
            let cols: Vec<Col> = columns.order().iter().map(|&c| Col::ALL[c]).collect();
            let cols = &cols;
            body.rows(ROW_HEIGHT, table.rows.len(), |mut row| {
                let r = table.rows[row.index()];
                let group = r.group.map(|g| &table.groups[g as usize]);
                let first = &snap.processes[r.idx as usize];
                let p = group.map_or(first, |g| &g.agg);
                let d = details.get(&first.key);
                let selected = match group {
                    Some(g) => table.selected_group.as_deref() == Some(&*g.id),
                    None => table.selected_group.is_none() && table.selected == Some(p.key),
                };
                row.set_selected(selected);
                let tint = if group.is_some() {
                    None
                } else {
                    row_tint(p, snap.seq)
                };
                for &c in cols {
                    let (_, cell) = row.col(|ui| {
                        if let Some(tint) = tint {
                            ui.painter().rect_filled(
                                ui.max_rect().expand2(vec2(4.0, 1.0)),
                                0.0,
                                tint,
                            );
                        }
                        if c == Col::Name {
                            name_cell(ui, p, d, r, name_inset, group, icons, out);
                        } else {
                            value_cell(ui, c, p, d, group.is_some(), selected, &ctx);
                        }
                    });
                    if c == Col::Name
                        && group.is_none()
                        && let Some(d) = d
                    {
                        cell.on_hover_ui(|ui| name_tooltip(ui, p, d));
                    }
                }
                let response = row.response();
                match group {
                    Some(g) => {
                        if response.clicked() || response.secondary_clicked() {
                            out.push(UiCmd::SelectGroup(g.id.clone()));
                        }
                        if response.double_clicked() {
                            out.push(UiCmd::ToggleGroup(g.id.clone()));
                        }
                        let what = ("group", &*g.id);
                        widgets::row_menu(&response, "processes", what, |ui| {
                            group_menu(ui, g, d, out)
                        });
                        let open = selected && table.open_menu.replace(false);
                        keyboard_menu(&response, what, open, |ui| group_menu(ui, g, d, out));
                    }
                    None => {
                        if response.clicked() || response.secondary_clicked() {
                            out.push(UiCmd::Select(Some(p.key)));
                        }
                        if response.double_clicked() && r.has_children {
                            out.push(UiCmd::ToggleCollapse(p.key));
                        }
                        let menu = Menu {
                            blocked: &settings.blocked,
                            secrets: settings.dump_sign_in_secrets,
                            exit_watched: exit_watched.contains(&p.key),
                        };
                        widgets::row_menu(&response, "processes", p.key, |ui| {
                            context_menu(ui, p, d, &menu, out)
                        });
                        let open = selected && table.open_menu.replace(false);
                        keyboard_menu(&response, p.key, open, |ui| {
                            context_menu(ui, p, d, &menu, out)
                        });
                    }
                }
            });
        })
}

/// The one-click filters above the list, and how many processes they keep.
pub fn quick_bar(ui: &mut Ui, table: &mut ProcTable, snap: &Snapshot) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if let Some(app) = table.only_app.clone() {
            let chip =
                egui::Button::new(widgets::icon_text(ui, theme::icon::CLOSE, &app)).selected(true);
            if ui
                .add(chip)
                .on_hover_text(format!("Only {app}: click to show every process again"))
                .clicked()
            {
                table.only_app = None;
                table.dirty = true;
            }
            ui.add_space(8.0);
        }
        ui.label(
            RichText::new("Only")
                .size(theme::META)
                .color(theme::TEXT_WEAK),
        );
        for q in tree::Quick::ALL {
            // What they use, then what they are.
            if q == tree::Quick::New {
                ui.add_space(8.0);
            }
            let unread = q == tree::Quick::Disk && snap.info_level != InfoLevel::Full;
            let chip = egui::Button::selectable(table.quick.contains(q), q.label());
            let response = ui
                .add_enabled(!unread, chip)
                .on_hover_text(q.tip())
                .on_disabled_hover_text(if cfg!(windows) {
                    "Disk counters need administrator rights"
                } else {
                    "Other users' disk counters need full access"
                });
            if response.clicked() {
                table.quick.toggle(q);
                table.dirty = true;
            }
        }
        if !table.quick.is_empty() || table.only_app.is_some() {
            ui.add_space(8.0);
            if let Some(n) = table.matched {
                ui.label(
                    RichText::new(format!(
                        "{} of {}",
                        fmt::count(n as u64),
                        fmt::count(snap.system.processes as u64)
                    ))
                    .size(theme::META)
                    .color(theme::TEXT_WEAK),
                );
            }
            if ui.small_button("Clear").clicked() {
                table.quick.clear();
                table.only_app = None;
                table.dirty = true;
            }
        }
    });
}

/// The row's menu opened from the keyboard (Shift+F10): under the row, with
/// its first item focused so the arrows and Enter work from there. Kept
/// with what the row shows (`what`), as `widgets::row_menu` is.
fn keyboard_menu(
    response: &egui::Response,
    what: impl std::hash::Hash + std::fmt::Debug,
    open: bool,
    add_contents: impl FnOnce(&mut Ui),
) {
    let id = egui::Id::new(("keyboard menu", what));
    if open {
        egui::Popup::open_id(&response.ctx, id);
    }
    egui::Popup::menu(response)
        .id(id)
        .open_memory(None)
        .anchor(egui::PopupAnchor::Position(
            response.rect.left_bottom() + vec2(24.0, 2.0),
        ))
        .show(|ui| {
            if open {
                ui.memory_mut(|m| {
                    if let Some(focused) = m.focused() {
                        m.surrender_focus(focused);
                    }
                    m.move_focus(egui::FocusDirection::Next);
                });
            }
            add_contents(ui);
        });
}

fn header_cell(ui: &mut Ui, c: Col, settings: &Settings, name_inset: f32) {
    let sorted = settings.sort == c;
    let text = widgets::strong(c.title(), theme::META).color(if sorted {
        theme::TEXT
    } else {
        theme::TEXT_WEAK
    });
    // The arrow sits beside the title, never inside it, so the title does
    // not move when the sort column changes.
    let arrow = sorted.then(|| {
        let glyph = if settings.descending {
            theme::icon::CHEVRON_DOWN
        } else {
            theme::icon::CHEVRON_UP
        };
        widgets::icon(glyph, 9.0).color(theme::ACCENT)
    });
    if c.numeric() {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(Label::new(text).truncate());
            if let Some(arrow) = arrow {
                ui.label(arrow);
            }
        });
    } else {
        ui.add_space(if c == Col::Name {
            name_inset
        } else {
            TEXT_INSET
        });
        ui.add(Label::new(text).truncate());
        if let Some(arrow) = arrow {
            ui.label(arrow);
        }
    }
}

/// Left inset of text columns, so they do not touch a right-aligned number.
const TEXT_INSET: f32 = 8.0;

/// The titles' menu: it stays open while columns are turned on and off.
fn column_chooser(
    ui: &mut Ui,
    settings: &Settings,
    columns: &mut table::Columns<'_>,
    out: &mut Vec<UiCmd>,
) {
    ui.label(widgets::strong("Columns", theme::BODY));
    for c in Col::ALL {
        if c == Col::Name {
            continue;
        }
        let mut on = settings.columns.contains(&c);
        if ui.checkbox(&mut on, c.title()).clicked() {
            out.push(UiCmd::ToggleColumn(c));
        }
    }
    ui.separator();
    ui.label(
        RichText::new("Drag a title to move its column")
            .size(theme::META)
            .color(theme::TEXT_WEAK),
    );
    if ui.button("Reset columns").clicked() {
        out.push(UiCmd::ResetColumns);
        columns.forget();
        ui.close();
    }
}

fn row_tint(p: &ProcessInfo, seq: u64) -> Option<Color32> {
    match p.state {
        ProcState::Exited => Some(theme::EXITED_ROW),
        _ if p.first_seen > 0 && seq.saturating_sub(p.first_seen) < HIGHLIGHT_TICKS => {
            Some(theme::NEW_ROW)
        }
        _ => None,
    }
}

fn text_color(p: &ProcessInfo, d: Option<&Arc<ProcessDetails>>) -> Color32 {
    if p.state == ProcState::Suspended {
        theme::SUSPENDED_TEXT
    } else if p.session_id == 0 && !crate::platform::system_pid(p.pid) && !p.is_pseudo() {
        theme::SERVICE_TEXT
    } else if d.is_some_and(|d| d.elevated == Some(true)) {
        theme::ELEVATED_TEXT
    } else {
        theme::TEXT
    }
}

/// Tree lines: from each parent's toggle down to its children, ending at
/// the last one. The cell's content starts `inset` from its left.
fn guides(ui: &Ui, r: Row, inset: f32) {
    if r.depth == 0 {
        return;
    }
    let mut cell = ui.max_rect();
    cell.min.x += inset;
    let painter = ui.painter();
    let stroke = Stroke::new(1.0, theme::BORDER_STRONG);
    // A level's line runs under the toggle of the parent at that depth.
    let x_at =
        |depth: u16| painter.round_to_pixel_center(cell.left() + (depth - 1) as f32 * INDENT + 6.0);
    // One past the row on both ends so consecutive rows join up.
    let (top, bottom, mid) = (cell.top() - 1.0, cell.bottom() + 1.0, cell.center().y);
    for depth in 1..r.depth.min(64) {
        if r.rails & (1 << depth) != 0 {
            painter.vline(x_at(depth), top..=bottom, stroke);
        }
    }
    let x = x_at(r.depth);
    painter.vline(x, top..=if r.last { mid } else { bottom }, stroke);
    let toggle = cell.left() + r.depth as f32 * INDENT;
    let end = toggle + if r.has_children { 1.0 } else { 11.0 };
    painter.hline(x..=end, painter.round_to_pixel_center(mid), stroke);
}

#[allow(clippy::too_many_arguments)]
fn name_cell(
    ui: &mut Ui,
    p: &ProcessInfo,
    d: Option<&Arc<ProcessDetails>>,
    r: Row,
    inset: f32,
    group: Option<&Group>,
    icons: &mut IconCache,
    out: &mut Vec<UiCmd>,
) {
    ui.spacing_mut().item_spacing.x = 4.0;
    guides(ui, r, inset);
    ui.add_space(inset + r.depth as f32 * INDENT);
    let (rect, toggle) = ui.allocate_exact_size(vec2(12.0, ROW_HEIGHT), Sense::click());
    if r.has_children {
        let c = rect.center();
        let color = if toggle.hovered() {
            theme::TEXT
        } else {
            theme::TEXT_DIM
        };
        let points = if r.expanded {
            vec![
                c + vec2(-4.0, -2.0),
                c + vec2(4.0, -2.0),
                c + vec2(0.0, 3.0),
            ]
        } else {
            vec![
                c + vec2(-2.0, -4.0),
                c + vec2(3.0, 0.0),
                c + vec2(-2.0, 4.0),
            ]
        };
        ui.painter()
            .add(Shape::convex_polygon(points, color, Stroke::NONE));
        if toggle.clicked() {
            out.push(match group {
                Some(g) => UiCmd::ToggleGroup(g.id.clone()),
                None => UiCmd::ToggleCollapse(p.key),
            });
        }
    }

    match d.and_then(|d| d.icon.as_ref()) {
        Some(icon) => {
            let id = icons.texture(ui.ctx(), icon);
            ui.image((id, vec2(16.0, 16.0)));
        }
        None => {
            let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            ui.painter().rect_stroke(
                rect.shrink(2.5),
                2.0,
                Stroke::new(1.0, theme::TEXT_DIM),
                egui::StrokeKind::Inside,
            );
        }
    }

    if p.not_responding {
        ui.label(widgets::icon(theme::icon::WARNING, 12.0).color(theme::BAD))
            .on_hover_text(
                "Not responding: a window of it has taken no message for 5 seconds. \
                 Wait chain (in the details) shows what it is waiting for.",
            );
    }
    let mut text = RichText::new(&*p.name).color(text_color(p, d));
    if r.dim || p.ending {
        text = text.color(theme::TEXT_DIM);
    }
    if p.state == ProcState::Suspended {
        text = text.italics();
    }
    ui.add(Label::new(text).truncate());
    // Gone in all but name: say so, the details say why.
    if p.ending || (p.threads == 0 && !p.is_pseudo()) {
        let (label, tip) = if p.ending && cfg!(windows) {
            (
                "ending",
                "Windows is ending it but cannot finish: something still holds it. \
                 The details say what.",
            )
        } else if p.ending {
            (
                "zombie",
                "It has ended, but its parent has not collected it yet: it is only a name and \
                 a PID now. The details say which parent.",
            )
        } else {
            (
                "no threads",
                "It has no threads, so it does nothing. The details say more.",
            )
        };
        ui.label(
            RichText::new(label)
                .size(theme::META)
                .color(theme::ELEVATED_TEXT),
        )
        .on_hover_text(tip);
    }
    if let Some(g) = group {
        ui.label(RichText::new(format!("({})", g.members.len())).color(theme::TEXT_WEAK));
    }
}

fn name_tooltip(ui: &mut Ui, p: &ProcessInfo, d: &ProcessDetails) {
    ui.set_max_width(520.0);
    if let Some(desc) = &d.description {
        ui.label(widgets::strong(desc, theme::BODY));
    }
    if let Some(company) = &d.company {
        ui.label(RichText::new(company).color(theme::TEXT_WEAK));
    }
    if let Some(path) = &d.path {
        ui.label(path);
    }
    if let Some(cmd) = &d.command_line {
        ui.separator();
        ui.label(RichText::new(cmd).monospace().size(theme::META));
    }
    if p.state == ProcState::Suspended {
        ui.label(RichText::new("Suspended").color(theme::SUSPENDED_TEXT));
    }
}

#[allow(clippy::too_many_arguments)]
fn value_cell(
    ui: &mut Ui,
    c: Col,
    p: &ProcessInfo,
    d: Option<&Arc<ProcessDetails>>,
    is_group: bool,
    selected: bool,
    ctx: &Ctx<'_>,
) {
    let heat = cell_heat(c, p, ctx);
    // Only real load shows; the idle process "uses" idle time and the
    // selection carries its own highlight.
    if heat > 0.15 && p.state != ProcState::Exited && p.pid != 0 && !selected {
        ui.painter().rect_filled(
            ui.max_rect().shrink2(vec2(0.0, 1.0)),
            0.0,
            theme::heat(heat),
        );
    }

    // Blank means zero; data that needs elevation says so instead.
    // (Linux shows the user's own processes' counters either way.)
    if c == Col::Disk
        && ctx.snap.info_level != InfoLevel::Full
        && p.disk.is_none()
        && !p.is_pseudo()
    {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(widgets::icon(theme::icon::LOCK, 10.0).color(theme::TEXT_DIM))
                .on_hover_text(if cfg!(windows) {
                    "Disk counters need administrator rights"
                } else {
                    "Another user's disk counters need full access"
                });
        });
        return;
    }
    if c == Col::Status {
        if !is_group {
            status_cell(ui, p);
        }
        return;
    }
    let text = cell_text(c, p, d, is_group, ctx);
    if text.is_empty() {
        if let Some(why) = unreadable(c, p, d, is_group) {
            ui.add_space(TEXT_INSET);
            ui.label(RichText::new("—").color(theme::TEXT_DIM))
                .on_hover_text(format!(
                    "Not readable: {why}. {}",
                    crate::platform::ELEVATED_READS_MORE
                ));
        }
        return;
    }
    let color = if p.state == ProcState::Suspended {
        theme::SUSPENDED_TEXT
    } else {
        theme::TEXT
    };
    let label = Label::new(RichText::new(text).color(color)).truncate();
    if c.numeric() {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.add(label));
    } else {
        // Clear of the right-aligned number in the column before.
        ui.add_space(TEXT_INSET);
        ui.add(label);
    }
}

/// Why a text cell is empty because Windows refused to open the process,
/// rather than because there is nothing to show.
fn unreadable<'a>(
    c: Col,
    p: &ProcessInfo,
    d: Option<&'a Arc<ProcessDetails>>,
    is_group: bool,
) -> Option<&'a str> {
    if is_group || p.is_pseudo() {
        return None;
    }
    let d = d?;
    let why = d.open_error.as_deref()?;
    let missing = match c {
        Col::User => d.user.is_none(),
        Col::Integrity => d.integrity.is_none(),
        Col::Arch => d.arch.is_none(),
        Col::Path | Col::Description | Col::Company | Col::Version => d.path.is_none(),
        Col::CommandLine => d.command_line.is_none(),
        _ => false,
    };
    missing.then_some(why)
}

/// How hot a cell is, 0..=1. Linear against what makes a machine struggle,
/// so peaks stand out instead of every busy row: a quarter of all CPU time,
/// a quarter of RAM, 1 GB/s of transfer.
fn cell_heat(c: Col, p: &ProcessInfo, ctx: &Ctx<'_>) -> f32 {
    let memory = |bytes: u64| (bytes as f64 / (ctx.total_memory / 4.0)) as f32;
    let heat = match c {
        Col::Cpu => {
            let share = p.cpu / 25.0;
            // A process that keeps a whole core busy is worth a glance even
            // on a machine with many of them.
            if p.cpu * ctx.cores / 100.0 >= 0.9 {
                share.max(0.35)
            } else {
                share
            }
        }
        Col::Private => memory(p.private_bytes),
        Col::WorkingSet => memory(p.working_set),
        Col::PrivateWs => memory(p.private_working_set),
        Col::Disk => rate_heat(p.disk_total_rate()),
        Col::Io => rate_heat(p.io_total_rate()),
        Col::Gpu => p.gpu / 100.0,
        // Half a card's memory is a lot; memory kept out of it is worse.
        Col::GpuMemory if p.gpu_spilled > 0 => 1.0,
        Col::GpuMemory => (p.gpu_dedicated as f64 / (ctx.gpu_memory / 2.0)) as f32,
        Col::GpuShared => (p.gpu_shared as f64 / (ctx.gpu_memory / 2.0)) as f32,
        Col::Net => rate_heat(p.net_total_rate()),
        Col::HandleTrend => p.handles_per_min / 1000.0,
        _ => 0.0,
    };
    heat.clamp(0.0, 1.0)
}

/// 1 MB/s maps to nothing, 1 GB/s to full heat, logarithmic in between.
fn rate_heat(rate: f64) -> f32 {
    const MB: f64 = 1024.0 * 1024.0;
    if rate < MB {
        0.0
    } else {
        ((rate / MB).log10() / 3.0).min(1.0) as f32
    }
}

/// What a process' state says beside it, in its colours.
fn status_cell(ui: &mut Ui, p: &ProcessInfo) {
    let mut parts: Vec<(&str, egui::Color32, &str)> = Vec::new();
    if p.state == ProcState::Suspended {
        parts.push((
            "Suspended",
            theme::SUSPENDED_TEXT,
            "Its threads are all suspended.",
        ));
    }
    if p.not_responding {
        parts.push((
            "Not responding",
            theme::ELEVATED_TEXT,
            "One of its windows has taken no message for five seconds.",
        ));
    }
    if p.efficiency {
        parts.push((
            "Efficiency mode",
            theme::GOOD,
            "It runs at low priority on efficient cores and clocks, as Task Manager's efficiency \
             mode does.",
        ));
    }
    let held = crate::limits::holder(ui.ctx(), p.key);
    let limit_tip = held.as_ref().map(|h| {
        format!(
            "Held to {} by {}.",
            crate::limits::text(&h.limits),
            match h.rule() {
                Some(image) => format!("its rule for {image}"),
                None => "a limit set by hand".into(),
            }
        )
    });
    if let Some(tip) = &limit_tip {
        parts.push(("Limited", theme::ACCENT, tip));
    }
    if parts.is_empty() {
        return;
    }
    ui.add_space(TEXT_INSET);
    ui.spacing_mut().item_spacing.x = 0.0;
    for (i, (text, color, tip)) in parts.into_iter().enumerate() {
        if i > 0 {
            ui.label(RichText::new(" · ").color(theme::TEXT_DIM));
        }
        ui.add(Label::new(RichText::new(text).color(color)).truncate())
            .on_hover_text(tip);
    }
}

fn cell_text(
    c: Col,
    p: &ProcessInfo,
    d: Option<&Arc<ProcessDetails>>,
    is_group: bool,
    ctx: &Ctx<'_>,
) -> String {
    let pseudo = p.is_pseudo();
    let text = |f: fn(&ProcessDetails) -> Option<&str>| {
        d.and_then(|d| f(d)).unwrap_or_default().to_string()
    };
    match c {
        Col::Name => p.name.to_string(),
        Col::Status if is_group => String::new(),
        Col::Status => crate::tree::status_text(p),
        Col::Pid | Col::Session | Col::Priority if is_group => String::new(),
        Col::Pid if p.pid == anabolic_core::INTERRUPTS_PID => String::new(),
        Col::Pid => p.pid.to_string(),
        Col::Cpu => fmt::cpu(p.cpu),
        Col::CpuTime if pseudo && p.pid != 0 => String::new(),
        Col::CpuTime => fmt::cpu_time(p.cpu_time),
        Col::Private if p.private_bytes > 0 => fmt::bytes(p.private_bytes),
        Col::WorkingSet if p.working_set > 0 => fmt::bytes(p.working_set),
        Col::PrivateWs if p.private_working_set > 0 => fmt::bytes(p.private_working_set),
        Col::Private | Col::WorkingSet | Col::PrivateWs => String::new(),
        Col::Disk if ctx.snap.info_level == InfoLevel::Full => fmt::rate(p.disk_total_rate()),
        Col::Disk => String::new(),
        Col::Io => fmt::rate(p.io_total_rate()),
        Col::Gpu => fmt::cpu(p.gpu),
        Col::GpuMemory if p.gpu_dedicated > 0 => fmt::bytes(p.gpu_dedicated),
        Col::GpuShared if p.gpu_shared > 0 => fmt::bytes(p.gpu_shared),
        Col::GpuMemory | Col::GpuShared => String::new(),
        Col::Net => fmt::rate(p.net_total_rate()),
        Col::Threads | Col::Handles | Col::HandleTrend if pseudo => String::new(),
        Col::Threads => fmt::count(p.threads as u64),
        Col::Handles => fmt::count(p.handles as u64),
        Col::HandleTrend if p.handles_per_min.abs() < 0.5 => String::new(),
        Col::HandleTrend => format!("{:+.0}", p.handles_per_min),
        Col::Priority if pseudo => String::new(),
        Col::Priority => Priority::from_base(p.base_priority)
            .map_or_else(|| p.base_priority.to_string(), |pr| pr.label().into()),
        Col::Session if pseudo => String::new(),
        Col::Session => p.session_id.to_string(),
        Col::User => text(|d| d.user.as_deref().map(fmt::account)),
        Col::Integrity => d
            .and_then(|d| d.integrity)
            .map(|i| i.label().to_string())
            .unwrap_or_default(),
        Col::Arch => d
            .and_then(|d| d.arch)
            .map(|a| a.label().to_string())
            .unwrap_or_default(),
        Col::Description => text(|d| d.description.as_deref()),
        Col::Company => text(|d| d.company.as_deref()),
        Col::Version => text(|d| d.version.as_deref()),
        Col::Path => text(|d| d.path.as_deref()),
        Col::CommandLine if is_group => String::new(),
        Col::CommandLine => text(|d| d.command_line.as_deref()),
    }
}

pub(crate) fn item(ui: &mut Ui, out: &mut Vec<UiCmd>, text: &str, shortcut: &str, cmd: UiCmd) {
    if ui
        .add(egui::Button::new(text).shortcut_text(shortcut))
        .clicked()
    {
        out.push(cmd);
        ui.close();
    }
}

/// What a process' menu needs to know besides the process.
pub struct Menu<'a> {
    /// Programs blocked from the network.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub blocked: &'a [String],
    /// lsass may be dumped.
    pub secrets: bool,
    /// Its exit is waited for, to tell about.
    pub exit_watched: bool,
}

pub fn context_menu(
    ui: &mut Ui,
    p: &ProcessInfo,
    d: Option<&Arc<ProcessDetails>>,
    menu: &Menu<'_>,
    out: &mut Vec<UiCmd>,
) {
    ui.set_min_width(220.0);
    ui.label(RichText::new(format!("{}  ·  {}", p.name, p.pid)).color(theme::TEXT_WEAK));
    ui.separator();
    if p.is_pseudo() || p.state == ProcState::Exited {
        ui.label(RichText::new("Nothing to do here").color(theme::TEXT_DIM));
        return;
    }
    item(
        ui,
        out,
        "Terminate",
        "Del",
        UiCmd::Kill {
            key: p.key,
            tree: false,
        },
    );
    item(
        ui,
        out,
        "Terminate tree",
        "Shift+Del",
        UiCmd::Kill {
            key: p.key,
            tree: true,
        },
    );
    ui.separator();
    if p.state == ProcState::Suspended {
        item(ui, out, "Resume", "", UiCmd::Resume(p.key));
    } else {
        item(ui, out, "Suspend", "", UiCmd::Suspend(p.key));
    }
    let wait_label = if p.not_responding {
        "Why is it not responding?"
    } else {
        "Analyze wait chain"
    };
    item(ui, out, wait_label, "", UiCmd::ConfirmWaitChain(p.key));
    item(
        ui,
        out,
        &format!("Create a rule for {}\u{2026}", p.name),
        "",
        UiCmd::NewRule {
            image: p.name.clone(),
            base_priority: p.base_priority,
        },
    );
    let current = Priority::from_base(p.base_priority);
    ui.menu_button("Priority", |ui| {
        for pr in Priority::ALL {
            if ui.radio(current == Some(pr), pr.label()).clicked() {
                out.push(UiCmd::SetPriority(p.key, pr));
                ui.close();
            }
        }
    });
    let efficient = p.efficiency;
    item(
        ui,
        out,
        if efficient {
            "Leave efficiency mode"
        } else {
            "Efficiency mode"
        },
        "",
        UiCmd::Efficiency(p.key, !efficient),
    );
    item(ui, out, "Affinity…", "", UiCmd::AffinityDialog(p.key));
    let own_limit = crate::limits::holder(ui.ctx(), p.key).filter(|h| h.rule().is_none());
    let label = if own_limit.is_some() {
        "Change the limit…"
    } else {
        "Limit CPU and memory…"
    };
    match crate::limits::refused(&p.name, p.pid == std::process::id()) {
        None => item(ui, out, label, "", UiCmd::LimitDialog(p.key)),
        Some(why) => {
            ui.add_enabled(false, egui::Button::new(label))
                .on_disabled_hover_text(why);
        }
    }
    item(
        ui,
        out,
        "Inspect handles",
        "",
        UiCmd::InspectHandles {
            key: p.key,
            names: false,
        },
    );
    item(ui, out, "Live activity", "", UiCmd::LiveActivity(p.key));
    item(
        ui,
        out,
        if menu.exit_watched {
            "Don't notify me when it exits"
        } else {
            "Notify me when it exits"
        },
        "",
        UiCmd::NotifyExit(p.key, !menu.exit_watched),
    );
    // As Task Manager: the kernel's dump from the System process' menu.
    #[cfg(windows)]
    if p.pid == 4 {
        item(
            ui,
            out,
            "Create a live kernel dump\u{2026}",
            "The kernel's memory as it is, for a debugger; nothing stops",
            UiCmd::ConfirmKernelDump,
        );
    }
    if !anabolic_core::dump::refused(&p.name, menu.secrets) {
        ui.menu_button("Create dump file", |ui| {
            item(
                ui,
                out,
                "Full: all of its memory\u{2026}",
                "",
                UiCmd::ConfirmDump(p.key, anabolic_core::dump::DumpKind::Full),
            );
            item(
                ui,
                out,
                "Small: threads, stacks, modules\u{2026}",
                "",
                UiCmd::ConfirmDump(p.key, anabolic_core::dump::DumpKind::Small),
            );
        });
    }

    let path = d.and_then(|d| d.path.clone());
    // Linux firewalls do not filter by program.
    #[cfg(windows)]
    if let Some(path) = &path {
        network_item(ui, p, path, menu.blocked, out);
    }
    ui.separator();
    if let Some(path) = &path {
        item(
            ui,
            out,
            "Open file location",
            "",
            UiCmd::OpenLocation(path.clone()),
        );
        item(ui, out, "Properties", "", UiCmd::Properties(path.clone()));
    }
    item(
        ui,
        out,
        "Search online",
        "",
        UiCmd::SearchOnline(p.name.to_string()),
    );
    ui.menu_button("Copy", |ui| {
        let mut copy = |ui: &mut Ui, label: &str, value: Option<String>| {
            if let Some(value) = value
                && ui.button(label).clicked()
            {
                out.push(UiCmd::Copy(value));
                ui.close();
            }
        };
        copy(ui, "Name", Some(p.name.to_string()));
        copy(ui, "PID", Some(p.pid.to_string()));
        copy(ui, "Path", path.clone());
        copy(ui, "Command line", d.and_then(|d| d.command_line.clone()));
    });
}

/// Windows' own files serve many programs at once (svchost.exe runs half
/// of Windows' services): blocking one cuts Windows off.
#[cfg(windows)]
pub fn system_file(path: &str) -> bool {
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    path.to_lowercase()
        .starts_with(&format!("{}\\", windows.to_lowercase()))
}

/// The system's own programs, which the package manager put in place.
#[cfg(target_os = "linux")]
pub fn system_file(path: &str) -> bool {
    ["/usr/", "/bin/", "/sbin/", "/lib/"]
        .iter()
        .any(|dir| path.starts_with(dir))
}

#[cfg(windows)]
fn network_item(
    ui: &mut Ui,
    p: &ProcessInfo,
    path: &str,
    blocked: &[String],
    out: &mut Vec<UiCmd>,
) {
    if blocked.iter().any(|b| b.eq_ignore_ascii_case(path)) {
        item(
            ui,
            out,
            "Allow network access again",
            "",
            UiCmd::Unblock(path.to_string()),
        );
    } else if system_file(path) {
        ui.add_enabled(false, egui::Button::new("Block network access\u{2026}"))
            .on_disabled_hover_text(
                "A Windows file: it serves many programs and Windows itself, so blocking it \
                 would cut Windows off the network.",
            );
    } else {
        item(
            ui,
            out,
            "Block network access\u{2026}",
            "",
            UiCmd::ConfirmBlock {
                path: path.to_string(),
                name: p.name.clone(),
            },
        );
    }
}

fn group_menu(ui: &mut Ui, g: &Group, d: Option<&Arc<ProcessDetails>>, out: &mut Vec<UiCmd>) {
    ui.set_min_width(220.0);
    ui.label(
        RichText::new(format!("{}  ·  {} processes", g.agg.name, g.members.len()))
            .color(theme::TEXT_WEAK),
    );
    ui.separator();
    item(
        ui,
        out,
        &format!("Terminate all {}", g.members.len()),
        "Del",
        UiCmd::KillGroup(g.id.clone()),
    );
    item(
        ui,
        out,
        "Expand / collapse",
        "",
        UiCmd::ToggleGroup(g.id.clone()),
    );
    item(
        ui,
        out,
        &format!("Live activity of all {}", g.members.len()),
        "",
        UiCmd::LiveActivityGroup(g.id.clone()),
    );
    ui.separator();
    if let Some(path) = d.and_then(|d| d.path.clone()) {
        item(
            ui,
            out,
            "Open file location",
            "",
            UiCmd::OpenLocation(path.clone()),
        );
        item(ui, out, "Properties", "", UiCmd::Properties(path));
    }
    item(
        ui,
        out,
        "Search online",
        "",
        UiCmd::SearchOnline(g.agg.name.to_string()),
    );
    item(
        ui,
        out,
        "Copy name",
        "",
        UiCmd::Copy(g.agg.name.to_string()),
    );
}
