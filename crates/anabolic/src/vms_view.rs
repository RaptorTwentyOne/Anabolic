// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The virtual machines, where they show: on the General tab of a vmmem
//! or vmwp.exe process, which machine it is and what is in it; on the
//! Memory page, what each holds; and on a page of their own (see
//! `vms_page`), for which more is read.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anabolic_core::sysinfo::now_filetime;
use anabolic_core::vms::{self, Docker, LinuxMemory, More, Role, Vm, VmKind, Vms, Which, Wsl};
use anabolic_core::{ProcState, ProcessInfo, Snapshot};
use crossbeam_channel::{Receiver, bounded};
use eframe::egui::{self, Align, Grid, Label, RichText, Ui};

use crate::proc_table::UiCmd;
use crate::{fmt, theme, widgets};

/// How often they are read again while they show: Hyper-V gives a machine
/// memory and takes it back as it goes, and containers come and go.
const EVERY: Duration = Duration::from_secs(10);
/// How soon again when the machine looked at is not among those read: it
/// has just started. And how soon the page of their own is read a second
/// time: what is a rate takes two readings.
const SOON: Duration = Duration::from_secs(2);
/// How often while their own page shows: it has what changes by the
/// second, the processor time of a container and of a process.
const PAGE_EVERY: Duration = Duration::from_secs(5);
/// How long whether there is anything to show a page for is taken as
/// known.
const THERE_EVERY: Duration = Duration::from_secs(60);
/// The most containers listed under a machine.
const CONTAINERS: usize = 8;
/// From how much cached in Linux its giving back is worth a word.
const CACHE_WORTH: u64 = 4 << 30;

#[derive(Default)]
pub struct VmsView {
    read: Option<Arc<Vms>>,
    reading: Option<Receiver<Vms>>,
    read_at: Option<Instant>,
    /// What the last reading was asked to tell.
    asked: More,
    /// How many readings the page of their own has had since it came up.
    page_reads: u32,
    /// Whether WSL has a distribution, and when that was looked up.
    wsl: Option<(Instant, bool)>,
    pub page: crate::vms_page::Page,
}

impl VmsView {
    /// Reads them when they are due; call every frame. `shown`: something
    /// on screen shows them now. `page`: that is the page of their own.
    /// `of`: the process looked at, when it is a virtual machine's.
    pub fn tick(
        &mut self,
        ctx: &egui::Context,
        shown: bool,
        page: bool,
        of: Option<&Which>,
        snap: &Snapshot,
    ) {
        if self.wsl.is_none_or(|(at, _)| at.elapsed() >= THERE_EVERY) {
            self.wsl = Some((Instant::now(), vms::wsl_installed()));
        }
        if let Some(rx) = &self.reading
            && let Ok(read) = rx.try_recv()
        {
            self.read = Some(Arc::new(read));
            self.reading = None;
            if self.asked.processes {
                self.page_reads = self.page_reads.saturating_add(1);
            }
        }
        if !page {
            self.page_reads = 0;
        }
        if !shown || self.reading.is_some() {
            return;
        }
        // The page of their own tells what each distribution says of
        // itself, the processes in Linux and what Docker keeps on its
        // disk; elsewhere the machines and what they hold are enough.
        let more = More {
            distributions: page,
            processes: page,
            space: page,
        };
        // A machine known by its id, WSL's, and one of Hyper-V's where it
        // says which worker runs which, come with the next reading. What
        // only an administrator is told does not come by asking again.
        let comes = match of {
            Some(Which::Id(_)) => true,
            Some(Which::Name {
                kind: Some(VmKind::Wsl),
                ..
            }) => true,
            Some(Which::Name { .. }) => self
                .read
                .as_ref()
                .is_some_and(|read| read.machines.iter().any(|m| m.worker.is_some())),
            None => false,
        };
        let missing = comes
            && self
                .read
                .as_ref()
                .is_some_and(|read| of.is_some_and(|which| read.find(which).is_none()));
        let wait = match (page, missing) {
            (true, _) if self.page_reads < 2 => SOON,
            (true, _) => PAGE_EVERY,
            (false, true) => SOON,
            (false, false) => EVERY,
        };
        // What was read last does not tell what is wanted now: at once.
        let short = more.processes && !self.asked.processes;
        if !short && self.read_at.is_some_and(|at| at.elapsed() < wait) {
            return;
        }
        let wsl_on = vms::wsl_runs(&snap.processes);
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("vms".into())
            .spawn(move || {
                let _ = tx.send(vms::read_more(wsl_on, more));
                crate::repaint(&ctx);
            });
        if spawned.is_ok() {
            self.reading = Some(rx);
            self.asked = more;
        }
        self.read_at = Some(Instant::now());
    }

    pub fn get(&self) -> Option<&Vms> {
        self.read.as_deref()
    }

    /// The same, to be held while the view itself is changed.
    pub fn shared(&self) -> Option<Arc<Vms>> {
        self.read.clone()
    }

    /// Whether there is anything a page of their own could show: a
    /// virtual machine runs, WSL has a distribution, or Docker is there.
    pub fn there(&self, snap: &Snapshot) -> bool {
        self.wsl.is_some_and(|(_, installed)| installed)
            || snap.processes.iter().any(|p| {
                p.state != ProcState::Exited
                    && (vms::of_process(p).is_some()
                        || p.name.eq_ignore_ascii_case("dockerd.exe")
                        || p.name.eq_ignore_ascii_case("com.docker.backend.exe"))
            })
    }
}

/// The machines in a line, for where a page is chosen: how many run, as
/// the list of processes tells it.
pub fn summary(snap: &Snapshot) -> String {
    let running = snap
        .processes
        .iter()
        .filter(|p| {
            p.state != ProcState::Exited && matches!(vms::of_process(p), Some((_, Role::Memory)))
        })
        .count();
    match running {
        0 => "None running".to_string(),
        n => format!("{n} running"),
    }
}

/// Whether a virtual machine runs: one of its processes is there.
pub fn any(snap: &Snapshot) -> bool {
    snap.processes
        .iter()
        .any(|p| p.state != ProcState::Exited && vms::of_process(p).is_some())
}

fn weak(text: impl Into<String>) -> RichText {
    RichText::new(text).color(theme::TEXT_WEAK)
}

/// The most WSL's machine may take, with where that is from.
fn wsl_limit(wsl: &Wsl, snap: &Snapshot) -> String {
    match wsl.memory_limit {
        Some(limit) => format!("{} (.wslconfig)", fmt::bytes(limit)),
        None => format!(
            "{} (WSL's default: half of this PC's memory)",
            fmt::bytes(snap.system.memory.total / 2)
        ),
    }
}

/// From how much more is set aside for a machine than it has in memory
/// that is worth a word.
const SET_ASIDE_WORTH: u64 = 2 << 30;

/// What Windows has set aside for a machine, where that is much more
/// than the machine has in memory.
pub(crate) fn set_aside(vm: &Vm, snap: &Snapshot) -> Option<(u64, u64)> {
    let held = vms::holds(vm, &snap.processes)?;
    let committed = vms::committed(vm, &snap.processes)?;
    (committed >= held.saturating_add(SET_ASIDE_WORTH)).then_some((committed, held))
}

/// Why a machine has less in memory than is set aside for it, after a
/// sentence that says how much.
pub(crate) const SET_ASIDE_HINT: &str = "What the machine has not touched for long, Windows took \
                                         out of memory, as it does with any program. It still \
                                         counts against the commit limit.";

/// What a machine's memory is, in a sentence.
fn memory_words(vm: &Vm, read: &Vms, snap: &Snapshot) -> String {
    let held = vms::holds(vm, &snap.processes);
    // Of a machine whose memory is a process's: what is set aside for it
    // as well, which is what the commit limit counts.
    let in_memory = |bytes: u64| match set_aside(vm, snap) {
        Some((committed, _)) => format!(
            "{} in memory now, {} set aside for it",
            fmt::bytes(bytes),
            fmt::bytes(committed)
        ),
        None => format!("{} in memory now", fmt::bytes(bytes)),
    };
    match (vm.kind, held) {
        (VmKind::HyperV, Some(bytes)) => format!(
            "{} now. It is in use and counted to no process: vmmem shows none of it.",
            fmt::bytes(bytes)
        ),
        (VmKind::Wsl, Some(bytes)) => match &read.wsl {
            Some(wsl) => format!(
                "{}, of the {} it may take",
                in_memory(bytes),
                wsl_limit(wsl, snap)
            ),
            None => in_memory(bytes),
        },
        (_, Some(bytes)) => in_memory(bytes),
        (_, None) => "Not told".to_string(),
    }
}

/// What a machine's memory is held against when asking what most of it
/// is: what is set aside for it, or what it has in memory where that is
/// more.
pub(crate) fn whole(vm: &Vm, snap: &Snapshot) -> Option<u64> {
    vms::committed(vm, &snap.processes).max(vms::holds(vm, &snap.processes))
}

/// What Linux does with its machine's memory, in a sentence.
fn linux_words(linux: &LinuxMemory) -> String {
    format!(
        "{} for its programs  ·  {} for files it keeps cached",
        fmt::bytes(linux.used),
        fmt::bytes(linux.cache)
    )
}

/// Whether most of what WSL's machine holds is files Linux keeps cached,
/// and nothing has been set up to give them back.
pub(crate) fn cache_could_go(wsl: &Wsl, held: Option<u64>) -> bool {
    let unset = wsl.reclaim.as_deref().is_none_or(|r| r == "disabled");
    unset
        && wsl.linux.is_some_and(|linux| {
            linux.cache >= CACHE_WORTH && held.is_some_and(|held| linux.cache >= held / 2)
        })
}

pub(crate) const CACHE_HINT: &str = "Most of this is files Linux keeps cached. It gives them up only when \
                          asked: wsl --shutdown ends the machine, and autoMemoryReclaim in \
                          .wslconfig has WSL ask whenever the machine is idle.";

fn distributions_words(wsl: &Wsl) -> String {
    let names = |running: bool| {
        wsl.distributions
            .iter()
            .filter(|d| d.running == running && d.version == 2)
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (running, stopped) = (names(true), names(false));
    match (running.is_empty(), stopped.is_empty()) {
        (false, false) => format!("{running}  ·  not running: {stopped}"),
        (false, true) => running,
        (true, false) => format!("None running  ·  not running: {stopped}"),
        (true, true) => "None".to_string(),
    }
}

/// Docker's containers in a machine: how many and what they use, then the
/// largest.
fn containers(ui: &mut Ui, docker: &Docker) {
    let all = docker.containers.len() + docker.more;
    ui.add_space(4.0);
    ui.label(weak(format!(
        "{all} Docker container{}, using {} together",
        if all == 1 { "" } else { "s" },
        fmt::bytes(docker.memory())
    )))
    .on_hover_text(format!(
        "As its engine says ({}): what each uses, without the files Linux keeps cached for it.",
        docker.engine
    ));
    for (i, c) in docker.containers.iter().take(CONTAINERS).enumerate() {
        widgets::row(ui, i, |ui| {
            widgets::cell(ui, 200.0, Align::Min, |ui| {
                ui.add(Label::new(&c.name).truncate())
                    .on_hover_text(format!("{}\n{}", c.name, c.image));
            });
            widgets::text(
                ui,
                70.0,
                Align::Max,
                c.memory.map_or_else(|| "—".to_string(), fmt::bytes),
            );
            ui.add(Label::new(weak(&c.status)).truncate());
        });
    }
    let rest = all.saturating_sub(CONTAINERS.min(docker.containers.len()));
    if rest > 0 {
        ui.label(
            RichText::new(format!("and {rest} more"))
                .size(theme::META)
                .color(theme::TEXT_DIM),
        );
    }
}

/// For a machine's process whose machine is not among those read.
fn not_told(which: &Which, role: Role) -> String {
    let this = match role {
        Role::Memory => "a virtual machine's memory and processor time, shown as a process",
        Role::Worker => "the worker that runs a virtual machine",
    };
    match which {
        Which::Id(id) => {
            format!("This is {this}: the machine {id}. Which one that is was not told.")
        }
        Which::Name { .. } => format!(
            "This is {this}. Which machine it is of is told to an administrator only: run \
             Anabolic as administrator for its name and what it holds."
        ),
    }
}

/// The heading over the machines that are on: how many, and what they hold
/// together as far as that is told.
fn title(on: usize, told: usize, held: u64) -> String {
    let hold = |n: usize| if n == 1 { "holds" } else { "hold" };
    if told == on {
        format!("Virtual machines ({on} {} {})", hold(on), fmt::bytes(held))
    } else if told == 0 {
        format!("Virtual machines ({on} on)")
    } else {
        format!(
            "Virtual machines ({on} on, {told} of them {} {})",
            hold(told),
            fmt::bytes(held)
        )
    }
}

pub(crate) fn notes(ui: &mut Ui, read: &Vms) {
    for note in &read.notes {
        ui.label(RichText::new(note).size(theme::META).color(theme::TEXT_DIM));
    }
}

/// On a process of a virtual machine: which machine it is, what it holds
/// and what is in it. Nothing for every other process.
pub fn process_section(
    ui: &mut Ui,
    p: &ProcessInfo,
    snap: &Snapshot,
    view: &VmsView,
    out: &mut Vec<UiCmd>,
) {
    let Some((which, role)) = vms::of_process(p) else {
        return;
    };
    ui.add_space(8.0);
    ui.label(widgets::strong("Virtual machine", theme::BODY));
    let Some(read) = view.get() else {
        ui.label(weak("Reading\u{2026}"));
        return;
    };
    let Some(vm) = read.find(&which) else {
        ui.add(Label::new(weak(not_told(&which, role))).wrap());
        notes(ui, read);
        return;
    };
    // The keys as wide as those of the grid at the top of the tab, so that
    // the values stand under one another.
    let keys = ui
        .painter()
        .layout_no_wrap(
            "Command line".to_string(),
            egui::TextStyle::Body.resolve(ui.style()),
            theme::TEXT_WEAK,
        )
        .size()
        .x;
    Grid::new("virtual machine")
        .num_columns(2)
        .min_col_width(keys)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            let row = |ui: &mut Ui, key: &str, value: String| {
                ui.label(weak(key));
                ui.add(Label::new(value).wrap().selectable(true));
                ui.end_row();
            };
            row(
                ui,
                "Name",
                match vm.kind {
                    VmKind::HyperV => format!("{}  ·  Hyper-V", vm.name),
                    VmKind::Wsl => format!("{}  ·  Linux distributions run in it", vm.name),
                    VmKind::Other => vm.name.clone(),
                },
            );
            row(
                ui,
                "State",
                match vms::up(vm, &snap.processes, now_filetime()) {
                    Some(up) => format!("{}  ·  up {}", vm.state, fmt::days(up)),
                    None => vm.state.clone(),
                },
            );
            row(ui, "Memory", memory_words(vm, read, snap));
            if vm.kind == VmKind::Wsl
                && let Some(wsl) = &read.wsl
            {
                if let Some(linux) = &wsl.linux {
                    row(ui, "Linux uses", linux_words(linux));
                }
                row(ui, "Distributions", distributions_words(wsl));
                if let Some(reclaim) = &wsl.reclaim {
                    row(ui, "Gives memory back", format!("{reclaim} (.wslconfig)"));
                }
            }
            ui.label(weak("This process"));
            match role {
                Role::Memory => {
                    ui.add(
                        Label::new("The machine's memory and processor time, shown as a process")
                            .wrap(),
                    );
                }
                Role::Worker => {
                    ui.horizontal_wrapped(|ui| match vms::memory_process(vm, &snap.processes) {
                        Some(memory) => {
                            ui.label(
                                "The worker that runs it. Its memory and processor time \
                                     show as",
                            );
                            if ui
                                .link(format!("{} ({})", memory.name, memory.pid))
                                .clicked()
                            {
                                out.push(UiCmd::Select(Some(memory.key)));
                            }
                        }
                        None => {
                            ui.label("The worker that runs it");
                        }
                    });
                }
            }
            ui.end_row();
        });
    if set_aside(vm, snap).is_some() {
        ui.add(
            Label::new(
                RichText::new(SET_ASIDE_HINT)
                    .size(theme::META)
                    .color(theme::TEXT_DIM),
            )
            .wrap(),
        );
    }
    if vm.kind == VmKind::Wsl
        && let Some(wsl) = &read.wsl
        && cache_could_go(wsl, whole(vm, snap))
    {
        ui.add(
            Label::new(
                RichText::new(CACHE_HINT)
                    .size(theme::META)
                    .color(theme::TEXT_DIM),
            )
            .wrap(),
        );
    }
    if let Some(docker) = read.docker_in(vm) {
        containers(ui, docker);
    }
    if vm.kind == VmKind::Wsl || read.docker_in(vm).is_some() {
        ui.add_space(4.0);
        if ui
            .link("What runs in it")
            .on_hover_text(
                "Performance \u{203A} Virtual machines: the distributions and what keeps each \
                 running, the containers with what each uses, and the processes in Linux",
            )
            .clicked()
        {
            out.push(UiCmd::ShowPerf(crate::perf::PerfView::Vms));
        }
    }
    notes(ui, read);
}

/// On the Memory page: the machines that are on and what each holds.
/// Nothing where none runs.
pub fn memory_section(ui: &mut Ui, snap: &Snapshot, view: &VmsView, out: &mut Vec<UiCmd>) {
    if !any(snap) {
        return;
    }
    ui.add_space(10.0);
    let Some(read) = view.get() else {
        widgets::section(ui, "Virtual machines");
        ui.label(weak("Reading\u{2026}"));
        return;
    };
    // The one that holds most first: this is the Memory page.
    let mut on: Vec<&Vm> = read.machines.iter().filter(|m| m.on).collect();
    on.sort_by_key(|m| std::cmp::Reverse(vms::holds(m, &snap.processes)));
    let held: Vec<u64> = on
        .iter()
        .filter_map(|m| vms::holds(m, &snap.processes))
        .collect();
    ui.horizontal(|ui| {
        widgets::section(ui, &title(on.len(), held.len(), held.iter().sum()));
        ui.add_space(8.0);
        if ui
            .link("What is in them")
            .on_hover_text(
                "WSL's distributions and what keeps each running, Docker's containers with \
                 what each uses, the processes in Linux, and what their disks take",
            )
            .clicked()
        {
            out.push(UiCmd::ShowPerf(crate::perf::PerfView::Vms));
        }
    });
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
            // WSL's machine is called what its kind is.
            let kind = vm.kind.label();
            widgets::text(
                ui,
                70.0,
                Align::Min,
                RichText::new(if vm.name == kind { "" } else { kind }).color(theme::TEXT_DIM),
            );
            widgets::text(
                ui,
                100.0,
                Align::Max,
                vms::holds(vm, &snap.processes).map_or_else(|| "—".to_string(), fmt::bytes),
            );
            ui.add_space(12.0);
            let words = in_it(vm, read, snap);
            ui.add(Label::new(weak(&words)).truncate())
                .on_hover_text(words);
        });
    }
    // What is in memory is not all a machine costs: the commit limit
    // counts what is set aside for it.
    for vm in &on {
        if let Some((committed, held)) = set_aside(vm, snap) {
            ui.add(
                Label::new(
                    RichText::new(format!(
                        "{}: {} is set aside for it, {} of that in memory now. {SET_ASIDE_HINT}",
                        vm.name,
                        fmt::bytes(committed),
                        fmt::bytes(held)
                    ))
                    .size(theme::META)
                    .color(theme::TEXT_DIM),
                )
                .wrap(),
            );
        }
    }
    if let Some(wsl) = &read.wsl
        && on
            .iter()
            .any(|m| m.kind == VmKind::Wsl && cache_could_go(wsl, whole(m, snap)))
    {
        ui.label(
            RichText::new(format!("WSL 2: {CACHE_HINT}"))
                .size(theme::META)
                .color(theme::TEXT_DIM),
        );
    }
    if on.iter().any(|m| m.kind == VmKind::HyperV) {
        ui.label(
            RichText::new(
                "A Hyper-V machine's memory is in use and counted to no process: the lists \
                 below do not have it.",
            )
            .size(theme::META)
            .color(theme::TEXT_DIM),
        );
    }
    notes(ui, read);
}

/// What there is to say of a machine in one line, what tells most first:
/// what Linux does with the memory, what runs in it, how long it has run.
fn in_it(vm: &Vm, read: &Vms, snap: &Snapshot) -> String {
    let mut parts = Vec::new();
    if vm.state != "Running" {
        parts.push(vm.state.clone());
    }
    let wsl = read.wsl.as_ref().filter(|_| vm.kind == VmKind::Wsl);
    if let Some(linux) = wsl.and_then(|wsl| wsl.linux.as_ref()) {
        parts.push(format!("Linux uses {}", linux_words(linux)));
    }
    if let Some(docker) = read.docker_in(vm) {
        let all = docker.containers.len() + docker.more;
        parts.push(format!(
            "{all} Docker container{} using {}",
            if all == 1 { "" } else { "s" },
            fmt::bytes(docker.memory())
        ));
    }
    if let Some(wsl) = wsl {
        let running = wsl.distributions.iter().filter(|d| d.running).count();
        parts.push(format!(
            "{running} distribution{} running",
            if running == 1 { "" } else { "s" }
        ));
        parts.push(format!("may take {}", wsl_limit(wsl, snap)));
    }
    if let Some(up) = vms::up(vm, &snap.processes, now_filetime()) {
        parts.push(format!("up {}", fmt::days(up)));
    }
    parts.join("  ·  ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use anabolic_core::vms::Distribution;

    #[test]
    fn the_heading_says_what_is_told_of_the_machines() {
        let gb = |n: u64| fmt::bytes(n << 30);
        assert_eq!(
            title(1, 1, 4 << 30),
            format!("Virtual machines (1 holds {})", gb(4))
        );
        assert_eq!(
            title(4, 4, 54 << 30),
            format!("Virtual machines (4 hold {})", gb(54))
        );
        // What one holds is not told (to one who is no administrator).
        assert_eq!(
            title(4, 3, 20 << 30),
            format!("Virtual machines (4 on, 3 of them hold {})", gb(20))
        );
        assert_eq!(
            title(2, 1, 8 << 30),
            format!("Virtual machines (2 on, 1 of them holds {})", gb(8))
        );
        assert_eq!(title(2, 0, 0), "Virtual machines (2 on)");

        let id = Which::Id("5B5F90B5-6471-475E-B60F-398F465DDE9C".into());
        assert!(not_told(&id, Role::Worker).contains("the machine 5B5F90B5"));
        let name = Which::Name {
            kind: None,
            worker: 8,
        };
        assert!(not_told(&name, Role::Memory).contains("run Anabolic as administrator"));
    }

    #[test]
    fn says_which_distributions_run() {
        let wsl = |names: &[(&str, bool)]| Wsl {
            distributions: names
                .iter()
                .map(|(name, running)| Distribution {
                    name: name.to_string(),
                    version: 2,
                    running: *running,
                    ..Distribution::default()
                })
                .collect(),
            ..Wsl::default()
        };
        assert_eq!(
            distributions_words(&wsl(&[
                ("docker-desktop", true),
                ("Ubuntu", true),
                ("Old", false)
            ])),
            "docker-desktop, Ubuntu  ·  not running: Old"
        );
        assert_eq!(distributions_words(&wsl(&[("Ubuntu", true)])), "Ubuntu");
        assert_eq!(
            distributions_words(&wsl(&[("Ubuntu", false)])),
            "None running  ·  not running: Ubuntu"
        );
        assert_eq!(distributions_words(&wsl(&[])), "None");
    }

    #[test]
    fn says_when_the_cache_is_worth_giving_back() {
        let wsl = |cache: u64, reclaim: Option<&str>| Wsl {
            linux: Some(LinuxMemory {
                total: 48 << 30,
                used: 3 << 30,
                cache,
                free: 1 << 30,
                ..LinuxMemory::default()
            }),
            reclaim: reclaim.map(str::to_string),
            ..Wsl::default()
        };
        // Most of what the machine holds, and nothing set up.
        assert!(cache_could_go(&wsl(29 << 30, None), Some(35 << 30)));
        assert!(cache_could_go(
            &wsl(29 << 30, Some("disabled")),
            Some(35 << 30)
        ));
        // Set up already; too little to matter; the lesser part.
        assert!(!cache_could_go(
            &wsl(29 << 30, Some("gradual")),
            Some(35 << 30)
        ));
        assert!(!cache_could_go(&wsl(1 << 30, None), Some(2 << 30)));
        assert!(!cache_could_go(&wsl(5 << 30, None), Some(35 << 30)));
        // Linux was not heard, or what the machine holds is not known.
        assert!(!cache_could_go(&Wsl::default(), Some(35 << 30)));
        assert!(!cache_could_go(&wsl(29 << 30, None), None));
        assert_eq!(
            linux_words(&wsl(29 << 30, None).linux.unwrap()),
            "3.00 GB for its programs  ·  29.0 GB for files it keeps cached"
        );
    }
}
