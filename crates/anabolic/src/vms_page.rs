// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Performance › Virtual machines: the machines that are on, WSL's
//! distributions with what keeps each running and the file each keeps its
//! disk in, Docker's containers with what each uses and what Docker keeps
//! on its disk, and the processes in Linux.

use anabolic_core::Snapshot;
use anabolic_core::sysinfo::now_filetime;
use anabolic_core::vms::{
    self, Container, DiskFile, Distribution, Docker, DockerSpace, LinuxProcess, Place, Stored, Vm,
    VmKind, Vms, Wsl,
};
use eframe::egui::{self, Align, Color32, Label, Rect, RichText, Sense, Ui, vec2};

use crate::proc_table::UiCmd;
use crate::vms_view::{self, VmsView};
use crate::{fmt, theme, widgets};

/// The processes of Linux that show before all are asked for.
const FIRST: usize = 15;
/// The most that show at all: a page draws every row it has.
const MOST: usize = 400;
/// The containers not running that show.
const STOPPED: usize = 6;
/// From how much a disk's file is larger than what Linux uses in it that
/// is worth a word.
const SLACK_WORTH: u64 = 4 << 30;
/// From what share of the last ten seconds programs waiting for memory or
/// for the disk are worth a word, in percent.
const SHORT_OF_MEMORY: f32 = 1.0;
const SHORT_OF_DISK: f32 = 25.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sort {
    #[default]
    Memory,
    Cpu,
}

/// What the page keeps between frames.
#[derive(Default)]
pub struct Page {
    sort: Sort,
    /// All the processes show, not the first few.
    all: bool,
    filter: String,
}

fn weak(text: impl Into<String>) -> RichText {
    RichText::new(text).color(theme::TEXT_WEAK)
}

fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text).color(theme::TEXT_DIM)
}

fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).size(theme::META).color(theme::TEXT_DIM)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The drive a file is on, as "C:". None for one on no drive of its own.
fn drive_of(path: &str) -> Option<String> {
    let mut chars = path.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':')).then(|| format!("{}:", letter.to_ascii_uppercase()))
}

/// The files on Windows' drives that are WSL's and Docker's disks, each
/// once: Docker's may be a distribution's.
fn disk_files(read: &Vms) -> Vec<&DiskFile> {
    let mut files: Vec<&DiskFile> = read
        .wsl
        .iter()
        .flat_map(|wsl| wsl.distributions.iter())
        .filter_map(|d| d.disk.as_ref())
        .collect();
    if let Some(disk) = read.docker.as_ref().and_then(|d| d.disk.as_ref())
        && !files
            .iter()
            .any(|f| f.path.eq_ignore_ascii_case(&disk.path))
    {
        files.push(disk);
    }
    files
}

/// What the machines come to, in a few sentences.
struct Sum {
    on: usize,
    /// Of how many of them the memory is told, and what that is together.
    told: usize,
    held: u64,
    /// What is set aside for them beyond that: what was taken out of
    /// memory and still counts against the commit limit.
    beyond: u64,
    distributions: usize,
    containers: usize,
    /// What WSL's and Docker's disks take, and on which drives.
    wsl_disks: bool,
    docker_disk: bool,
    disks: u64,
    drives: Vec<String>,
}

impl Sum {
    fn of(read: &Vms, snap: &Snapshot) -> Self {
        let on: Vec<&Vm> = read.machines.iter().filter(|m| m.on).collect();
        let held: Vec<u64> = on
            .iter()
            .filter_map(|m| vms::holds(m, &snap.processes))
            .collect();
        let beyond: u64 = on
            .iter()
            .filter_map(|m| vms_view::set_aside(m, snap))
            .map(|(committed, held)| committed - held)
            .sum();
        let files = disk_files(read);
        let mut drives: Vec<String> = files.iter().filter_map(|f| drive_of(&f.path)).collect();
        drives.sort();
        drives.dedup();
        Self {
            on: on.len(),
            told: held.len(),
            held: held.iter().sum(),
            beyond,
            distributions: read.wsl.as_ref().map_or(0, |wsl| {
                wsl.distributions.iter().filter(|d| d.running).count()
            }),
            containers: read
                .docker
                .as_ref()
                .map_or(0, |d| d.containers.len() + d.more),
            wsl_disks: read
                .wsl
                .as_ref()
                .is_some_and(|wsl| wsl.distributions.iter().any(|d| d.disk.is_some())),
            docker_disk: read.docker.as_ref().is_some_and(|d| d.disk.is_some()),
            disks: files.iter().map(|f| f.size).sum(),
            drives,
        }
    }

    fn words(&self) -> String {
        let mut out = match (self.on, self.told) {
            (0, _) => "No virtual machine is on.".to_string(),
            (on, told) if told == on => format!(
                "{} {} {} of memory{}.",
                plural(on, "virtual machine", "virtual machines"),
                if on == 1 { "holds" } else { "hold" },
                fmt::bytes(self.held),
                if self.beyond > 0 {
                    format!(
                        ", and {} more is set aside for {}",
                        fmt::bytes(self.beyond),
                        if on == 1 { "it" } else { "them" }
                    )
                } else {
                    String::new()
                }
            ),
            (on, _) => format!(
                "{} {} on.",
                plural(on, "virtual machine", "virtual machines"),
                if on == 1 { "is" } else { "are" }
            ),
        };
        let mut running = Vec::new();
        if self.distributions > 0 {
            running.push(plural(
                self.distributions,
                "WSL distribution",
                "WSL distributions",
            ));
        }
        if self.containers > 0 {
            running.push(plural(
                self.containers,
                "Docker container",
                "Docker containers",
            ));
        }
        if !running.is_empty() {
            let one = self.distributions + self.containers == 1;
            out.push_str(&format!(
                " {} {}.",
                running.join(" and "),
                if one { "runs" } else { "run" }
            ));
        }
        if self.disks > 0 {
            let whose = match (self.wsl_disks, self.docker_disk) {
                (true, true) => "WSL's and Docker's disks take",
                (false, true) => "Docker's disk takes",
                _ => "WSL's disks take",
            };
            out.push_str(&format!(" {whose} {}", fmt::bytes(self.disks)));
            if !self.drives.is_empty() {
                out.push_str(&format!(" of {}", self.drives.join(" and ")));
            }
            out.push('.');
        }
        out
    }
}

/// Names that come more than once, once: "node ×2". They come in order.
fn folded(names: &[String]) -> String {
    let mut out: Vec<(&str, usize)> = Vec::new();
    for name in names {
        match out.last_mut() {
            Some((last, n)) if *last == name.as_str() => *n += 1,
            _ => out.push((name.as_str(), 1)),
        }
    }
    out.iter()
        .map(|(name, n)| {
            if *n > 1 {
                format!("{name} \u{00D7}{n}")
            } else {
                (*name).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// What keeps a distribution running, in a cell's words, and whether that
/// is nothing.
fn kept_by(d: &Distribution) -> (String, bool) {
    if !d.running {
        return (String::new(), false);
    }
    match (d.in_use, d.kept_by.is_empty()) {
        (_, false) => (folded(&d.kept_by), false),
        (Some(true), true) => ("A program started from Windows".to_string(), false),
        (Some(false), true) => ("Nothing started from Windows".to_string(), true),
        (None, true) => (String::new(), false),
    }
}

/// A file that only grows, in a sentence, for a distribution whose disk's
/// file is much larger than what Linux uses in it.
fn slack_words(d: &Distribution) -> Option<String> {
    let slack = d.slack().filter(|slack| *slack >= SLACK_WORTH)?;
    Some(format!(
        "{}: its disk's file takes {} more than Linux uses in it.",
        d.name,
        fmt::bytes(slack)
    ))
}

const SLACK_HINT: &str = "Such a file only grows: what is deleted in Linux stays the file's. \
                          With WSL shut down (wsl --shutdown), Optimize-VHD or diskpart's \
                          compact vdisk gives back what it can.";

const IDLE_HINT: &str = "WSL stops a distribution a few seconds after the last program started \
                         from Windows has ended in it, unless its files are open: a folder of \
                         \\\\wsl$ in Explorer, a file in an editor. Reading it counts as that \
                         too, so Anabolic reads such a distribution once and then leaves it \
                         alone for a minute and a half.";

/// Where a container's processes show: its name, or the start of its id
/// for one Docker did not list.
fn container_label(docker: Option<&Docker>, id: &str) -> String {
    docker
        .and_then(|d| d.by_id(id))
        .map_or_else(|| id.chars().take(12).collect(), |c| c.name.clone())
}

/// What a container uses of memory: "1.20 GB / 2.00 GB" where it has a
/// limit.
fn memory_cell(c: &Container) -> String {
    match (c.memory, c.memory_limit) {
        (Some(memory), Some(limit)) => format!("{} / {}", fmt::bytes(memory), fmt::bytes(limit)),
        (Some(memory), None) => fmt::bytes(memory),
        (None, _) => String::new(),
    }
}

/// One kind of what Docker keeps, as a row: how many, with those in use.
fn count_cell(stored: &Stored, in_use: Option<&str>) -> String {
    match in_use {
        Some(words) if stored.count > 0 => {
            format!("{}, {} {words}", stored.count, stored.in_use)
        }
        _ => stored.count.to_string(),
    }
}

/// What a table as wide as `width` has left for its columns of text, once
/// those of `fixed` width and the room between its `columns` are taken.
fn left_of(ui: &Ui, width: f32, fixed: f32, columns: usize) -> f32 {
    let between = ui.spacing().item_spacing.x * columns.saturating_sub(1) as f32;
    (width - fixed - between).max(0.0)
}

/// A row of cells that takes a right click: gives what `widgets::row_menu`
/// opens a menu on.
fn row(
    ui: &mut Ui,
    index: usize,
    table: &str,
    what: impl std::hash::Hash + std::fmt::Debug,
    add: impl FnOnce(&mut Ui),
) -> egui::Response {
    // Before what is in it, so that a link in the row is still clicked.
    let rect = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), widgets::ROW));
    let response = ui.interact(rect, ui.id().with((table, what)), Sense::click());
    widgets::row(ui, index, add);
    response
}

/// The menu a right click on `response` opens.
fn menu(response: &egui::Response, add: impl FnOnce(&mut Ui)) {
    egui::Popup::context_menu(response).show(add);
}

fn copy(ui: &mut Ui, out: &mut Vec<UiCmd>, label: &str, text: &str) {
    if ui.button(label).clicked() {
        out.push(UiCmd::Copy(text.to_string()));
        ui.close();
    }
}

/// A bar in parts, each as wide as its share, with what each is beneath.
fn bar(ui: &mut Ui, width: f32, parts: &[(u64, Color32, &str)]) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
    let total: u64 = parts.iter().map(|p| p.0).sum::<u64>().max(1);
    let mut x = rect.left();
    for (value, color, _) in parts {
        let w = rect.width() * *value as f32 / total as f32;
        ui.painter().rect_filled(
            Rect::from_min_size(egui::pos2(x, rect.top()), vec2(w, rect.height())),
            0.0,
            *color,
        );
        x += w;
    }
    ui.horizontal(|ui| {
        for (value, color, label) in parts {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().rect_filled(r, 2.0, *color);
            ui.label(
                RichText::new(format!("{label} {}", fmt::bytes(*value)))
                    .small()
                    .color(theme::TEXT_WEAK),
            );
            ui.add_space(8.0);
        }
    });
}

/// A disk's file as a cell: what it takes, and a click shows it in
/// Explorer.
fn disk_cell(ui: &mut Ui, width: f32, disk: Option<&DiskFile>, out: &mut Vec<UiCmd>) {
    widgets::cell(ui, width, Align::Max, |ui| {
        let Some(disk) = disk else {
            return;
        };
        let response = widgets::link(ui, &fmt::bytes(disk.size)).on_hover_text(format!(
            "{}\nWhat the file takes on its drive. Click to show it in Explorer.",
            disk.path
        ));
        if response.clicked() {
            out.push(UiCmd::OpenLocation(disk.path.clone()));
        }
        menu(&response, |ui| copy(ui, out, "Copy path", &disk.path));
    });
}

/// The machines that are on, where there is more to them than WSL's.
fn machines(ui: &mut Ui, read: &Vms, snap: &Snapshot, out: &mut Vec<UiCmd>) {
    if !read.machines.iter().any(|m| m.kind != VmKind::Wsl) {
        return;
    }
    ui.add_space(14.0);
    widgets::section(ui, "Machines");
    // The one that holds most first.
    let mut on: Vec<&Vm> = read.machines.iter().filter(|m| m.on).collect();
    on.sort_by_key(|m| std::cmp::Reverse(vms::holds(m, &snap.processes)));
    if !on.is_empty() {
        widgets::header(
            ui,
            &[
                ("Name", 260.0, Align::Min),
                ("Kind", 80.0, Align::Min),
                ("In memory", 100.0, Align::Max),
                ("Set aside", 100.0, Align::Max),
                ("Up", 100.0, Align::Max),
                ("", 12.0, Align::Min),
                ("State", 140.0, Align::Min),
            ],
        );
    }
    for (i, vm) in on.iter().enumerate() {
        widgets::row(ui, i, |ui| {
            widgets::cell(ui, 260.0, Align::Min, |ui| {
                match vms::memory_process(vm, &snap.processes) {
                    Some(p) => {
                        if widgets::link(ui, &vm.name)
                            .on_hover_text(format!(
                                "Show {} ({}), the process it shows as, in the process list",
                                p.name, p.pid
                            ))
                            .clicked()
                        {
                            out.push(UiCmd::GoTo(p.key));
                        }
                    }
                    None => {
                        ui.add(Label::new(&vm.name).truncate());
                    }
                }
            });
            widgets::text(ui, 80.0, Align::Min, dim(vm.kind.label()));
            widgets::text(
                ui,
                100.0,
                Align::Max,
                vms::holds(vm, &snap.processes).map_or_else(String::new, fmt::bytes),
            );
            widgets::text(
                ui,
                100.0,
                Align::Max,
                weak(vms::committed(vm, &snap.processes).map_or_else(String::new, fmt::bytes)),
            );
            widgets::text(
                ui,
                100.0,
                Align::Max,
                weak(
                    vms::up(vm, &snap.processes, now_filetime())
                        .map_or_else(String::new, fmt::days),
                ),
            );
            ui.add_space(12.0);
            widgets::text(ui, 140.0, Align::Min, weak(&vm.state));
        });
    }
    let off: Vec<&str> = read
        .machines
        .iter()
        .filter(|m| !m.on)
        .map(|m| m.name.as_str())
        .collect();
    if !off.is_empty() {
        let words = format!("Off: {}", off.join(", "));
        ui.add(Label::new(small(&words)).truncate())
            .on_hover_text(words);
    }
    if on.iter().any(|m| m.kind == VmKind::HyperV) {
        ui.label(small(
            "A Hyper-V machine's memory is in use and counted to no process.",
        ));
    }
}

/// WSL: what its machine holds and what Linux does with it, then its
/// distributions.
fn wsl_section(
    ui: &mut Ui,
    wsl: &Wsl,
    read: &Vms,
    snap: &Snapshot,
    width: f32,
    out: &mut Vec<UiCmd>,
) {
    ui.add_space(14.0);
    widgets::section(ui, "WSL 2");
    let machine = read.machines.iter().find(|m| m.on && m.kind == VmKind::Wsl);
    let held = machine.and_then(|m| vms::holds(m, &snap.processes));
    if machine.is_some() {
        ui.horizontal_wrapped(|ui| {
            widgets::stat(
                ui,
                110.0,
                "In memory",
                held.map_or_else(|| "\u{2014}".to_string(), fmt::bytes),
            );
            if let Some(committed) = machine.and_then(|m| vms::committed(m, &snap.processes)) {
                ui.scope(|ui| widgets::stat(ui, 110.0, "Set aside", fmt::bytes(committed)))
                    .response
                    .on_hover_text(
                        "What Windows has set aside for the machine: its vmmem's private \
                         bytes, which is what the commit limit counts, in memory or not.",
                    );
            }
            let (limit, from) = match wsl.memory_limit {
                Some(limit) => (limit, ".wslconfig sets it"),
                None => (
                    snap.system.memory.total / 2,
                    "WSL's default: half of this PC's memory",
                ),
            };
            ui.scope(|ui| widgets::stat(ui, 110.0, "May take", fmt::bytes(limit)))
                .response
                .on_hover_text(from);
            if let Some(linux) = &wsl.linux {
                widgets::stat(ui, 120.0, "Linux programs", fmt::bytes(linux.used));
                widgets::stat(ui, 110.0, "Files cached", fmt::bytes(linux.cache));
                if linux.swap > 0 {
                    widgets::stat(
                        ui,
                        150.0,
                        "Swap in use",
                        format!(
                            "{} of {}",
                            fmt::bytes(linux.swap_used),
                            fmt::bytes(linux.swap)
                        ),
                    );
                }
            }
            if let Some(m) = &wsl.machine {
                if m.processors > 0 {
                    widgets::stat(ui, 90.0, "Processors", m.processors.to_string());
                }
                if let Some(load) = m.load {
                    ui.scope(|ui| widgets::stat(ui, 70.0, "Load", format!("{:.2}", load[0])))
                        .response
                        .on_hover_text(format!(
                            "How many programs ran or waited to run in Linux, over the last \
                             minute; over 5 and 15 minutes: {:.2} and {:.2}. As many as there \
                             are processors is all of them busy.",
                            load[1], load[2]
                        ));
                }
            }
        });
        if let Some(linux) = &wsl.linux {
            bar(
                ui,
                width.min(620.0),
                &[
                    (linux.used, theme::MEMORY, "Programs"),
                    (linux.cache, theme::MEMORY_STANDBY, "Files cached"),
                    (linux.free, theme::BORDER_STRONG, "Free"),
                ],
            );
        }
        if let Some((committed, held)) = machine.and_then(|m| vms_view::set_aside(m, snap)) {
            ui.add(
                Label::new(small(format!(
                    "{} is set aside for this machine, {} of that in memory now. {}",
                    fmt::bytes(committed),
                    fmt::bytes(held),
                    vms_view::SET_ASIDE_HINT
                )))
                .wrap(),
            );
        }
        if vms_view::cache_could_go(wsl, machine.and_then(|m| vms_view::whole(m, snap))) {
            ui.add(Label::new(small(vms_view::CACHE_HINT)).wrap());
        }
        if let Some(m) = &wsl.machine {
            let short = |ui: &mut Ui, of: &str, share: f32| {
                ui.add(
                    Label::new(
                        RichText::new(format!(
                            "Linux is short of {of}: its programs waited for it {share:.0} % \
                             of the last ten seconds."
                        ))
                        .color(theme::ELEVATED_TEXT),
                    )
                    .wrap(),
                );
            };
            if let Some(p) = m.memory_pressure.filter(|p| p.now >= SHORT_OF_MEMORY) {
                short(ui, "memory", p.now);
            }
            if let Some(p) = m.disk_pressure.filter(|p| p.now >= SHORT_OF_DISK) {
                short(ui, "disk", p.now);
            }
        }
    }
    let mut facts = Vec::new();
    if let Some(version) = &wsl.version {
        facts.push(format!("WSL {version}"));
    }
    if let Some(kernel) = wsl.machine.as_ref().and_then(|m| m.kernel.as_ref()) {
        facts.push(format!("Linux {kernel}"));
    }
    if !wsl.settings.is_empty() {
        let set: Vec<String> = wsl
            .settings
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        facts.push(format!(".wslconfig: {}", set.join(", ")));
    }
    if !facts.is_empty() {
        ui.add(
            Label::new(small(facts.join("  \u{00B7}  ")))
                .wrap()
                .selectable(true),
        );
    }

    ui.add_space(8.0);
    // The names take what the figures leave.
    let rest = left_of(ui, width, 70.0 + 70.0 + 90.0 + 90.0, 7);
    let name_w = (rest * 0.28).clamp(130.0, 220.0);
    let system_w = (rest * 0.26).clamp(110.0, 190.0);
    let kept_w = (rest - name_w - system_w).clamp(140.0, 420.0);
    widgets::header(
        ui,
        &[
            ("Distribution", name_w, Align::Min),
            ("System", system_w, Align::Min),
            ("State", 70.0, Align::Min),
            ("Kept running by", kept_w, Align::Min),
            ("Processes", 70.0, Align::Max),
            ("Disk's file", 90.0, Align::Max),
            ("Linux uses", 90.0, Align::Max),
        ],
    );
    for (i, d) in wsl.distributions.iter().enumerate() {
        let response = row(ui, i, "distributions", d.name.as_str(), |ui| {
            let name = if d.default {
                format!("{} (default)", d.name)
            } else {
                d.name.clone()
            };
            let color = if d.running {
                theme::TEXT
            } else {
                theme::TEXT_DIM
            };
            widgets::text(ui, name_w, Align::Min, RichText::new(name).color(color));
            let system = match (&d.os, d.version) {
                (Some(os), 2) => os.clone(),
                (Some(os), version) => format!("{os}  \u{00B7}  WSL {version}"),
                (None, 2) => String::new(),
                (None, version) => format!("WSL {version}"),
            };
            widgets::text(ui, system_w, Align::Min, weak(system));
            widgets::text(
                ui,
                70.0,
                Align::Min,
                if d.running {
                    RichText::new("Running")
                } else {
                    dim("Stopped")
                },
            );
            let (by, nothing) = kept_by(d);
            widgets::cell(ui, kept_w, Align::Min, |ui| {
                let label =
                    ui.add(Label::new(if nothing { dim(&by) } else { weak(&by) }).truncate());
                if nothing {
                    label.on_hover_text(IDLE_HINT);
                } else if !by.is_empty() {
                    label.on_hover_text(format!(
                        "{by}\nStarted from Windows: WSL keeps the distribution running \
                             while one of these runs."
                    ));
                }
            });
            widgets::text(
                ui,
                70.0,
                Align::Max,
                d.processes
                    .map_or_else(String::new, |n| fmt::count(n as u64)),
            );
            disk_cell(ui, 90.0, d.disk.as_ref(), out);
            widgets::text(
                ui,
                90.0,
                Align::Max,
                d.used.map_or_else(String::new, fmt::bytes),
            );
        });
        widgets::row_menu(&response, "distributions", d.name.as_str(), |ui| {
            copy(ui, out, "Copy name", &d.name);
            if let Some(disk) = &d.disk {
                copy(ui, out, "Copy the path of its disk's file", &disk.path);
            }
        });
    }
    let slack: Vec<String> = wsl.distributions.iter().filter_map(slack_words).collect();
    if !slack.is_empty() {
        ui.add(Label::new(small(format!("{} {SLACK_HINT}", slack.join(" ")))).wrap());
    }
    let idle: Vec<&str> = wsl
        .distributions
        .iter()
        .filter(|d| d.running && d.seldom)
        .map(|d| d.name.as_str())
        .collect();
    if !idle.is_empty() {
        ui.add(
            Label::new(small(format!(
                "{}: nothing started from Windows runs in it. {IDLE_HINT}",
                idle.join(", ")
            )))
            .wrap(),
        );
    }
}

/// Docker: its containers with what each uses, then what it keeps on its
/// disk.
fn docker_section(ui: &mut Ui, docker: &Docker, page: &mut Page, width: f32, out: &mut Vec<UiCmd>) {
    ui.add_space(14.0);
    let running = docker.containers.len() + docker.more;
    let stopped = docker.stopped.len() + docker.stopped_more;
    let mut heading = format!(
        "Docker ({} use {}",
        plural(running, "container", "containers"),
        fmt::bytes(docker.memory())
    );
    if stopped > 0 {
        heading.push_str(&format!(", {stopped} not running"));
    }
    heading.push(')');
    widgets::section(ui, &heading);
    let mut facts = Vec::new();
    if let Some(platform) = &docker.platform {
        facts.push(platform.clone());
    }
    if !docker.engine.is_empty() {
        facts.push(format!("engine {}", docker.engine));
    }
    match &docker.place {
        Place::Wsl => facts.push("its containers run in WSL 2's machine".to_string()),
        Place::Machine(_) => facts.push("its containers run in a machine of its own".to_string()),
        Place::Unknown => {}
    }
    if !facts.is_empty() {
        ui.add(
            Label::new(small(facts.join("  \u{00B7}  ")))
                .wrap()
                .selectable(true),
        );
    }
    // A limit is told beside what is used, where a container has one.
    let memory_w = if docker.containers.iter().any(|c| c.memory_limit.is_some()) {
        150.0
    } else {
        90.0
    };
    const RATE: f32 = 80.0;
    // The names, ports and states take what the figures leave.
    let rest = left_of(ui, width, 55.0 + memory_w + RATE * 4.0 + 12.0, 10);
    let name_w = (rest * 0.34).clamp(130.0, 260.0);
    let ports_w = (rest * 0.30).clamp(100.0, 220.0);
    let status_w = (rest - name_w - ports_w).clamp(100.0, 240.0);
    if running + stopped > 0 {
        ui.add_space(4.0);
        widgets::header(
            ui,
            &[
                ("Container", name_w, Align::Min),
                ("CPU %", 55.0, Align::Max),
                ("Memory", memory_w, Align::Max),
                ("Received", RATE, Align::Max),
                ("Sent", RATE, Align::Max),
                ("Read", RATE, Align::Max),
                ("Written", RATE, Align::Max),
                ("", 12.0, Align::Min),
                ("Ports", ports_w, Align::Min),
                ("Status", status_w, Align::Min),
            ],
        );
    }
    let shown = docker
        .containers
        .iter()
        .map(|c| (c, true))
        .chain(docker.stopped.iter().take(STOPPED).map(|c| (c, false)));
    for (i, (c, runs)) in shown.enumerate() {
        let response = row(ui, i, "containers", c.id.as_str(), |ui| {
            let color = if runs { theme::TEXT } else { theme::TEXT_DIM };
            widgets::cell(ui, name_w, Align::Min, |ui| {
                let mut about = format!("{}\n{}", c.name, c.image);
                if let Some(project) = &c.project {
                    about.push_str(&format!("\nCompose project {project}"));
                    if let Some(service) = &c.service {
                        about.push_str(&format!(", service {service}"));
                    }
                }
                if let Some(tasks) = c.tasks {
                    about.push_str(&format!("\n{tasks} threads"));
                }
                about.push_str(&format!("\n{}", c.id.chars().take(12).collect::<String>()));
                ui.add(Label::new(RichText::new(&c.name).color(color)).truncate())
                    .on_hover_text(about);
            });
            widgets::text(
                ui,
                55.0,
                Align::Max,
                c.cpu.map_or_else(String::new, fmt::cpu),
            );
            widgets::text(ui, memory_w, Align::Max, memory_cell(c));
            let rate = |ui: &mut Ui, of: fn(&vms::Rates) -> f64| {
                widgets::text(
                    ui,
                    RATE,
                    Align::Max,
                    weak(
                        c.rates
                            .as_ref()
                            .map_or_else(String::new, |r| fmt::rate(of(r))),
                    ),
                );
            };
            rate(ui, |r| r.received);
            rate(ui, |r| r.sent);
            rate(ui, |r| r.read);
            rate(ui, |r| r.written);
            ui.add_space(12.0);
            widgets::cell(ui, ports_w, Align::Min, |ui| {
                let ports = c.ports.join(", ");
                let label = ui.add(Label::new(weak(&ports)).truncate());
                if !ports.is_empty() {
                    label.on_hover_text(c.ports.join("\n"));
                }
            });
            widgets::cell(ui, status_w, Align::Min, |ui| {
                ui.add(Label::new(RichText::new(&c.status).color(theme::TEXT_DIM)).truncate())
                    .on_hover_text(c.status.as_str());
            });
        });
        widgets::row_menu(&response, "containers", c.id.as_str(), |ui| {
            copy(ui, out, "Copy name", &c.name);
            copy(ui, out, "Copy image", &c.image);
            copy(ui, out, "Copy id", &c.id);
            if runs && ui.button("Show its processes").clicked() {
                page.filter.clone_from(&c.name);
                page.all = true;
                ui.close();
            }
        });
    }
    let rest = docker.more + docker.stopped_more + docker.stopped.len().saturating_sub(STOPPED);
    if rest > 0 {
        ui.label(small(format!("and {rest} more")));
    }
    if running > 0 {
        ui.label(small(
            "CPU is the share of all the machine's processors; docker stats counts one \
             processor as 100 %. Memory is without the files Linux keeps cached for a container.",
        ));
    }
    kept_on_disk(ui, docker, width, out);
}

/// What Docker keeps on its disk, and what of it nothing uses.
fn kept_on_disk(ui: &mut Ui, docker: &Docker, width: f32, out: &mut Vec<UiCmd>) {
    if docker.disk.is_none() && docker.space.is_none() {
        return;
    }
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.label(widgets::strong("What Docker keeps on disk", theme::BODY));
        if let Some(disk) = &docker.disk {
            ui.label(weak("  \u{00B7}  its disk's file takes"));
            let response = widgets::link(ui, &fmt::bytes(disk.size)).on_hover_text(format!(
                "{}\nWhat the file takes on its drive. Click to show it in Explorer.",
                disk.path
            ));
            if response.clicked() {
                out.push(UiCmd::OpenLocation(disk.path.clone()));
            }
            menu(&response, |ui| copy(ui, out, "Copy path", &disk.path));
        }
    });
    let Some(space) = &docker.space else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(weak("Asking Docker what it keeps\u{2026}"));
        });
        return;
    };
    space_table(ui, space, width, out);
}

fn space_table(ui: &mut Ui, space: &DockerSpace, width: f32, out: &mut Vec<UiCmd>) {
    let command_w = left_of(ui, width, 110.0 + 130.0 + 90.0 + 120.0 + 12.0, 6).clamp(180.0, 330.0);
    widgets::header(
        ui,
        &[
            ("", 110.0, Align::Min),
            ("How many", 130.0, Align::Min),
            ("Size", 90.0, Align::Max),
            ("Used by nothing", 120.0, Align::Max),
            ("", 12.0, Align::Min),
            ("Docker's command that removes that", command_w, Align::Min),
        ],
    );
    let rows: [(&str, &Stored, Option<&str>, &str, &str); 4] = [
        (
            "Images",
            &space.images,
            Some("in use"),
            "docker image prune -a",
            "Removes every image no container was made from. What is needed again is \
             downloaded or built again.",
        ),
        (
            "Build cache",
            &space.build_cache,
            None,
            "docker builder prune",
            "Removes what builds left to be faster the next time. The next build of each \
             image takes its full time once.",
        ),
        (
            "Volumes",
            &space.volumes,
            Some("in use"),
            "docker volume prune -a",
            "Removes every volume no container has, with the data in it: a database's, say, \
             whose container was removed. That data is gone for good.",
        ),
        (
            "Containers",
            &space.containers,
            Some("running"),
            "docker container prune",
            "Removes the containers that do not run, with what each wrote into itself.",
        ),
    ];
    for (i, (what, stored, in_use, command, means)) in rows.into_iter().enumerate() {
        let response = row(ui, i, "docker-space", i, |ui| {
            widgets::text(ui, 110.0, Align::Min, what);
            widgets::text(ui, 130.0, Align::Min, weak(count_cell(stored, in_use)));
            widgets::text(ui, 90.0, Align::Max, fmt::bytes(stored.size));
            widgets::text(
                ui,
                120.0,
                Align::Max,
                if stored.unused > 0 {
                    RichText::new(fmt::bytes(stored.unused))
                } else {
                    dim("\u{2014}")
                },
            );
            ui.add_space(12.0);
            widgets::cell(ui, command_w, Align::Min, |ui| {
                if stored.unused > 0 {
                    ui.add(Label::new(RichText::new(command).monospace()).truncate())
                        .on_hover_text(means);
                }
            });
        });
        widgets::row_menu(&response, "docker-space", i, |ui| {
            copy(ui, out, "Copy the command", command);
        });
    }
    ui.add(
        Label::new(small(format!(
            "{} in all, {} of it used by nothing, as docker system df counts it (Docker \
             writes 1 GB for 1000 MB, so its own figures read a little larger). Anabolic runs \
             none of these commands. What they free stays in the disk's file until that is \
             compacted.",
            fmt::bytes(space.size()),
            fmt::bytes(space.unused())
        )))
        .wrap(),
    );
}

/// Where a process runs, as the list tells it.
fn place_of(p: &LinuxProcess, docker: Option<&Docker>) -> String {
    match &p.container {
        Some(id) => container_label(docker, id),
        None => p.distribution.clone(),
    }
}

/// The processes that show: those the filter lets through, in the order
/// asked for.
fn listed<'a>(
    processes: &'a [LinuxProcess],
    docker: Option<&Docker>,
    page: &Page,
) -> Vec<(&'a LinuxProcess, String)> {
    let needle = page.filter.trim().to_lowercase();
    let mut rows: Vec<(&LinuxProcess, String)> = processes
        .iter()
        .map(|p| (p, place_of(p, docker)))
        .filter(|(p, place)| {
            needle.is_empty()
                || p.name.to_lowercase().contains(&needle)
                || place.to_lowercase().contains(&needle)
                || p.pid.to_string() == needle
                || p.command
                    .as_ref()
                    .is_some_and(|c| c.to_lowercase().contains(&needle))
        })
        .collect();
    // They come with most in memory first.
    if page.sort == Sort::Cpu {
        rows.sort_by(|a, b| {
            b.0.cpu
                .unwrap_or(0.0)
                .total_cmp(&a.0.cpu.unwrap_or(0.0))
                .then(b.0.memory.cmp(&a.0.memory))
        });
    }
    rows
}

fn processes_section(
    ui: &mut Ui,
    wsl: &Wsl,
    docker: Option<&Docker>,
    page: &mut Page,
    width: f32,
    out: &mut Vec<UiCmd>,
) {
    let Some(processes) = wsl.processes.as_ref().filter(|p| !p.is_empty()) else {
        return;
    };
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        widgets::section(
            ui,
            &format!(
                "Processes in Linux ({})",
                fmt::count((processes.len() + wsl.processes_more) as u64)
            ),
        );
        ui.add_space(12.0);
        widgets::clearable(ui, &mut page.filter, |text| {
            egui::TextEdit::singleline(text)
                .hint_text("Name, container, command line")
                .desired_width(220.0)
        });
        ui.add_space(8.0);
        ui.label(weak("Most first:"));
        ui.selectable_value(&mut page.sort, Sort::Memory, "Memory");
        ui.selectable_value(&mut page.sort, Sort::Cpu, "CPU");
    });
    let rows = listed(processes, docker, page);
    // The names and the command line take what the figures leave.
    let rest = left_of(ui, width, 70.0 + 90.0 + 60.0 + 60.0 + 12.0, 8);
    let name_w = (rest * 0.26).clamp(120.0, 200.0);
    let place_w = (rest * 0.24).clamp(110.0, 170.0);
    let command_w = (rest - name_w - place_w).max(160.0);
    widgets::header(
        ui,
        &[
            ("Name", name_w, Align::Min),
            ("In", place_w, Align::Min),
            ("PID", 70.0, Align::Max),
            ("Memory", 90.0, Align::Max),
            ("CPU %", 60.0, Align::Max),
            ("Threads", 60.0, Align::Max),
            ("", 12.0, Align::Min),
            ("Command line", command_w, Align::Min),
        ],
    );
    let limit = if page.all { MOST } else { FIRST };
    for (i, (p, place)) in rows.iter().take(limit).enumerate() {
        let key = (p.distribution.as_str(), p.pid);
        let response = row(ui, i, "linux-processes", key, |ui| {
            widgets::cell(ui, name_w, Align::Min, |ui| {
                ui.add(Label::new(&p.name).truncate())
                    .on_hover_text(p.name.as_str());
            });
            widgets::cell(ui, place_w, Align::Min, |ui| {
                let label = ui.add(Label::new(weak(place)).truncate());
                match &p.container {
                    Some(id) => label.on_hover_text(format!(
                        "A container of Docker: {place}\n{}\nIn the distribution {}",
                        id.chars().take(12).collect::<String>(),
                        p.distribution
                    )),
                    None => label.on_hover_text(place.as_str()),
                };
            });
            widgets::text(ui, 70.0, Align::Max, weak(p.pid.to_string()));
            widgets::text(ui, 90.0, Align::Max, fmt::bytes(p.memory));
            widgets::text(
                ui,
                60.0,
                Align::Max,
                p.cpu.map_or_else(String::new, fmt::cpu),
            );
            widgets::text(ui, 60.0, Align::Max, weak(p.threads.to_string()));
            ui.add_space(12.0);
            widgets::cell(ui, command_w, Align::Min, |ui| {
                let command = p.command.as_deref().unwrap_or("");
                let label = ui.add(Label::new(dim(command)).truncate());
                if !command.is_empty() {
                    label.on_hover_text(command);
                }
            });
        });
        widgets::row_menu(&response, "linux-processes", key, |ui| {
            copy(ui, out, "Copy name", &p.name);
            if let Some(command) = &p.command {
                copy(ui, out, "Copy command line", command);
            }
            copy(ui, out, "Copy PID", &p.pid.to_string());
        });
    }
    if rows.is_empty() {
        ui.label(weak("None of them matches."));
    }
    let hidden = rows.len().saturating_sub(limit);
    ui.horizontal(|ui| {
        if rows.len() > FIRST {
            let label = if page.all {
                format!("Show the first {FIRST}")
            } else {
                format!("Show all {}", fmt::count(rows.len().min(MOST) as u64))
            };
            if ui.link(label).clicked() {
                page.all = !page.all;
            }
        }
        if page.all && hidden > 0 {
            ui.label(small(format!("and {} more", fmt::count(hidden as u64))));
        }
        if wsl.processes_more > 0 {
            ui.label(small(format!(
                "{} more there was no time to read",
                fmt::count(wsl.processes_more as u64)
            )));
        }
    });
    let processors = wsl.machine.as_ref().map_or(0, |m| m.processors);
    ui.add(
        Label::new(small(format!(
            "Memory is what a process has in memory, with what it shares with others counted \
             in full: RSS, as ps tells it. CPU is the share of {}. A process's number is its \
             distribution's own.",
            if processors > 0 {
                format!("all {processors} of Linux's processors")
            } else {
                "all of Linux's processors".to_string()
            }
        )))
        .wrap(),
    );
}

pub fn show(ui: &mut Ui, view: &mut VmsView, snap: &Snapshot, out: &mut Vec<UiCmd>) {
    ui.label(RichText::new("Virtual machines").font(theme::brand(theme::TITLE)));
    ui.add_space(4.0);
    // What the page has, taken once: a table wider than this would push
    // everything after it out of sight.
    let width = ui.available_width();
    ui.set_max_width(width);
    let text_width = width.min(900.0);
    ui.allocate_ui(vec2(text_width, 0.0), |ui| {
        ui.add(
            Label::new(weak(
                "What runs in WSL 2 and in Docker and what it takes: memory, processor time, \
                 network, and room on this PC's drives. All of it is read from outside: \
                 nothing is run in a distribution or a container, and nothing is changed here.",
            ))
            .wrap(),
        );
    });
    ui.add_space(10.0);
    let Some(read) = view.shared() else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(weak("Reading\u{2026}"));
        });
        return;
    };
    let nothing =
        !read.machines.iter().any(|m| m.on) && read.wsl.is_none() && read.docker.is_none();
    ui.allocate_ui(vec2(text_width, 0.0), |ui| {
        let words = if nothing {
            "No virtual machine is on, WSL has no distribution, and no Docker engine answers."
                .to_string()
        } else {
            Sum::of(&read, snap).words()
        };
        ui.add(Label::new(RichText::new(words).size(theme::SUBTITLE)).wrap());
    });
    machines(ui, &read, snap, out);
    if let Some(wsl) = &read.wsl {
        wsl_section(ui, wsl, &read, snap, width, out);
    }
    if let Some(docker) = &read.docker {
        docker_section(ui, docker, &mut view.page, width, out);
    }
    if let Some(wsl) = &read.wsl {
        processes_section(ui, wsl, read.docker.as_ref(), &mut view.page, width, out);
    }
    if !read.notes.is_empty() {
        ui.add_space(10.0);
        vms_view::notes(ui, &read);
    }
    ui.add_space(12.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum() -> Sum {
        Sum {
            on: 1,
            told: 1,
            held: 3 << 30,
            beyond: 0,
            distributions: 2,
            containers: 4,
            wsl_disks: true,
            docker_disk: true,
            disks: 160 << 30,
            drives: vec!["C:".into()],
        }
    }

    #[test]
    fn says_what_the_machines_come_to() {
        let gb = |n: u64| fmt::bytes(n << 30);
        assert_eq!(
            sum().words(),
            format!(
                "1 virtual machine holds {} of memory. 2 WSL distributions and 4 Docker \
                 containers run. WSL's and Docker's disks take {} of C:.",
                gb(3),
                gb(160)
            )
        );
        // What one holds is not told (to one who is no administrator).
        let some = Sum {
            on: 3,
            told: 2,
            containers: 0,
            distributions: 1,
            docker_disk: false,
            drives: vec!["C:".into(), "D:".into()],
            ..sum()
        };
        assert_eq!(
            some.words(),
            format!(
                "3 virtual machines are on. 1 WSL distribution runs. WSL's disks take {} of \
                 C: and D:.",
                gb(160)
            )
        );
        // Nothing runs; the disks are there all the same.
        let off = Sum {
            on: 0,
            told: 0,
            held: 0,
            distributions: 0,
            containers: 0,
            wsl_disks: false,
            drives: Vec::new(),
            ..sum()
        };
        assert_eq!(
            off.words(),
            format!("No virtual machine is on. Docker's disk takes {}.", gb(160))
        );
        let bare = Sum { disks: 0, ..off };
        assert_eq!(bare.words(), "No virtual machine is on.");
    }

    #[test]
    fn says_what_keeps_a_distribution_running() {
        let d = |running: bool, in_use: Option<bool>, by: &[&str]| Distribution {
            name: "Ubuntu".into(),
            version: 2,
            running,
            in_use,
            kept_by: by.iter().map(|s| s.to_string()).collect(),
            ..Distribution::default()
        };
        assert_eq!(
            kept_by(&d(true, Some(true), &["bash", "node", "node", "node"])),
            ("bash, node \u{00D7}3".to_string(), false)
        );
        // Its processes were not read: that one runs is all that is known.
        assert_eq!(
            kept_by(&d(true, Some(true), &[])),
            ("A program started from Windows".to_string(), false)
        );
        assert_eq!(
            kept_by(&d(true, Some(false), &[])),
            ("Nothing started from Windows".to_string(), true)
        );
        assert_eq!(kept_by(&d(true, None, &[])), (String::new(), false));
        assert_eq!(kept_by(&d(false, None, &[])), (String::new(), false));
    }

    #[test]
    fn says_where_things_are() {
        assert_eq!(drive_of(r"C:\Users\x\ext4.vhdx").as_deref(), Some("C:"));
        assert_eq!(drive_of(r"d:\wsl\ext4.vhdx").as_deref(), Some("D:"));
        assert_eq!(drive_of(r"\\server\share\ext4.vhdx"), None);
        assert_eq!(drive_of(""), None);

        // A file much larger than what is in it is worth a word.
        let d = |size: u64, used: Option<u64>| Distribution {
            name: "Ubuntu".into(),
            disk: Some(DiskFile {
                path: r"C:\x\ext4.vhdx".into(),
                size,
            }),
            used,
            ..Distribution::default()
        };
        let words = slack_words(&d(88 << 30, Some(74 << 30))).expect("worth a word");
        assert!(words.contains(&fmt::bytes(14 << 30)), "{words}");
        assert_eq!(slack_words(&d(76 << 30, Some(74 << 30))), None);
        assert_eq!(slack_words(&d(88 << 30, None)), None);

        // A container's processes show under its name.
        let docker = Docker {
            containers: vec![Container {
                id: "abcdef0123456789".into(),
                name: "web".into(),
                ..Container::default()
            }],
            ..Docker::default()
        };
        assert_eq!(container_label(Some(&docker), "abcdef0123456789"), "web");
        assert_eq!(
            container_label(Some(&docker), "0123456789abcdef0123"),
            "0123456789ab"
        );
        assert_eq!(container_label(None, "abc"), "abc");
        let limited = Container {
            memory: Some(1 << 30),
            memory_limit: Some(2 << 30),
            ..Container::default()
        };
        assert_eq!(
            memory_cell(&limited),
            format!("{} / {}", fmt::bytes(1 << 30), fmt::bytes(2 << 30))
        );
        assert_eq!(memory_cell(&Container::default()), "");
        assert_eq!(
            count_cell(
                &Stored {
                    count: 28,
                    in_use: 5,
                    ..Stored::default()
                },
                Some("in use")
            ),
            "28, 5 in use"
        );
        assert_eq!(count_cell(&Stored::default(), Some("in use")), "0");
    }

    #[test]
    fn lists_the_processes_asked_for() {
        let p =
            |name: &str, pid: u32, memory: u64, cpu: f32, container: Option<&str>| LinuxProcess {
                distribution: "Ubuntu".into(),
                pid,
                name: name.into(),
                memory,
                cpu: Some(cpu),
                container: container.map(str::to_string),
                command: Some(format!("/usr/bin/{name} --serve")),
                ..LinuxProcess::default()
            };
        let all = vec![
            p("postgres", 40, 900, 0.5, Some("aaaa")),
            p("node", 12, 700, 8.0, None),
            p("bash", 7, 20, 0.0, None),
        ];
        let docker = Docker {
            containers: vec![Container {
                id: "aaaa".into(),
                name: "db".into(),
                ..Container::default()
            }],
            ..Docker::default()
        };
        let names = |page: &Page| -> Vec<String> {
            listed(&all, Some(&docker), page)
                .iter()
                .map(|(p, _)| p.name.clone())
                .collect()
        };
        let mut page = Page::default();
        assert_eq!(names(&page), ["postgres", "node", "bash"]);
        page.sort = Sort::Cpu;
        assert_eq!(names(&page), ["node", "postgres", "bash"]);
        // By the container's name, by a word of the command line, by number.
        page.filter = "DB".into();
        assert_eq!(names(&page), ["postgres"]);
        page.filter = "--serve".into();
        assert_eq!(names(&page).len(), 3);
        page.filter = " 7 ".into();
        assert_eq!(names(&page), ["bash"]);
        page.filter = "ubuntu".into();
        assert_eq!(names(&page), ["node", "bash"]);
    }
}
