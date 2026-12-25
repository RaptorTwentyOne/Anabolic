// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Top-level application state and layout.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anabolic_core::actions::{Action, ActionRunner, Outcome, Target};
use anabolic_core::handles::{FindReport, FoundHandle, InspectRequest, Inspection, Inspector};
use anabolic_core::hardening::{self, HardeningItem};
use anabolic_core::recorder::RecorderConfig;
use anabolic_core::services::{ServiceEvent, ServiceOp};
use anabolic_core::startup::StartupEvent;
use anabolic_core::{
    Collector, CollectorConfig, Command, InfoLevel, ProcKey, ProcState, ProcessInfo, Snapshot,
};
use crossbeam_channel::Receiver;
use eframe::egui::{self, Align, Frame, Key, Layout, Margin, Modifiers, RichText, TextEdit};

use crate::details::{self, DetailTab, HandleView, ModuleView};
use crate::dialogs::{
    AffinityChoice, AffinityDialog, ConfirmChoice, ConfirmDialog, KillChoice, KillDialog, Toasts,
};
use crate::fmt;
use crate::icons::IconCache;
use crate::perf::{self, PerfView, ZombieView};
use crate::proc_table::{self, ProcTable, UiCmd};
use crate::settings::{Col, GraphSpan, Settings, Tab, View};
use crate::theme;
use crate::tree::{self, Details};
use crate::widgets;

mod chrome;
mod commands;
mod exits;
mod inspect;
pub(crate) mod mcp;
mod places;
#[cfg(windows)]
mod sessions;
mod settings_page;
mod update;
mod window;

const INTERVALS: [(u64, &str); 6] = [
    (250, "0.25 s"),
    (500, "0.5 s"),
    (1000, "1 s"),
    (2000, "2 s"),
    (5000, "5 s"),
    (10000, "10 s"),
];

/// This program's path, for what starts it again (Explorer's menu).
#[cfg(windows)]
pub(crate) fn own_exe() -> Option<String> {
    std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
}

/// What a start does about Explorer's menu: whether it is on, and whether
/// it is to be pointed at this program. The menu belongs to the Anabolic
/// that started last. It follows when Anabolic moved (an update, a new
/// folder); and one that is there without these settings knowing (they
/// were lost, or a copy with settings of its own put it there) is cared
/// for like any other, so that it never runs a program that is gone.
#[cfg(windows)]
fn menu_care(wanted: bool, registered: Option<&str>, own: &str) -> (bool, bool) {
    let on = wanted || registered.is_some();
    let here = registered.is_some_and(|exe| exe.eq_ignore_ascii_case(own));
    (on, on && !here)
}

/// The names listed under Skip in the Find window.
fn skip_names(list: &str) -> Vec<String> {
    list.split(',')
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

/// A search for `query` among the handles: wherever it starts (the Find
/// window, Explorer's menu, a link), it leaves alone what is listed under
/// Skip, and anti-cheat software always.
fn find_request(query: String, skip: &str) -> InspectRequest {
    InspectRequest::FindHandles {
        query,
        exclude: skip_names(skip),
        never: crate::gamemode::anti_cheat(),
    }
}

/// What a confirmation dialog is guarding.
enum Pending {
    ResolveNames(ProcKey),
    LoadModules(ProcKey),
    MemoryMap(ProcKey),
    Purge(anabolic_core::memtools::Purge),
    KernelDump,
    Interrupts {
        id: String,
        change: anabolic_core::interrupts::Change,
    },
    Hosts(String),
    DriverPackages(Vec<String>),
    WaitChain(ProcKey),
    CloseHandle(FoundHandle),
    CloseHandles {
        pid: u32,
        process: Arc<str>,
        handles: Vec<u64>,
        what: String,
    },
    EndThread(ProcKey, u32),
    Stack(ProcKey, u32),
    WaitChainFrom(ProcKey, u32),
    Dump(ProcKey, anabolic_core::dump::DumpKind),
    Block(String),
    /// Stop (or restart) a service and the services depending on it.
    ServiceWithDependents {
        name: Arc<str>,
        display: Arc<str>,
        op: anabolic_core::services::ServiceOp,
    },
}

/// What to do about a failure, from what the system said; None when there
/// is nothing useful to add.
fn next_step(message: &str, elevated: bool) -> Option<String> {
    let m = message.to_lowercase();
    let says = |what: &str| m.contains(what);
    let denied = says("access is denied")
        || says("required privilege is not held")
        || says("not permitted")
        || says("permission denied");
    let step = if denied {
        if elevated && cfg!(windows) {
            "Windows or a security program protects it; its details (General) say what Anabolic can tell."
        } else if elevated {
            "The system or a security policy protects it; its details (General) say what Anabolic can tell."
        } else {
            crate::platform::ELEVATE_AND_RETRY
        }
    } else if says("parameter is incorrect")
        || says("has exited")
        || says("no longer")
        || says("no such process")
    {
        "It has probably exited already; the list catches up on the next refresh."
    } else if says("being used by another process") || says("clipboard") {
        "Another program is holding it; try again in a moment."
    } else if says("cannot find the file") || says("cannot find the path") {
        "The file has been moved or deleted since it was loaded."
    } else if says("not supported") {
        if cfg!(windows) {
            "This Windows version does not offer it."
        } else {
            "This kernel does not offer it."
        }
    } else {
        return None;
    };
    Some(step.to_string())
}

/// The "find handles" window.
#[derive(Default)]
struct FindView {
    open: bool,
    /// Put the cursor in the query field on the next frame.
    focus: bool,
    query: String,
    pending: bool,
    report: Option<Arc<FindReport>>,
}

/// RAM or commit is nearly exhausted; who is responsible.
struct MemoryAlert {
    what: &'static str,
    pct: f64,
    /// Biggest executable: name, bytes, process count.
    app: Option<(Arc<str>, u64, usize)>,
    /// Biggest single process.
    process: Option<(ProcKey, Arc<str>, u64)>,
}

pub struct App {
    collector: Collector,
    actions: ActionRunner,
    outcomes: Receiver<Outcome>,
    inspector: Inspector,
    inspections: Receiver<Inspection>,
    snapshot: Arc<Snapshot>,
    details: Details,
    icons: IconCache,
    table: ProcTable,
    settings: Settings,
    paused: bool,
    detail_tab: DetailTab,
    /// A thread the CPU view asked to show, and whether it was scrolled to.
    focus_thread: Option<(u32, bool)>,
    handle_view: HandleView,
    perf_view: PerfView,
    history: crate::history_page::HistoryPage,
    wait_view: crate::details::WaitView,
    end_view: crate::details::EndView,
    panes: crate::panes::Panes,
    tables: crate::table::DetailTables,
    rules_page: crate::rules::RulesPage,
    rule_engine: crate::rules::Engine,
    services: crate::services_page::ServicesPage,
    service_watch: anabolic_core::services::ServiceWatch,
    service_events: Receiver<anabolic_core::services::ServiceEvent>,
    /// When the service list was last asked for.
    services_at: Option<Instant>,
    startup: crate::startup_page::StartupPage,
    space: crate::space_page::SpacePage,
    /// The drives' health, read now and then in the background.
    disk_health: crate::disk_health::DiskHealth,
    /// The Crashes page, read now and then for the Overview too.
    crashes: crate::crashes_page::CrashesView,
    /// The Performance page's devices, read now and then for the Overview.
    devices: crate::devices_view::DevicesView,
    /// What costs speed, read now and then for the Overview.
    checkup: crate::checkup_view::CheckupView,
    /// The virtual machines, read while a page shows them.
    vms: crate::vms_view::VmsView,
    /// What keeps the PC awake, read while its page shows.
    awake: crate::awake_view::AwakeView,
    /// The process details' profiler.
    profile_view: crate::details::ProfileView,
    memory_view: crate::details::MemoryView,
    history_view: crate::details::HistoryView,
    startup_watch: anabolic_core::startup::StartupWatch,
    startup_events: Receiver<StartupEvent>,
    /// When the startup entries were last read.
    startup_at: Option<Instant>,
    stutters: crate::stutters_page::StuttersPage,
    /// Processes whose handles, memory or threads keep climbing.
    growth: anabolic_core::growth::Growth,
    /// Command lines, kept after their processes exit: a parent that is
    /// gone is still described in "Started by".
    cmdlines: HashMap<ProcKey, Arc<str>>,
    /// The collector's snapshot last pruned against.
    pruned_seq: u64,
    /// The monitor a full-screen game filled at startup: the window moves
    /// off it once it exists.
    #[cfg(windows)]
    avoid_monitor: Option<isize>,
    /// The window's monitor was last checked (one unplugged or switched
    /// off strands a window).
    #[cfg(windows)]
    placed_at: Instant,
    /// The monitors, read on a thread of their own while their view is open.
    displays: Option<Arc<Vec<anabolic_core::displays::Display>>>,
    displays_rx: Option<Receiver<Vec<anabolic_core::displays::Display>>>,
    displays_at: Option<Instant>,
    /// What draws the window: the GPU, or Windows' software renderer.
    renderer: Option<String>,
    game_mode: crate::gamemode::GameMode,
    /// The game in front, read once a refresh.
    front_game: Option<(ProcKey, Arc<str>)>,
    front_seq: u64,
    /// Recording games' sessions by themselves.
    #[cfg(windows)]
    session_watch: crate::session_watch::SessionWatch,
    /// Where sessions are kept.
    #[cfg(windows)]
    sessions_dir: Option<std::path::PathBuf>,
    /// The number of the last recording's ending that was taken in.
    #[cfg(windows)]
    session_told: u64,
    standby: crate::standby::Cleaner,
    /// A VirusTotal key being typed into Settings.
    vt_key: String,
    /// The upload limits last asked of Windows.
    uploads: Vec<(String, u64)>,
    /// Frame and DPC tracing are on.
    stutters_traced: bool,
    network: crate::network_page::NetworkPage,
    /// Recording what a program does, step by step.
    activity: crate::activity_page::ActivityPage,
    /// Every connection is being published (the Network page is open).
    network_watched: bool,
    /// Logical processor shown in detail on the CPU view.
    perf_core: Option<usize>,
    /// Context switch tracing is on (only while the CPU view is visible).
    cores_traced: bool,
    disks_traced: bool,
    hardware: anabolic_core::hwinfo::HardwareInfo,
    zombie_view: ZombieView,
    kill_dialog: Option<KillDialog>,
    affinity_dialog: Option<AffinityDialog>,
    /// The CPU and memory limits as last shown (see `limits::publish`),
    /// and the one being set.
    limits_seen: Option<u64>,
    limit_dialog: Option<crate::limits::LimitDialog>,
    /// A new service, a service's properties, or deleting one.
    service_dialog: Option<crate::services_edit::ServiceDialog>,
    /// A question waiting for an answer, and what to do on yes.
    confirm: Option<(ConfirmDialog, Pending)>,
    module_view: ModuleView,
    find: FindView,
    toasts: Toasts,
    alert: Option<MemoryAlert>,
    alert_dismissed: bool,
    /// A graphics card whose own memory is full.
    vram: crate::vram_alert::VramAlert,
    elevated: bool,
    hardening: Vec<HardeningItem>,
    cpu_name: String,
    started: Instant,
    ui_time: Duration,
    stalls: crate::stalls::Stalls,
    /// The logo mark beside the wordmark in the rail.
    mark: egui::TextureHandle,
    /// The title bar has been painted to match (tries until the window exists).
    #[cfg(windows)]
    title_bar_styled: bool,
    pinned: Option<Result<u64, String>>,
    focus_search: bool,
    /// The hotkey held from Windows, the choice it was asked for, and why
    /// Windows refused it. A `--new` instance leaves it to the first one.
    hotkey: Option<anabolic_core::hotkey::Hotkey>,
    hotkey_for: Option<crate::settings::Hotkey>,
    hotkey_error: Option<String>,
    serves_hotkey: bool,
    /// The MCP server and what it reported, for the MCP page.
    mcp: mcp::McpState,
    /// "Restart as admin" is waiting on the UAC prompt.
    relaunching: bool,
    /// `--pid N` on the command line: select it once it shows up.
    pending_pid: Option<u32>,
    /// `--waits`: analyze the wait chain of `--pid` once it shows up (the
    /// person who typed the flag asked for it; no dialog).
    pending_waits: bool,
    /// `--notify-exit`: tell when `--pid` exits (tests).
    pending_notify_exit: bool,
    /// `--limit`: open the limit dialog on `--pid` (tests).
    pending_limit: bool,
    /// `--pane [NAME]`: once `--pid` is selected, open the side pane of the
    /// detail tab on its first thread, the module NAME, or the first handle
    /// of type NAME. `--stack` also reads that thread's call stack. Both
    /// skip the dialogs: the person who typed them asked.
    pending_pane: Option<String>,
    pending_stack: bool,
    /// The shortcuts and colours page (F1).
    help_open: bool,
    /// Ctrl+K: find a page, a program or a service by typing.
    palette: Option<crate::palette::Palette>,
    /// `--palette TEXT`: open it with TEXT typed, once there is a snapshot
    /// (tests).
    pending_palette: Option<String>,
    /// What changed since the version that ran last: shown until closed.
    whats_new: Vec<crate::whats_new::Release>,
    /// The notification area icon, while closing hides the window.
    tray: Option<crate::tray::Tray>,
    /// The icon could not be made at all.
    tray_failed: bool,
    /// Since when the icon has not been in the notification area.
    icon_away: Option<Instant>,
    /// Whether Anabolic starts at sign-in; None until known, and while a
    /// change is on its way.
    sign_in: Option<anabolic_core::signin::SignIn>,
    /// `--tray`: started hidden, so the icon is needed this session.
    start_in_tray: bool,
    /// The window is closed into the notification area.
    hidden: bool,
    /// `--tray`: the first frame hides the window again. eframe shows it
    /// once that frame is drawn, however it was built, and carries out the
    /// frame's commands after that, before anything reaches the screen.
    hide_first_frame: bool,
    /// Quit was chosen: let the close through.
    quitting: bool,
    /// The first hide this session explained itself.
    told_hidden: bool,
    /// The memory alert was active at the last check (notify on its start).
    alert_seen: bool,
    tip_at: Instant,
    /// Started with command line overrides: do not persist settings.
    session_only: bool,
    /// New releases: checked for, installed, announced.
    update: update::UpdateState,
    /// Back and forward.
    places: places::Places,
    overview: crate::overview_page::OverviewPage,
    /// Programs running in many copies, as of the last snapshot.
    runaways: Vec<crate::runaway::Runaway>,
    /// Runaways whose bar was closed: not shown again while they last.
    runaways_hidden: Vec<crate::runaway::Runaway>,
    /// Runaways a notification told about while the window was closed.
    runaways_told: Vec<crate::runaway::Runaway>,
    /// The Run new task window, while open.
    run_dialog: Option<crate::dialogs::RunDialog>,
    /// Processes to tell about when they exit.
    exit_watch: exits::ExitWatch,
    /// A port and its name being typed into Settings.
    port_entry: (String, String),
    /// The window is a Wayland one: closing into the notification area
    /// closes it (see `windowless`).
    #[cfg(target_os = "linux")]
    wayland: bool,
    /// The window closed into the notification area: Anabolic goes on
    /// without one until it is asked for.
    #[cfg(target_os = "linux")]
    away: bool,
    /// The window's context: for saving egui's memory, and on Linux for
    /// running without the window.
    ctx: egui::Context,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        hardening: Vec<HardeningItem>,
        elevated: bool,
        #[cfg_attr(not(windows), allow(unused_variables))] avoid_monitor: Option<isize>,
    ) -> Self {
        theme::apply(&cc.egui_ctx);
        #[cfg(target_os = "linux")]
        crate::windowless::attach(&cc.egui_ctx);
        #[cfg(windows)]
        crate::session::watch(&cc.egui_ctx);
        let stored: Option<Settings> = cc
            .storage
            .and_then(|s| eframe::get_value(s, eframe::APP_KEY));
        // A first start has nothing to compare with: everything is new.
        let whats_new = match &stored {
            Some(s) => {
                crate::whats_new::since(s.last_version.as_deref(), env!("CARGO_PKG_VERSION"))
            }
            None => Vec::new(),
        };
        let mut settings = stored.unwrap_or_default();
        settings.last_version = Some(env!("CARGO_PKG_VERSION").to_string());
        settings.sanitize();
        // Command line overrides apply to this session only; with any of them
        // present nothing is saved, so the stored preferences stay intact.
        let args: Vec<String> = std::env::args().collect();
        let value = |flag: &str| {
            args.iter()
                .position(|a| a == flag)
                .and_then(|i| args.get(i + 1))
                .map(String::as_str)
        };
        // Only flags that change what is shown make a session "session only".
        let session_only = args.iter().any(|a| {
            matches!(
                a.as_str(),
                "--view"
                    | "--sort"
                    | "--pid"
                    | "--handles"
                    | "--perf"
                    | "--history"
                    | "--rule"
                    | "--core"
                    | "--alert"
                    | "--zombies"
                    | "--tab"
                    | "--find"
                    | "--filter"
                    | "--search"
                    | "--quick"
                    | "--app"
                    | "--detail-sort"
                    | "--services"
                    | "--service"
                    | "--service-new"
                    | "--service-edit"
                    | "--service-delete"
                    | "--startup"
                    | "--boots"
                    | "--crash"
                    | "--stutters"
                    | "--network"
                    | "--activity"
                    | "--space"
                    | "--activity-filter"
                    | "--record"
                    | "--mcp-port"
                    | "--mcp"
                    | "--settings"
                    | "--overview"
                    | "--run"
            )
        });
        if args.iter().any(|a| a == "--history") {
            settings.tab = Tab::History;
        }
        // `--services`, or `--service NAME` with its side pane open.
        let mut services = crate::services_page::ServicesPage::default();
        if args.iter().any(|a| a == "--services") {
            settings.tab = Tab::Services;
        }
        if let Some(name) = value("--service") {
            settings.tab = Tab::Services;
            services.selected = Some(name.into());
        }
        let mut startup = crate::startup_page::StartupPage::default();
        if args.iter().any(|a| a == "--startup") {
            settings.tab = Tab::Startup;
        }
        if args.iter().any(|a| a == "--boots") {
            settings.tab = Tab::Startup;
            startup.show_boots = true;
        }
        if args.iter().any(|a| a == "--autoruns") {
            settings.tab = Tab::Startup;
            startup.show_everything = true;
        }
        // Explorer's menu, when it is there, runs this Anabolic (see
        // `menu_care`). A second Anabolic leaves that to the first, and so
        // does one started with a data folder of its own, as a test is.
        #[cfg(windows)]
        if !args.iter().any(|a| a == "--new")
            && std::env::var_os("ANABOLIC_DATA_DIR").is_none()
            && let Some(exe) = own_exe()
        {
            let registered = anabolic_core::shellmenu::registered();
            let (on, point) = menu_care(settings.explorer_menu, registered.as_deref(), &exe);
            if point {
                let _ = anabolic_core::shellmenu::register(&exe);
            }
            settings.explorer_menu = on;
        }
        let mut devices = crate::devices_view::DevicesView::default();
        devices.interrupts = args.iter().any(|a| a == "--interrupts");
        devices.packages = args.iter().any(|a| a == "--packages");
        if args.iter().any(|a| a == "--stutters") {
            settings.tab = Tab::Stutters;
        }
        let mut crashes = crate::crashes_page::CrashesView::default();
        if args.iter().any(|a| a == "--crashes") {
            settings.tab = Tab::Crashes;
        }
        if args.iter().any(|a| a == "--changes") {
            settings.tab = Tab::Crashes;
            crashes.changes = true;
        }
        if let Some(program) = value("--crash") {
            settings.tab = Tab::Crashes;
            crashes.show_program(program);
            crashes.open_latest = true;
        }
        if args.iter().any(|a| a == "--activity") {
            settings.tab = Tab::Activity;
        }
        if args.iter().any(|a| a == "--mcp") {
            settings.tab = Tab::Mcp;
        }
        // `--space`, or `--space PATH` to scan PATH at once.
        let mut space = crate::space_page::SpacePage::default();
        if let Some(at) = args.iter().position(|a| a == "--space") {
            settings.tab = Tab::Space;
            space.start = args
                .get(at + 1)
                .filter(|a| !a.starts_with("--"))
                .map(std::path::PathBuf::from);
        }
        if args.iter().any(|a| a == "--settings") {
            settings.tab = Tab::Settings;
        }
        if args.iter().any(|a| a == "--overview") {
            settings.tab = Tab::Overview;
        }
        // `--record PID` or `--record all`: record from the start (tests).
        let mut activity = crate::activity_page::ActivityPage::default();
        match value("--record") {
            Some("all") => {
                activity.record_everything();
                settings.tab = Tab::Activity;
            }
            Some(v) => {
                if let Ok(pid) = v.parse::<u32>() {
                    activity.record_pids(&[pid], format!("PID {pid} and what it starts"));
                    settings.tab = Tab::Activity;
                }
            }
            None => {}
        }
        if let Some(text) = value("--activity-filter") {
            activity.set_filter(text);
        }
        // `--mcp-port N [--mcp-token KEY] [--mcp-allow read,trace,...|all]`:
        // the MCP server on for this session (tests). A `--new` instance
        // serves only when given it.
        let mcp_port = value("--mcp-port").and_then(|p| p.parse::<u16>().ok());
        if let Some(port) = mcp_port {
            settings.mcp.enabled = true;
            settings.mcp.port = port;
            settings.mcp.token =
                value("--mcp-token").map_or_else(|| anabolic_core::random_hex(32), str::to_string);
            if let Some(list) = value("--mcp-allow") {
                settings.mcp.allowed = crate::settings::McpKind::parse_list(list);
            }
        }
        let serves_mcp = !args.iter().any(|a| a == "--new") || mcp_port.is_some();
        // `--network [programs|connections|listening|development|destinations|dns]`.
        let mut network = crate::network_page::NetworkPage::default();
        if args.iter().any(|a| a == "--network") {
            use crate::network_page::NetTab;
            settings.tab = Tab::Network;
            network.tab = match value("--network") {
                Some("connections") => NetTab::Connections,
                Some("listening") => NetTab::Listening,
                Some("development") => NetTab::Development,
                Some("destinations") => NetTab::Destinations,
                Some("dns") => NetTab::Lookups,
                Some("quality") => NetTab::Quality,
                Some("hosts") => NetTab::DnsTools,
                Some("wifi") => NetTab::Wifi,
                Some("usage") => NetTab::Usage,
                _ => NetTab::Programs,
            };
        }
        // `--rule NAME`: the rule editor, for that program.
        let mut rules_page = crate::rules::RulesPage::default();
        if let Some(image) = value("--rule") {
            rules_page.new_rule(image, None);
            settings.tab = Tab::Rules;
        }
        let mut perf_view = PerfView::default();
        if args.iter().any(|a| a == "--perf") {
            settings.tab = Tab::Performance;
            match value("--perf") {
                Some("memory") => perf_view = PerfView::Memory,
                Some("disk") => perf_view = PerfView::Disk,
                Some("io") => perf_view = PerfView::Io,
                Some("network") => perf_view = PerfView::Network,
                Some("gpu") => perf_view = PerfView::Gpu(0),
                Some("cpuinfo") => perf_view = PerfView::CpuInfo,
                Some("meminfo") => perf_view = PerfView::MemoryInfo,
                Some("displays") => perf_view = PerfView::Displays,
                Some("devices") => perf_view = PerfView::Devices,
                Some("checkup") => perf_view = PerfView::Checkup,
                Some("sleep") => perf_view = PerfView::Sleep,
                Some("vms") => perf_view = PerfView::Vms,
                Some("sensors") => perf_view = PerfView::Sensors,
                Some(v) if v.starts_with("disk") => {
                    if let Ok(n) = v[4..].parse() {
                        perf_view = PerfView::PhysicalDisk(n);
                    }
                }
                _ => {}
            }
        }
        let perf_core: Option<usize> = value("--core").and_then(|v| v.parse().ok());
        if let Some(pct) = value("--alert").and_then(|v| v.parse::<f32>().ok()) {
            settings.memory_alert_pct = pct.clamp(50.0, 99.0);
        }
        match value("--view") {
            Some("tree") => settings.view = View::Tree,
            Some("list") => settings.view = View::List,
            Some("apps") => settings.view = View::Apps,
            _ => {}
        }
        let sort = match value("--sort") {
            Some("cpu") => Some(Col::Cpu),
            Some("memory") => Some(Col::PrivateWs),
            Some("private") => Some(Col::Private),
            Some("handles") => Some(Col::Handles),
            Some("gpu") => Some(Col::Gpu),
            Some("vram") => Some(Col::GpuMemory),
            Some("net") => Some(Col::Net),
            Some("name") => Some(Col::Name),
            _ => None,
        };
        if let Some(col) = sort {
            settings.sort = col;
            settings.descending = col.default_descending();
        }
        // `--quick cpu,new`: the one-click filters of the process list.
        let mut quick = tree::QuickSet::default();
        for q in value("--quick")
            .unwrap_or_default()
            .split(',')
            .filter_map(tree::Quick::parse)
        {
            quick.toggle(q);
        }
        // `--app NAME`: only that program's processes.
        let only_app: Option<Arc<str>> = value("--app").map(|a| a.to_ascii_lowercase().into());
        if value("--view").is_some()
            || sort.is_some()
            || !quick.is_empty()
            || only_app.is_some()
            || args.iter().any(|a| a == "--pid")
        {
            settings.tab = Tab::Processes;
        }
        let detail_tab = match value("--tab") {
            Some("threads") => DetailTab::Threads,
            Some("waits") => DetailTab::Waits,
            Some("modules") => DetailTab::Modules,
            Some("network") => DetailTab::Network,
            Some("profile") => DetailTab::Profile,
            Some("memory") => DetailTab::Memory,
            Some("history") => DetailTab::History,
            _ if args.iter().any(|a| a == "--handles") => DetailTab::Handles,
            _ => DetailTab::default(),
        };
        let find_query = value("--find").map(str::to_string);
        // `--filter TEXT` and `--detail-sort N[d]`: the detail tab's table.
        let mut tables = crate::table::DetailTables::default();
        let mut handle_view = HandleView::default();
        {
            let filter = value("--filter").unwrap_or_default();
            let sort = value("--detail-sort").and_then(crate::table::TableView::parse_sort);
            let table = match detail_tab {
                DetailTab::Threads => Some(&mut tables.threads),
                DetailTab::Modules => Some(&mut tables.modules),
                DetailTab::Network => Some(&mut tables.network),
                _ => None,
            };
            match table {
                Some(t) => {
                    t.set_filter(filter);
                    if sort.is_some() {
                        t.sort = sort;
                    }
                }
                None => handle_view.set_table(filter, sort),
            }
        }
        let pending_pid = args
            .iter()
            .position(|a| a == "--pid")
            .and_then(|i| args.get(i + 1)?.parse().ok());

        let repaint = cc.egui_ctx.clone();
        let collector = Collector::start(
            CollectorConfig {
                interval: Duration::from_millis(settings.interval_ms),
                recorder: recorder_config(&settings),
                ..Default::default()
            },
            move || crate::repaint(&repaint),
        );
        let mcp_state = mcp::McpState::new(
            &collector,
            &cc.egui_ctx,
            &settings.mcp,
            elevated,
            serves_mcp,
        );
        let repaint = cc.egui_ctx.clone();
        let (actions, outcomes) = ActionRunner::start(move || crate::repaint(&repaint));
        if !settings.blocked.is_empty() {
            actions.run(Action::QueryFirewall(settings.blocked.clone()));
        }
        actions.run(Action::SignIn(None));
        let repaint = cc.egui_ctx.clone();
        let (inspector, inspections) = Inspector::start(move || crate::repaint(&repaint));
        if let Some(query) = &find_query {
            inspector.request(find_request(query.clone(), &settings.find_skip));
        }
        let repaint = cc.egui_ctx.clone();
        let (service_watch, service_events) =
            anabolic_core::services::ServiceWatch::start(move || crate::repaint(&repaint));
        // `--service-new`, `--service-edit NAME`, `--service-delete NAME`:
        // the Services page with its dialog open (screenshots, tests).
        let mut service_dialog = None;
        if args.iter().any(|a| a == "--service-new") {
            settings.tab = Tab::Services;
            service_dialog = Some(crate::services_edit::ServiceDialog::create(elevated));
        }
        for (flag, purpose) in [
            ("--service-edit", crate::services_edit::Purpose::Edit),
            ("--service-delete", crate::services_edit::Purpose::Delete),
        ] {
            if let Some(name) = value(flag) {
                let name: Arc<str> = name.into();
                settings.tab = Tab::Services;
                service_watch.detail(name.clone());
                service_dialog = Some(crate::services_edit::ServiceDialog::open(
                    purpose,
                    name.clone(),
                    name,
                    elevated,
                ));
            }
        }
        let repaint = cc.egui_ctx.clone();
        let (startup_watch, startup_events) =
            anabolic_core::startup::StartupWatch::start(move || crate::repaint(&repaint));
        let mut zombie_view = ZombieView::default();
        if args.iter().any(|a| a == "--zombies") {
            zombie_view.pending = true;
            inspector.request(InspectRequest::Zombies);
        }

        Self {
            snapshot: collector.latest(),
            collector,
            actions,
            outcomes,
            inspector,
            inspections,
            details: HashMap::new(),
            icons: IconCache::default(),
            table: ProcTable {
                dirty: true,
                quick,
                only_app,
                // `--search TEXT`: the process list's filter, as typed.
                filter: value("--search").unwrap_or_default().to_string(),
                ..Default::default()
            },
            settings,
            paused: false,
            detail_tab,
            focus_thread: None,
            handle_view,
            perf_view,
            history: Default::default(),
            wait_view: Default::default(),
            end_view: Default::default(),
            panes: Default::default(),
            tables,
            rules_page,
            rule_engine: Default::default(),
            services,
            service_watch,
            service_events,
            services_at: None,
            startup,
            space,
            disk_health: Default::default(),
            crashes,
            devices,
            checkup: Default::default(),
            vms: Default::default(),
            awake: Default::default(),
            profile_view: Default::default(),
            memory_view: Default::default(),
            history_view: Default::default(),
            startup_watch,
            startup_events,
            startup_at: None,
            stutters: Default::default(),
            stutters_traced: false,
            network,
            network_watched: false,
            activity,
            growth: Default::default(),
            cmdlines: HashMap::new(),
            pruned_seq: 0,
            #[cfg(windows)]
            avoid_monitor,
            #[cfg(windows)]
            placed_at: Instant::now(),
            displays: None,
            displays_rx: None,
            displays_at: None,
            renderer: None,
            game_mode: Default::default(),
            front_game: None,
            front_seq: 0,
            #[cfg(windows)]
            session_watch: Default::default(),
            #[cfg(windows)]
            sessions_dir: crate::data_dir().map(|d| d.join("sessions")),
            #[cfg(windows)]
            session_told: 0,
            standby: Default::default(),
            vt_key: String::new(),
            uploads: Vec::new(),
            zombie_view,
            kill_dialog: None,
            affinity_dialog: None,
            limits_seen: None,
            limit_dialog: None,
            service_dialog,
            confirm: None,
            module_view: ModuleView::default(),
            find: FindView {
                open: find_query.is_some(),
                pending: find_query.is_some(),
                query: find_query.clone().unwrap_or_default(),
                ..Default::default()
            },
            toasts: Toasts::default(),
            alert: None,
            alert_dismissed: false,
            vram: Default::default(),
            elevated,
            hardening,
            cpu_name: anabolic_core::sysinfo::cpu_name().unwrap_or_default(),
            perf_core,
            cores_traced: false,
            disks_traced: false,
            hardware: anabolic_core::hwinfo::hardware_info(),
            started: Instant::now(),
            ui_time: Duration::ZERO,
            stalls: Default::default(),
            mark: mark(&cc.egui_ctx),
            #[cfg(windows)]
            title_bar_styled: false,
            pinned: None,
            focus_search: false,
            pending_pid,
            pending_waits: args.iter().any(|a| a == "--waits"),
            pending_notify_exit: args.iter().any(|a| a == "--notify-exit"),
            pending_limit: args.iter().any(|a| a == "--limit"),
            pending_pane: args.iter().any(|a| a == "--pane").then(|| {
                value("--pane")
                    .filter(|v| !v.starts_with("--"))
                    .unwrap_or_default()
                    .to_string()
            }),
            pending_stack: args.iter().any(|a| a == "--stack"),
            help_open: args.iter().any(|a| a == "--help-page"),
            palette: None,
            pending_palette: args.iter().any(|a| a == "--palette").then(|| {
                value("--palette")
                    .filter(|v| !v.starts_with("--"))
                    .unwrap_or_default()
                    .to_string()
            }),
            whats_new,
            tray: None,
            tray_failed: false,
            icon_away: None,
            sign_in: None,
            start_in_tray: args.iter().any(|a| a == "--tray"),
            hidden: args.iter().any(|a| a == "--tray"),
            #[cfg(windows)]
            hide_first_frame: args.iter().any(|a| a == "--tray"),
            // A Wayland window cannot be hidden: it closes (see `logic`).
            #[cfg(target_os = "linux")]
            hide_first_frame: args.iter().any(|a| a == "--tray")
                && !crate::windowless::on_wayland(cc),
            quitting: false,
            told_hidden: false,
            alert_seen: false,
            tip_at: Instant::now(),
            hotkey: None,
            hotkey_for: None,
            hotkey_error: None,
            serves_hotkey: !args.iter().any(|a| a == "--new"),
            mcp: mcp_state,
            relaunching: false,
            session_only,
            update: update::UpdateState::new(&cc.egui_ctx),
            places: Default::default(),
            overview: Default::default(),
            runaways: Vec::new(),
            runaways_hidden: Vec::new(),
            runaways_told: Vec::new(),
            run_dialog: args
                .iter()
                .any(|a| a == "--run")
                .then(|| crate::dialogs::RunDialog::new(false)),
            exit_watch: Default::default(),
            port_entry: Default::default(),
            #[cfg(target_os = "linux")]
            wayland: crate::windowless::on_wayland(cc),
            #[cfg(target_os = "linux")]
            away: false,
            ctx: cc.egui_ctx.clone(),
        }
    }

    /// Pulls everything the background threads produced since the last frame.
    fn pump(&mut self, ctx: &egui::Context) {
        let mut new_details = false;
        for e in self.collector.details().try_iter() {
            if let Some(cmd) = &e.details.command_line {
                // prune() forgets those long gone; this only guards
                // against a burst between two of its rounds.
                if self.cmdlines.len() > 20_000 {
                    self.cmdlines.clear();
                }
                self.cmdlines.insert(e.key, cmd.as_str().into());
            }
            self.details.insert(e.key, e.details);
            new_details = true;
        }
        let text_sort = !self.settings.sort.numeric() && self.settings.sort != Col::Name;
        if new_details && (!self.table.filter.trim().is_empty() || text_sort) {
            self.table.dirty = true;
        }

        for outcome in self.outcomes.try_iter() {
            match outcome {
                Outcome::Info(msg) => self.toasts.info(msg),
                Outcome::Error(msg) => {
                    self.relaunching = false;
                    let next = next_step(&msg, self.elevated);
                    self.toasts.error_with(msg, next);
                }
                Outcome::Refused { keys, message } => {
                    // The details explain an elevated refusal at length.
                    let next = (!self.elevated)
                        .then(|| next_step(&message, false))
                        .flatten();
                    self.toasts.error_with(message, next);
                    // The selected one shows why at once.
                    if self.table.selected.is_some_and(|k| keys.contains(&k)) {
                        self.detail_tab = DetailTab::General;
                    }
                    self.end_view.refused.extend(keys);
                }
                Outcome::Relaunched => {
                    // A real quit, not a close into the notification area:
                    // the elevated instance waits for this one to end.
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Outcome::PowerForGame(previous) => match previous {
                    Some((id, name)) => {
                        self.settings.game.replaced_plan = Some(id);
                        self.game_mode
                            .note(format!("Power plan: High performance (was {name})"));
                    }
                    None => self
                        .game_mode
                        .note("Power plan: already a fast one, left as it is"),
                },
                Outcome::Firewall { path, blocked } => {
                    let file = std::path::Path::new(&path)
                        .file_name()
                        .map_or(path.clone(), |f| f.to_string_lossy().into_owned());
                    self.settings
                        .blocked
                        .retain(|b| !b.eq_ignore_ascii_case(&path));
                    if blocked {
                        self.settings.blocked.push(path);
                        self.toasts
                            .info(format!("{file} is blocked from the network"));
                    } else {
                        self.toasts
                            .info(format!("{file} can use the network again"));
                    }
                }
                Outcome::StillBlocked(paths) => self.settings.blocked = paths,
                Outcome::Limits(applied) => {
                    let snap = &self.snapshot;
                    let names = |k| snap.find(k).map(|p| p.name.clone());
                    for (text, failed) in crate::limits::told(&applied, names) {
                        if failed {
                            self.toasts.error(text);
                        } else {
                            self.toasts.info(text);
                        }
                    }
                }
                Outcome::Browsed(path) => {
                    if let Some(dialog) = &mut self.service_dialog
                        && let Some(field) = dialog.browsing.take()
                    {
                        if let Some(path) = path {
                            dialog.fill(field, path);
                        }
                    } else if let Some(dialog) = &mut self.run_dialog {
                        dialog.browsing = false;
                        dialog.focus = true;
                        if let Some(path) = path {
                            dialog.line = if path.contains(' ') {
                                format!("\"{path}\"")
                            } else {
                                path
                            };
                        }
                    }
                }
                Outcome::SignIn { state, error } => {
                    self.sign_in = Some(state);
                    if let Some(e) = error {
                        self.toasts.error(e);
                    }
                }
                Outcome::PowerRestored(name) => {
                    self.settings.game.replaced_plan = None;
                    self.game_mode.note(match name {
                        Some(name) => format!("Power plan: {name} again"),
                        None => "Power plan: changed meanwhile, left as it is".into(),
                    });
                }
                Outcome::Dumped {
                    target,
                    kind,
                    report,
                } => {
                    let frozen = if report.cloned {
                        ""
                    } else {
                        "  It was paused while the file was written."
                    };
                    self.toasts.info_with(
                        format!(
                            "Wrote a {} dump of {} ({}) in {}: {}{frozen}",
                            kind.label(),
                            target.name,
                            fmt::bytes(report.bytes),
                            fmt::millis(report.took),
                            report.path.display()
                        ),
                        "Show in folder",
                        UiCmd::OpenLocation(report.path.to_string_lossy().into_owned()),
                    );
                }
                Outcome::KernelDumped(dump) => {
                    self.toasts.info_with(
                        format!(
                            "Wrote a live kernel dump ({}) in {}: {}",
                            fmt::bytes(dump.bytes),
                            fmt::millis(dump.took),
                            dump.path.display()
                        ),
                        "Show in folder",
                        UiCmd::OpenLocation(dump.path.to_string_lossy().into_owned()),
                    );
                }
                Outcome::Affinity {
                    target,
                    process_mask,
                    system_mask,
                } => {
                    self.affinity_dialog = Some(AffinityDialog {
                        target,
                        mask: process_mask,
                        system_mask,
                    });
                }
            }
        }

        for inspection in self.inspections.try_iter() {
            match inspection {
                Inspection::Handles(report) => self.handle_view.set_report(report),
                Inspection::Modules(report) => {
                    self.module_view.pending = None;
                    self.module_view.report = Some(report);
                }
                Inspection::WhyAlive { key, report } => {
                    if self.end_view.pending == Some(key) {
                        self.end_view.pending = None;
                    }
                    match report {
                        Ok(report) => {
                            self.end_view.report = Some((report, std::time::Instant::now()));
                            self.end_view.error = None;
                        }
                        Err(e) => self.end_view.error = Some((key, e)),
                    }
                }
                Inspection::Stack { key, tid, report } => {
                    if self.panes.stack_pending == Some((key, tid)) {
                        self.panes.stack_pending = None;
                    }
                    match report {
                        Ok(report) => {
                            self.panes.stack = Some(report);
                            self.panes.stack_error = None;
                        }
                        Err(e) => self.panes.stack_error = Some(((key, tid), e)),
                    }
                }
                Inspection::FileFacts { path, facts } => {
                    if self.panes.facts_pending.as_ref() == Some(&path) {
                        self.panes.facts_pending = None;
                    }
                    self.panes.facts.insert(path, facts);
                }
                Inspection::Holders {
                    key,
                    object,
                    holders,
                } => {
                    if self.panes.holders_pending == Some((key, object)) {
                        self.panes.holders_pending = None;
                    }
                    self.panes.holders = Some((key, object, holders));
                }
                Inspection::WaitProgress { key, done, total } => {
                    if self.wait_view.pending == Some(key) {
                        self.wait_view.progress = Some((done, total));
                    }
                }
                Inspection::WaitChain { key, report } => {
                    if self.wait_view.pending == Some(key) {
                        self.wait_view.pending = None;
                        self.wait_view.progress = None;
                    }
                    match report {
                        Ok(report) => {
                            self.wait_view.report = Some(report);
                            self.wait_view.error = None;
                        }
                        Err(e) => self.wait_view.error = Some((key, e)),
                    }
                }
                Inspection::Found(report) => {
                    self.find.pending = false;
                    self.find.report = Some(report);
                }
                Inspection::Zombies(report) => {
                    self.zombie_view.report = Some(report);
                    self.zombie_view.pending = false;
                }
                Inspection::Failed { key, what, error } => {
                    match key {
                        Some(_) => {
                            self.handle_view.pending = None;
                            self.handle_view.error = Some(error.clone());
                        }
                        None => {
                            self.zombie_view.pending = false;
                            self.find.pending = false;
                        }
                    }
                    let next = next_step(&error, self.elevated);
                    self.toasts
                        .error_with(format!("Could not inspect {what}: {error}"), next);
                }
            }
        }

        for event in self.startup_events.try_iter() {
            match event {
                StartupEvent::List(list) => self.startup.list = Some(list),
                StartupEvent::Done(result) => {
                    self.startup.busy = false;
                    match result {
                        Ok(text) => self.toasts.info(text),
                        Err(text) => {
                            let next = next_step(&text, self.elevated);
                            self.toasts.error_with(text, next);
                        }
                    }
                }
            }
        }
        let service_events: Vec<ServiceEvent> = self.service_events.try_iter().collect();
        for event in service_events {
            match event {
                ServiceEvent::List(list) => self.services.list = Some(list),
                ServiceEvent::Done {
                    name,
                    op,
                    result,
                    dependents,
                } => {
                    self.services.busy.remove(&name);
                    match result {
                        Ok(text) => self.toasts.info(text),
                        // Others stand in the way: ask about them.
                        Err(_) if !dependents.is_empty() => {
                            let display = self
                                .services
                                .list
                                .as_ref()
                                .and_then(|l| l.services.iter().find(|s| s.name == name))
                                .map_or_else(|| name.clone(), |s| s.display.clone());
                            let restart = matches!(op, ServiceOp::Restart { .. });
                            let dialog = ConfirmDialog {
                                title: format!(
                                    "{} {display} and what depends on it?",
                                    if restart { "Restart" } else { "Stop" }
                                ),
                                lines: vec![
                                    format!(
                                        "These running services need {display} and stop with it{}:",
                                        if restart { ", then start again" } else { "" }
                                    ),
                                    dependents.join(", "),
                                ],
                                confirm: if restart {
                                    "Restart them all".into()
                                } else {
                                    "Stop them all".into()
                                },
                            };
                            let op = if restart {
                                ServiceOp::Restart { dependents: true }
                            } else {
                                ServiceOp::Stop { dependents: true }
                            };
                            self.confirm = Some((
                                dialog,
                                Pending::ServiceWithDependents { name, display, op },
                            ));
                        }
                        Err(text) => {
                            let next = next_step(&text, self.elevated);
                            self.toasts.error_with(text, next);
                        }
                    }
                }
                ServiceEvent::Detail { name, detail } => {
                    if let Some(dialog) = &mut self.service_dialog
                        && dialog.name.as_ref() == Some(&name)
                        && dialog.detail.is_none()
                    {
                        dialog.loaded(detail.map(|d| *d));
                    }
                }
                ServiceEvent::Changed { name, outcome } => self.service_changed(name, outcome),
            }
        }

        let latest = self.collector.latest();
        // Paused or not: what arrives for new processes meanwhile must not
        // pile up.
        if latest.seq != self.pruned_seq && latest.seq.is_multiple_of(30) {
            self.pruned_seq = latest.seq;
            self.prune(&latest);
        }
        if !self.paused && latest.seq != self.snapshot.seq {
            self.snapshot = latest;
            self.table.dirty = true;
            self.update_alert();
            self.update_vram();
            self.update_runaways();
            // Wait for the second sample, when CPU figures (and thus the sort) settle.
            if let Some(pid) = self.pending_pid
                && self.snapshot.seq >= 2
                && let Some(p) = self
                    .snapshot
                    .processes
                    .iter()
                    .find(|p| p.pid == pid && p.state != ProcState::Exited)
            {
                let key = p.key;
                self.pending_pid = None;
                self.go_to(key);
                if std::mem::take(&mut self.pending_waits) {
                    self.analyze_waits(key);
                }
                if std::mem::take(&mut self.pending_notify_exit) {
                    self.notify_exit(key, true);
                }
                if std::mem::take(&mut self.pending_limit) {
                    self.handle(vec![UiCmd::LimitDialog(key)]);
                }
            }
        }
        if self.pending_pane.is_some() && self.pending_pid.is_none() {
            self.open_pending_pane();
        }
        // Nobody sees the table while the window is closed.
        if self.table.dirty && !self.hidden {
            self.table
                .rebuild(&self.snapshot, &self.details, &self.settings);
        }
    }

    /// Does what a rule's watch that fired asks for.
    fn respond(&mut self, f: crate::rules::Fired) {
        use crate::rules::Response;
        let dump = |kind: crate::rules::Dump, then_end: bool| {
            crate::data_dir().map(|d| Action::Dump {
                target: f.target.clone(),
                kind: kind.kind(),
                dir: d.join("dumps"),
                secrets: self.settings.dump_sign_in_secrets,
                then_end,
            })
        };
        let action = match f.response {
            Response::Tell => None,
            Response::End => Some(Action::Terminate(vec![f.target.clone()])),
            Response::Dump(kind) => dump(kind, false),
            // Nowhere to write it: ended all the same.
            Response::DumpThenEnd(kind) => {
                dump(kind, true).or_else(|| Some(Action::Terminate(vec![f.target.clone()])))
            }
        };
        if let Some(action) = action {
            self.actions.run(action);
        }
    }

    /// Forgets details, collapse state and icons of processes long gone:
    /// gone from both the view (`self.snapshot`, frozen while paused) and
    /// the collector's latest.
    fn prune(&mut self, latest: &anabolic_core::Snapshot) {
        let (shown, latest) = (&self.snapshot, latest);
        let alive = |k: ProcKey| shown.find(k).is_some() || latest.find(k).is_some();
        self.details.retain(|k, _| alive(*k));
        // A command line outlives its process for ten minutes, as long as
        // the Overview lists the latest starts. A build starts hundreds a
        // minute, each with kilobytes of options.
        let lately = anabolic_core::sysinfo::now_filetime() - 600 * 10_000_000;
        self.cmdlines
            .retain(|k, _| k.create_time >= lately || alive(*k));
        self.table.collapsed.retain(|k| alive(*k));
        let live: HashSet<u64> = self
            .details
            .values()
            .filter_map(|d| d.icon.as_ref().map(|i| i.id))
            .collect();
        self.icons.retain(|id| live.contains(&id));
        // A process' own limit goes with it.
        anabolic_core::limits::forget_gone(|k| {
            latest.find(k).is_some_and(|p| p.state != ProcState::Exited)
        });
    }

    fn update_alert(&mut self) {
        let m = &self.snapshot.system.memory;
        let ram = m.used() as f64 * 100.0 / m.total.max(1) as f64;
        // Without an enforced limit (Linux, as usual) commit is no pressure.
        let commit = if m.commit_limit > 0 {
            m.commit as f64 * 100.0 / m.commit_limit as f64
        } else {
            0.0
        };
        let threshold = self.settings.memory_alert_pct as f64;
        let peak = ram.max(commit);
        // A little hysteresis so the banner does not flicker around the line.
        let active = if self.alert.is_some() {
            peak >= threshold - 3.0
        } else {
            peak >= threshold
        };
        if !active {
            self.alert = None;
            self.alert_dismissed = false;
            return;
        }
        let (what, pct, metric): (_, _, fn(&ProcessInfo) -> u64) = if ram >= commit {
            ("RAM", ram, |p| p.private_working_set)
        } else {
            ("Commit", commit, |p| p.private_bytes)
        };
        let live = self.snapshot.processes.iter().filter(|p| {
            p.state != ProcState::Exited && !p.is_pseudo() && !crate::platform::system_pid(p.pid)
        });
        let mut apps: HashMap<String, (Arc<str>, u64, usize)> = HashMap::new();
        let mut process: Option<(ProcKey, Arc<str>, u64)> = None;
        for p in live {
            let bytes = metric(p);
            let app = apps
                .entry(p.name.to_ascii_lowercase())
                .or_insert_with(|| (p.name.clone(), 0, 0));
            app.1 += bytes;
            app.2 += 1;
            if process.as_ref().is_none_or(|(_, _, b)| bytes > *b) {
                process = Some((p.key, p.name.clone(), bytes));
            }
        }
        let app = apps.into_values().max_by_key(|a| a.1);
        self.alert = Some(MemoryAlert {
            what,
            pct,
            app,
            process,
        });
    }

    /// Whether a graphics card's own memory is full, and who is short.
    fn update_vram(&mut self) {
        let full = if self.settings.vram_alert {
            anabolic_core::vram::full(&self.snapshot, self.vram.is_full())
        } else {
            None
        };
        // A made-up one, for trying the notice without filling a card.
        #[cfg(debug_assertions)]
        let full = if std::env::var_os("ANABOLIC_TEST_VRAM").is_some() {
            crate::vram_alert::sample(&self.snapshot)
        } else {
            full
        };
        self.vram.update(full, Instant::now());
    }

    /// Programs in many copies; a notification for a new one while the
    /// window is closed, the bar while it is open.
    fn update_runaways(&mut self) {
        self.runaways = match self.settings.runaway_at {
            0 => Vec::new(),
            at => crate::runaway::find(&self.snapshot, at, &self.settings.runaway_ignored),
        };
        let runaways = &self.runaways;
        self.runaways_hidden
            .retain(|h| runaways.iter().any(|s| s.same(h)));
        self.runaways_told
            .retain(|t| runaways.iter().any(|s| s.same(t)));
        if !self.hidden {
            self.runaways_told.clone_from(&self.runaways);
            return;
        }
        let Some(tray) = self.tray.as_ref().filter(|t| t.present()) else {
            return;
        };
        for runaway in &self.runaways {
            if !self.runaways_told.iter().any(|t| t.same(runaway)) {
                tray.notify(
                    &format!("{} copies of {}", runaway.copies.len(), runaway.name),
                    &match &runaway.starter {
                        Some((key, name)) => format!(
                            "Started by {name} (PID {}). Open Anabolic to end them.",
                            key.pid
                        ),
                        None => "Their starter has exited. Open Anabolic to end them.".into(),
                    },
                    true,
                );
                self.runaways_told.push(runaway.clone());
            }
        }
    }
}

fn minimized(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().minimized == Some(true))
}

/// The window is up and not minimized.
fn seen(ctx: &egui::Context, frame: &eframe::Frame) -> bool {
    if minimized(ctx) {
        return false;
    }
    #[cfg(windows)]
    return window::on_screen(frame);
    #[cfg(not(windows))]
    {
        let _ = frame;
        true
    }
}

/// The flight recorder's setup; None while the history is off.
fn recorder_config(settings: &Settings) -> Option<RecorderConfig> {
    if !settings.record_history {
        return None;
    }
    Some(RecorderConfig {
        dir: crate::data_dir()?.join("history"),
        keep_days: settings.history_days,
    })
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let _busy = crate::stalls::busy();
        let started = Instant::now();
        self.disk_health.tick(ui.ctx());
        crate::vt::init(ui.ctx());
        self.crashes.tick(ui.ctx());
        // A page counts as shown only on a window someone can see: Windows
        // runs the frames of a minimized window, and of one closed into the
        // notification area, too.
        let seen = seen(ui.ctx(), frame);
        let devices_shown =
            seen && self.settings.tab == Tab::Performance && self.perf_view == PerfView::Devices;
        self.devices.tick(ui.ctx(), devices_shown);
        let quality_shown = self.settings.tab == Tab::Network
            && self.network.tab == crate::network_page::NetTab::Quality;
        self.network.quality.tick(quality_shown);
        let checkup_shown =
            seen && self.settings.tab == Tab::Performance && self.perf_view == PerfView::Checkup;
        self.checkup.tick(ui.ctx(), checkup_shown);
        let awake_shown =
            seen && self.settings.tab == Tab::Performance && self.perf_view == PerfView::Sleep;
        self.awake.tick(ui.ctx(), awake_shown);
        // The virtual machines: on their own page, on the Memory page
        // where one runs, and in the details of a process that is one's.
        let vm_looked_at = (self.settings.tab == Tab::Processes && self.settings.show_details)
            .then_some(self.table.selected)
            .flatten()
            .and_then(|key| self.snapshot.find(key))
            .and_then(anabolic_core::vms::of_process)
            .map(|(which, _)| which);
        let vms_page =
            seen && self.settings.tab == Tab::Performance && self.perf_view == PerfView::Vms;
        let vms_shown = seen
            && (vm_looked_at.is_some()
                || vms_page
                || (self.settings.tab == Tab::Performance
                    && self.perf_view == PerfView::Memory
                    && crate::vms_view::any(&self.snapshot)));
        self.vms.tick(
            ui.ctx(),
            vms_shown,
            vms_page,
            vm_looked_at.as_ref(),
            &self.snapshot,
        );
        crate::bench::frame(ui.ctx(), frame.info().cpu_usage, self.ui_time);
        let page = match self.settings.tab {
            Tab::Overview => "Overview".to_string(),
            Tab::Processes => "Processes".to_string(),
            Tab::Performance => format!("Performance/{:?}", self.perf_view),
            Tab::History => "History".to_string(),
            Tab::Rules => "Rules".to_string(),
            Tab::Services => "Services".to_string(),
            Tab::Startup => "Startup".to_string(),
            Tab::Stutters => "Stutters".to_string(),
            Tab::Crashes => "Crashes".to_string(),
            Tab::Network => "Network".to_string(),
            Tab::Activity => "Activity".to_string(),
            Tab::Space => "Disk space".to_string(),
            Tab::Mcp => "MCP".to_string(),
            Tab::Settings => "Settings".to_string(),
        };
        self.stalls.frame(ui.ctx(), frame.info().cpu_usage, &page);
        // The desktop's own decorations draw Linux windows' title bars.
        #[cfg(windows)]
        if !self.title_bar_styled {
            let rgb = |c: egui::Color32| u32::from_be_bytes([0, c.r(), c.g(), c.b()]);
            self.title_bar_styled =
                anabolic_core::instance::style_title_bar(rgb(theme::PANEL), rgb(theme::BORDER));
        }
        if self.renderer.is_none()
            && let Some(renderer) = match frame.wgpu_render_state() {
                Some(state) => {
                    let info = state.adapter.get_info();
                    Some(if info.device_type == eframe::wgpu::DeviceType::Cpu {
                        if cfg!(windows) {
                            "Windows' software renderer (no graphics driver with Direct3D 12)"
                                .to_string()
                        } else {
                            format!("{} (a software renderer)", info.name)
                        }
                    } else if cfg!(windows) {
                        format!("{} (Direct3D 12)", info.name)
                    } else {
                        format!("{} (Vulkan)", info.name)
                    })
                }
                #[cfg(windows)]
                None => frame
                    .gl()
                    .map(|_| "OpenGL (the graphics driver has no Direct3D 12)".to_string()),
                // The driver's own name for the GPU: "Mesa Intel(R) Graphics",
                // or llvmpipe when Mesa draws without one.
                #[cfg(target_os = "linux")]
                None => frame.gl().map(|gl| {
                    use eframe::glow::HasContext;
                    let name = unsafe { gl.get_parameter_string(eframe::glow::RENDERER) };
                    format!("{name} (OpenGL)")
                }),
            }
        {
            // ANABOLIC_RENDERER_LOG=<file>: say which, for tests.
            if let Some(path) = std::env::var_os("ANABOLIC_RENDERER_LOG") {
                let _ = std::fs::write(path, &renderer);
            }
            self.renderer = Some(renderer);
        }
        let ctx = ui.ctx().clone();
        if std::mem::take(&mut self.hide_first_frame) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            return;
        }
        // eframe runs a hidden window's frames too on Windows, to carry out
        // its commands: nothing is drawn for nobody. (The process list, for
        // one, is not kept up to date then.) A window about to show for the
        // first time is drawn first.
        #[cfg(windows)]
        if self.hidden && !window::on_screen(frame) {
            return;
        }
        // Minimized: the same, nothing to draw.
        if minimized(&ctx) {
            return;
        }
        // On screen: no longer hidden, unless `logic` has just hidden it on
        // a close.
        #[cfg(target_os = "linux")]
        let closing = self.away;
        #[cfg(windows)]
        let closing = false;
        if !(self.hidden && (closing || ctx.input(|i| i.viewport().close_requested()))) {
            self.hidden = false;
        }
        // Just back on screen: the table catches up before it is drawn.
        if self.table.dirty && !self.hidden {
            self.table
                .rebuild(&self.snapshot, &self.details, &self.settings);
        }
        // Names for addresses: what programs looked up, as it comes in.
        self.tables
            .names
            .set_forward(self.snapshot.system.dns_names.clone());
        // The tables' columns, as the settings keep them.
        crate::table::sync(&ctx, &mut self.settings.tables);
        // Every graph reads its time span from here, in samples.
        crate::graph::set_window(self.settings.graph_span.seconds().map_or(0, |s| {
            (s * 1000 / self.settings.interval_ms.max(1)) as usize
        }));

        let mut cmds = Vec::new();
        for r in crate::explorer::drain() {
            cmds.push(match r {
                crate::explorer::Request::Locks(p) => UiCmd::FindText(p),
                crate::explorer::Request::Space(p) => UiCmd::ShowSpace(p.into()),
            });
        }
        self.shortcuts(&ctx, &mut cmds);

        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui, &mut cmds));
        let rail = if self.settings.nav_collapsed {
            48.0
        } else {
            172.0
        };
        egui::Panel::left("nav")
            .exact_size(rail)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(theme::BG)
                    .inner_margin(Margin::symmetric(4, 0)),
            )
            .show(ui, |ui| self.nav_rail(ui));
        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(3.0);
            self.top_bar(ui);
            ui.add_space(1.0);
        });
        if self.alert.is_some() && !self.alert_dismissed {
            egui::Panel::top("memory-alert")
                .frame(
                    Frame::new()
                        .fill(theme::BAD_FILL)
                        .inner_margin(Margin::symmetric(10, 5)),
                )
                .show(ui, |ui| self.alert_bar(ui, &mut cmds));
        }
        if !self.vram.dismissed && self.vram.shown(Instant::now()).is_some() {
            egui::Panel::top("vram-alert")
                .frame(
                    Frame::new()
                        .fill(theme::BAD_FILL)
                        .inner_margin(Margin::symmetric(10, 5)),
                )
                .show(ui, |ui| self.vram_bar(ui, &mut cmds));
        }
        if self.update.bar_wanted() {
            egui::Panel::top("update")
                .frame(
                    Frame::new()
                        .fill(theme::RAISED)
                        .inner_margin(Margin::symmetric(10, 5)),
                )
                .show(ui, |ui| self.update_bar(ui));
        }

        if let Some(runaway) = self.runaway_for_bar().cloned() {
            egui::Panel::top("runaway")
                .frame(
                    Frame::new()
                        .fill(theme::RAISED)
                        .inner_margin(Margin::symmetric(10, 5)),
                )
                .show(ui, |ui| self.runaway_bar(ui, &runaway, &mut cmds));
        }

        match self.settings.tab {
            Tab::Overview => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    let input = crate::overview_page::Inputs {
                        snap: &self.snapshot,
                        details: &self.details,
                        cmdlines: &self.cmdlines,
                        hw: &self.hardware,
                        cpu_name: &self.cpu_name,
                        runaways: &self.runaways,
                        leaks: self.growth.leaks(),
                        memory_alert: self.alert.as_ref().map(|a| (a.what, a.pct)),
                        vram_full: self.vram.shown(Instant::now()),
                        elevated: self.elevated,
                        relaunching: self.relaunching,
                        watched_ports: &self.settings.watched_ports,
                        blocked: &self.settings.blocked,
                        secrets: self.settings.dump_sign_in_secrets,
                        exit_watched: &self.exit_watch.keys(),
                        health: self.disk_health.all(),
                        crashes: self.crashes.crashes().map(|c| c.as_ref()),
                        devices: self.devices.devices().map(|d| d.as_ref()),
                        checkup: self.checkup.checkup().map(|c| c.as_ref()),
                    };
                    crate::overview_page::show(
                        ui,
                        &mut self.overview,
                        &input,
                        &mut self.icons,
                        &mut cmds,
                    );
                });
            }
            Tab::Processes => {
                let group = self
                    .table
                    .selected_group
                    .as_deref()
                    .and_then(|id| self.table.group(id))
                    .cloned();
                if self.settings.show_details && (group.is_some() || self.table.selected.is_some())
                {
                    egui::Panel::bottom("details")
                        .resizable(true)
                        // The side panes of the tabs want room; a stored size wins.
                        .default_size((ui.available_height() * 0.42).max(260.0))
                        .min_size(110.0)
                        .show(ui, |ui| {
                            // Fill the panel whatever the tab holds, so
                            // switching tabs never changes its height.
                            ui.set_min_height(ui.available_height());
                            match (&group, self.table.selected) {
                                (Some(g), _) => details::show_group(
                                    ui,
                                    g,
                                    &self.snapshot,
                                    &self.details,
                                    &mut self.icons,
                                    &mut cmds,
                                ),
                                (None, Some(key)) => details::show(
                                    ui,
                                    &mut self.detail_tab,
                                    key,
                                    &self.snapshot,
                                    &self.details,
                                    &mut self.icons,
                                    &mut self.handle_view,
                                    &mut self.module_view,
                                    &self.panes,
                                    &mut self.tables,
                                    &self.wait_view,
                                    &self.end_view,
                                    &mut self.profile_view,
                                    &mut self.memory_view,
                                    &mut self.history_view,
                                    self.settings.record_history,
                                    &mut self.focus_thread,
                                    &self.services.hosted(key.pid),
                                    &self.growth,
                                    &self.settings.blocked,
                                    &crate::details::Origin {
                                        cmdlines: &self.cmdlines,
                                        services: self.services.list.as_deref(),
                                    },
                                    &self.vms,
                                    &mut cmds,
                                ),
                                (None, None) => {}
                            }
                        });
                }
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    proc_table::quick_bar(ui, &mut self.table, &self.snapshot);
                    ui.add_space(2.0);
                    proc_table::show(
                        ui,
                        &mut self.table,
                        &self.snapshot,
                        &self.details,
                        &mut self.icons,
                        &self.settings,
                        &self.exit_watch.keys(),
                        &mut cmds,
                    );
                });
            }
            Tab::Performance => {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    perf::show(
                        ui,
                        &mut self.perf_view,
                        &mut self.perf_core,
                        &self.snapshot,
                        &self.cpu_name,
                        &self.hardware,
                        &self.zombie_view,
                        self.displays.as_deref().map(Vec::as_slice),
                        &mut self.disk_health,
                        &mut self.devices,
                        &mut self.checkup,
                        &mut self.vms,
                        &mut self.awake,
                        &mut cmds,
                    );
                });
            }
            Tab::Rules => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            crate::gamemode::card(ui, &mut self.settings.game, &self.game_mode);
                            ui.add_space(12.0);
                            #[cfg(windows)]
                            {
                                crate::standby::card(
                                    ui,
                                    &mut self.settings.standby,
                                    &self.standby,
                                    &self.snapshot,
                                );
                                ui.add_space(12.0);
                            }
                            crate::rules::show(
                                ui,
                                &mut self.rules_page,
                                &mut self.settings.rules,
                                &self.snapshot,
                            );
                            crate::rules::blocked_list(ui, &self.settings.blocked, &mut cmds);
                        });
                });
            }
            Tab::Services => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    crate::services_page::show(
                        ui,
                        &mut self.services,
                        &self.snapshot,
                        self.elevated,
                        &mut cmds,
                    );
                });
            }
            Tab::Startup => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    crate::startup_page::show(
                        ui,
                        &mut self.startup,
                        &self.snapshot,
                        &self.details,
                        self.elevated,
                        &mut cmds,
                    );
                });
            }
            Tab::Crashes => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    crate::crashes_page::show(ui, &mut self.crashes, &mut cmds);
                });
            }
            Tab::Stutters => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    crate::stutters_page::show(
                        ui,
                        &mut self.stutters,
                        &self.snapshot,
                        self.elevated,
                        &mut self.settings.watch_stutters,
                        &mut self.settings.record_sessions,
                        self.relaunching,
                        &mut cmds,
                    );
                });
            }
            Tab::Settings => {
                egui::CentralPanel::default_margins().show(ui, |ui| self.settings_page(ui));
            }
            Tab::Mcp => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    crate::mcp_page::show(
                        ui,
                        &mut self.settings.mcp,
                        &mut self.mcp,
                        self.elevated,
                        &mut cmds,
                    );
                });
            }
            Tab::Space => {
                self.space.deleter.owner = window::handle(frame);
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    crate::space_page::show(
                        ui,
                        &mut self.space,
                        &mut self.settings.space,
                        &self.snapshot,
                        self.elevated,
                        &mut cmds,
                    );
                });
            }
            Tab::Activity => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    crate::activity_page::show(
                        ui,
                        &mut self.activity,
                        &self.snapshot,
                        self.elevated,
                        self.relaunching,
                        &mut cmds,
                    );
                });
            }
            Tab::Network => {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    crate::network_page::show(
                        ui,
                        &mut self.network,
                        &self.snapshot,
                        &self.details,
                        &mut self.tables.names,
                        &self.settings.blocked,
                        &self.settings.watched_ports,
                        self.game_mode.game.as_ref().map(|g| g.key.pid),
                        &mut cmds,
                    );
                });
            }
            Tab::History => {
                let recording = self.settings.record_history;
                let days = self.settings.history_days;
                let in_tray = self.settings.close_to_tray;
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            crate::history_page::show(
                                ui,
                                &mut self.history,
                                &self.snapshot,
                                crate::data_dir().map(|d| d.join("history")),
                                recording,
                                days,
                                in_tray,
                                &mut cmds,
                            );
                        });
                });
            }
        }

        self.find_window(&ctx, &mut cmds);
        self.palette_window(&ctx, &mut cmds);
        self.handle(cmds);
        // The service list: every refresh while its page is open; otherwise
        // now and then, for the services a process' details name.
        let every = if self.settings.tab == Tab::Services {
            Duration::from_millis(self.settings.interval_ms.max(1000))
        } else {
            Duration::from_secs(15)
        };
        if self.services_at.is_none_or(|at| at.elapsed() >= every) {
            self.services_at = Some(Instant::now());
            self.service_watch.refresh();
        }
        #[cfg(windows)]
        self.place_window();
        // The monitors: every 5 s while their view is open.
        if let Some(rx) = &self.displays_rx
            && let Ok(list) = rx.try_recv()
        {
            self.displays = Some(Arc::new(list));
            self.displays_rx = None;
        }
        let want = self.settings.tab == Tab::Performance && self.perf_view == PerfView::Displays;
        if want
            && self.displays_rx.is_none()
            && self
                .displays_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
        {
            self.displays_at = Some(Instant::now());
            let (tx, rx) = crossbeam_channel::bounded(1);
            let wake = ctx.clone();
            let _ = std::thread::Builder::new()
                .name("anabolic-displays".into())
                .spawn(move || {
                    let _ = tx.send(anabolic_core::displays::displays());
                    crate::repaint(&wake);
                });
            self.displays_rx = Some(rx);
        }
        // Startup entries change rarely: read on opening the page, then
        // every half minute while it stays open.
        if self.settings.tab == Tab::Startup
            && self
                .startup_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(30))
        {
            self.startup_at = Some(Instant::now());
            self.startup_watch.refresh();
        } else if self.settings.tab != Tab::Startup {
            self.startup_at = None;
        }
        self.dialogs(&ctx);
        crate::help::show(&ctx, &mut self.help_open);
        if !self.whats_new.is_empty() {
            let mut all = false;
            if !crate::whats_new::show(&ctx, &self.whats_new, &mut all) {
                self.whats_new.clear();
            }
            if all {
                self.actions.run(Action::OpenUrl(format!(
                    "{}/releases",
                    env!("CARGO_PKG_REPOSITORY")
                )));
            }
        }
        let mut later = Vec::new();
        self.toasts.show(&ctx, &mut later);
        self.handle(later);
        self.note_place();
        self.maybe_pin();
        #[cfg(debug_assertions)]
        crate::shot::frame(&ctx);
        self.ui_time = started.elapsed();
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let _busy = self.stalls.pass(seen(ctx, frame));
        self.tick(ctx);
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        crate::bench::inject(raw_input);
        #[cfg(debug_assertions)]
        crate::shot::script(_ctx, raw_input);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        #[cfg(debug_assertions)]
        crate::shot::finish();
        // Closed into the notification area: everything goes on.
        #[cfg(target_os = "linux")]
        if self.away() {
            return;
        }
        // Stops the ETW session before the process goes away.
        self.collector.shutdown();
        // Limits last while Anabolic runs, and so do what rules' conditions
        // and game mode changed: put back before it goes, here and now.
        anabolic_core::limits::lift_all();
        if !self.uploads.is_empty() {
            let _ = anabolic_core::qos::sync(&[]);
        }
        let snap = &self.snapshot;
        let back: Vec<Action> = self
            .rule_engine
            .release(snap)
            .into_iter()
            .chain(self.game_mode.release(snap))
            .collect();
        for action in back {
            anabolic_core::actions::perform(action);
        }
        #[cfg(windows)]
        crate::session::done();
    }

    /// egui's memory is saved by `save`, without what changes all the time.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        save_memory(&self.ctx, storage);
        if self.session_only {
            return;
        }
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
    }
}

/// egui's memory, kept where eframe keeps it, less two parts that change
/// with every frame and are not worth keeping: each scroll area's offset
/// and the place of every tooltip and popup ever shown (hundreds after a
/// week). With them it changed between any two saves, so eframe wrote the
/// whole file again every 30 seconds, over a gigabyte a day. Without them
/// it is written when something kept changes: a column's or a panel's
/// width, an open section, the zoom.
fn save_memory(ctx: &egui::Context, storage: &mut dyn eframe::Storage) {
    let mut memory = ctx.memory(|m| m.clone());
    memory.data.remove_by_type::<egui::scroll_area::State>();
    memory.reset_areas();
    // eframe's own key for it, read back when a window opens.
    eframe::set_value(storage, "egui", &memory);
}

impl App {
    /// Runs before every frame, and while the window is closed into the
    /// notification area whenever new data arrives (no frame is drawn
    /// then): what must go on without a window lives here.
    fn tick(&mut self, ctx: &egui::Context) {
        self.pump(ctx);
        // Here, not in `ui`: minimized or hidden, only this runs.
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        self.space
            .tick(self.settings.tab == Tab::Space && !self.hidden && !minimized);
        crate::limits::publish(ctx, &mut self.limits_seen);
        // Rules: standing orders go to the action thread quietly; watches
        // that fire become toasts, or notifications while the window is
        // closed, and may write a dump or end the process.
        let uploads = crate::rules::upload_limits(&self.settings.rules);
        if uploads != self.uploads {
            self.uploads = uploads.clone();
            self.actions.run(Action::UploadLimits(uploads));
        }
        let (actions, fired) = self.rule_engine.step(&self.settings.rules, &self.snapshot);
        for action in actions {
            self.actions.run(Action::Quiet(Box::new(action)));
        }
        for f in fired {
            match self.tray.as_ref().filter(|t| t.present()) {
                Some(tray) if self.hidden => tray.notify("Anabolic rule", &f.text, true),
                _ => self.toasts.error(f.text.clone()),
            }
            self.respond(f);
        }
        // Windows signing out or shutting down: a real quit, from the
        // notification area too.
        #[cfg(windows)]
        if crate::session::ending() && !self.quitting {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            crate::repaint(ctx);
        }
        self.tray_logic(ctx);
        self.exit_logic(ctx);
        self.hotkey_logic(ctx);
        self.update_logic(ctx);
        // Closing hides the window when its icon can bring it back. Here
        // rather than in `ui`: while eframe takes the window for minimized
        // or hidden it runs only `logic`, and a close not cancelled there
        // ends Anabolic, icon and all.
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && self.tray.as_ref().is_some_and(|t| t.present())
            && (self.settings.close_to_tray || self.start_in_tray)
        {
            // Wayland cannot hide a window, only close it: then Anabolic
            // goes on without one (see `windowless`).
            #[cfg(target_os = "linux")]
            let closes = self.wayland;
            #[cfg(windows)]
            let closes = false;
            if !closes {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            #[cfg(target_os = "linux")]
            {
                self.away = closes;
            }
            self.hidden = true;
            if !std::mem::replace(&mut self.told_hidden, true)
                && let Some(tray) = &self.tray
            {
                tray.notify(
                    "Anabolic is still running",
                    "It keeps recording the history and applying your rules. Click the icon to \
                     open it; right-click it to quit.",
                    false,
                );
            }
        }
        self.mcp_logic();
        self.trace_logic();
        // The game in front, asked once a refresh for everyone who acts on
        // it.
        if self.snapshot.seq != self.front_seq {
            self.front_seq = self.snapshot.seq;
            let was = self.front_game.is_some();
            self.front_game =
                crate::gamemode::GameMode::game_in_front(&self.snapshot, &self.settings.rules);
            // Anabolic stands back for it: see `hardening::give_way`.
            if self.front_game.is_some() != was {
                self.collector
                    .send(Command::GiveWay(self.front_game.is_some()));
            }
        }
        #[cfg(windows)]
        self.session_logic(ctx);
        self.stutters.observe(&self.snapshot);
        self.growth.observe(&self.snapshot);
        // A recording goes on with the window closed.
        self.activity.poll(&self.snapshot);
        for action in self.game_mode.step(
            &mut self.settings.game,
            &self.snapshot,
            &self.settings.rules,
        ) {
            self.actions.run(action);
        }
        let s = &self.settings.standby;
        let playing = if self.settings.game.enabled {
            self.game_mode.game.is_some()
        } else {
            s.enabled && s.only_playing && self.front_game.is_some()
        };
        self.standby.step(s, &self.snapshot, playing);
        // `--tray` on Wayland: a window cannot start hidden there, so the
        // first closes at once and Anabolic goes on without it.
        #[cfg(target_os = "linux")]
        if self.wayland
            && self.hidden
            && !self.away
            && self.tray.as_ref().is_some_and(|t| t.present())
        {
            self.away = true;
            self.told_hidden = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

/// The logo mark beside the wordmark in the rail.
fn mark(ctx: &egui::Context) -> egui::TextureHandle {
    ctx.load_texture(
        "anabolic-mark",
        egui::ColorImage::from_rgba_unmultiplied(
            [64, 64],
            include_bytes!("../assets/logo/mark-64.rgba"),
        ),
        egui::TextureOptions::LINEAR,
    )
}

#[cfg(test)]
mod tests {
    use super::next_step;

    #[cfg(windows)]
    #[test]
    fn explorers_menu_is_cared_for_at_a_start() {
        use super::menu_care;
        let own = r"C:\Program Files\Anabolic\anabolic.exe";
        // Off and not there: left so.
        assert_eq!(menu_care(false, None, own), (false, false));
        // On and running this program, however its path is written:
        // nothing to do.
        assert_eq!(menu_care(true, Some(own), own), (true, false));
        assert_eq!(
            menu_care(true, Some(&own.to_uppercase()), own),
            (true, false)
        );
        // On, and Anabolic moved or the menu is gone: put there again.
        assert_eq!(
            menu_care(true, Some(r"D:\Old\anabolic.exe"), own),
            (true, true)
        );
        assert_eq!(menu_care(true, None, own), (true, true));
        // There although the settings say off (they were lost, or another
        // copy put it there): it is on, and runs this Anabolic rather than
        // one that may be gone.
        assert_eq!(
            menu_care(false, Some(r"D:\Gone\anabolic.exe"), own),
            (true, true)
        );
        assert_eq!(menu_care(false, Some(own), own), (true, false));
    }

    #[test]
    fn a_search_leaves_alone_what_is_listed_under_skip() {
        use super::{find_request, skip_names};
        assert_eq!(skip_names(" game.exe ,, avp.exe,"), ["game.exe", "avp.exe"]);
        assert!(skip_names("  ").is_empty());
        let anabolic_core::handles::InspectRequest::FindHandles {
            query,
            exclude,
            never,
        } = find_request("x".into(), "game.exe")
        else {
            panic!("not a search");
        };
        assert_eq!(query, "x");
        assert_eq!(exclude, ["game.exe"]);
        assert!(never.iter().any(|part| part == "easyanticheat"));
    }

    #[test]
    fn failures_say_what_to_do() {
        let denied = "Could not terminate x.exe (12): Access is denied.";
        assert_eq!(
            next_step(denied, false).as_deref(),
            Some(crate::platform::ELEVATE_AND_RETRY)
        );
        assert!(next_step(denied, true).unwrap().contains("protects it"));
        assert!(
            next_step("Could not read: The parameter is incorrect.", true)
                .unwrap()
                .contains("exited")
        );
        assert_eq!(next_step("Something odd happened", true), None);
    }
}
