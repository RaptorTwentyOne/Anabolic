// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! What keeps this PC awake, and what may wake it.
//!
//! A PC that never goes to sleep, or one that is on again in the middle
//! of the night, has a reason Windows knows: the programs, services and
//! drivers that asked it to stay awake (a video that plays, a download, a
//! sound stream left open), the timers set to wake it, the devices allowed
//! to. `powercfg` tells it in four commands, each a part, as text in a
//! terminal run as administrator. Here it is one answer: who holds the PC
//! awake now and why, which programs have the sound running that a sound
//! device's driver holds it for, whether it would sleep by itself at all,
//! what may wake it, and what woke it the last times.
//!
//! All of it is read from Windows' own lists: the kernel's power requests
//! and wake timers, the power plan, the devices' wake settings and the
//! System log. No process is opened and nothing is changed.

// What reads Windows' answers is kept here, apart from the calls, to be
// tried on any system; only Windows' side calls it.
#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
#[path = "windows/awake.rs"]
mod imp;

/// What a request asks of Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ask {
    /// The screen stays on.
    Display,
    /// The PC does not go to sleep by itself.
    System,
    /// Sleep becomes away mode: the screen and the sound go off and the
    /// PC runs on.
    AwayMode,
    /// The program runs on where Windows would pause it. On a PC that
    /// sleeps the old way it holds sleep off as System does.
    Execution,
    /// The processor is kept fast for it.
    PerfBoost,
    /// The lock screen stays lit.
    LockScreen,
}

/// What a request does to this PC's sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Effect {
    /// The PC does not go to sleep by itself.
    NoSleep,
    /// What looks like sleep is away mode: it runs on.
    AwayMode,
    /// The screen does not turn off by itself.
    ScreenOn,
    /// Neither: the PC sleeps as if it were not there.
    Neither,
}

impl Ask {
    /// In the order the kernel counts them.
    pub const KERNEL: [Ask; 6] = [
        Ask::Display,
        Ask::System,
        Ask::AwayMode,
        Ask::Execution,
        Ask::PerfBoost,
        Ask::LockScreen,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Ask::Display => "Display",
            Ask::System => "System",
            Ask::AwayMode => "Away mode",
            Ask::Execution => "Execution",
            Ask::PerfBoost => "Performance boost",
            Ask::LockScreen => "Lock screen",
        }
    }

    /// powercfg's heading for it.
    pub fn powercfg(self) -> &'static str {
        match self {
            Ask::Display => "DISPLAY",
            Ask::System => "SYSTEM",
            Ask::AwayMode => "AWAYMODE",
            Ask::Execution => "EXECUTION",
            Ask::PerfBoost => "PERFBOOST",
            Ask::LockScreen => "ACTIVELOCKSCREEN",
        }
    }

    /// What it does on this PC. `modern`: the PC sleeps the modern way
    /// (standby with the network on, S0). On one that sleeps the old way
    /// (S3) a request to run on is a request to stay awake: Windows says
    /// so of PowerRequestExecutionRequired.
    pub fn effect(self, modern: bool) -> Effect {
        match self {
            Ask::System => Effect::NoSleep,
            Ask::Execution if !modern => Effect::NoSleep,
            // Away mode is a thing of the old kind of sleep only.
            Ask::AwayMode if !modern => Effect::AwayMode,
            Ask::Display => Effect::ScreenOn,
            Ask::AwayMode | Ask::Execution | Ask::PerfBoost | Ask::LockScreen => Effect::Neither,
        }
    }

    /// What it is, for one that neither holds sleep off nor the screen on.
    pub fn meaning(self) -> &'static str {
        match self {
            Ask::Display => "Keeps the screen on.",
            Ask::System => "Keeps the PC from going to sleep by itself.",
            Ask::AwayMode => {
                "Turns sleep into away mode on a PC that sleeps the old way; this one does not."
            }
            Ask::Execution => {
                "Lets the program run on while the screen is off, where Windows would pause it. \
                 On this PC, which sleeps the modern way, that is no stay awake."
            }
            Ask::PerfBoost => "Asks for a faster processor for a moment. It holds off no sleep.",
            Ask::LockScreen => "Keeps the lock screen lit. It holds off no sleep.",
        }
    }
}

/// Who asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asker {
    /// A program: its file as the kernel names it
    /// (\Device\HarddiskVolume3\...\chrome.exe) and its process.
    Program { path: String, pid: u32 },
    /// A service: the file and the process that hosts it, and its name
    /// where Windows says which of the process's services it is.
    Service {
        path: String,
        pid: u32,
        name: Option<String>,
    },
    /// A driver: what it calls its device, and the device's instance path.
    /// Both empty for a driver that asks the old way, without a word on
    /// who it is ("Legacy Kernel Caller" in powercfg).
    Driver { name: String, device: String },
}

/// A path's last part.
fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

impl Asker {
    /// What to call it: "chrome.exe", "LanmanServer", "NVIDIA High
    /// Definition Audio".
    pub fn name(&self) -> String {
        match self {
            Asker::Program { path, .. } => file_name(path).to_string(),
            Asker::Service { path, name, .. } => match name {
                Some(name) => name.clone(),
                None => file_name(path).to_string(),
            },
            Asker::Driver { name, device } => {
                if !name.is_empty() {
                    name.clone()
                } else if !device.is_empty() {
                    device.clone()
                } else {
                    NAMELESS.to_string()
                }
            }
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Asker::Program { .. } => "Program",
            Asker::Service { .. } => "Service",
            Asker::Driver { .. } => "Driver",
        }
    }

    /// The process it is, or is hosted in.
    pub fn pid(&self) -> Option<u32> {
        match self {
            Asker::Program { pid, .. } | Asker::Service { pid, .. } => Some(*pid),
            Asker::Driver { .. } => None,
        }
    }

    /// A driver that does not say who it is.
    pub fn nameless(&self) -> bool {
        matches!(self, Asker::Driver { name, device } if name.is_empty() && device.is_empty())
    }
}

/// The sound running on one endpoint of a sound device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sound {
    /// The endpoint, as Windows' sound settings call it: "Speakers
    /// (Realtek USB Audio)".
    pub endpoint: String,
    /// It records: a microphone, a line in.
    pub recording: bool,
    /// The processes with a stream running on it; 0 stands for Windows'
    /// own sounds.
    pub pids: Vec<u32>,
}

/// One request that asks for something now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub asker: Asker,
    /// What it asks for now.
    pub asks: Vec<Ask>,
    /// Why, in its own words.
    pub reason: Option<String>,
    /// For the driver of a sound device: the sound that runs on it.
    pub sound: Vec<Sound>,
    /// How many requests alike it has: a program may hold several.
    pub times: u32,
}

impl Request {
    /// The most it does to this PC's sleep.
    pub fn effect(&self, modern: bool) -> Effect {
        self.asks
            .iter()
            .map(|a| a.effect(modern))
            .min()
            .unwrap_or(Effect::Neither)
    }
}

/// A timer set to wake the PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WakeTimer {
    pub asker: Asker,
    pub reason: Option<String>,
    /// When it is due, as a FILETIME.
    pub due: i64,
    /// It comes again every so many milliseconds; 0 for once.
    pub period_ms: u32,
}

/// What the power plan in use does without input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub name: String,
    /// The PC runs on its battery now: the plan's battery values count.
    pub on_battery: bool,
    /// Seconds without input until the screen turns off, the PC sleeps
    /// and hibernates; 0 for never, None where it could not be read.
    pub screen_off: Option<u32>,
    pub sleep: Option<u32>,
    pub hibernate: Option<u32>,
    /// Wake timers: 0 not allowed, 1 allowed, 2 only Windows' important
    /// ones.
    pub wake_timers: Option<u32>,
}

/// What woke the PC, as Windows wrote it down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WokeBy {
    /// Windows does not say.
    Unknown,
    PowerButton,
    SleepButton,
    /// Windows itself, to go on from sleep to hibernation.
    ToHibernate,
    /// Windows itself: it expected its user back.
    UserExpected,
    /// A device, by its name.
    Device(String),
    /// A wake timer: what it was for, and the file of who set it.
    Timer {
        what: String,
        owner: String,
    },
    /// A timer a driver set the old way.
    DriverTimer,
    /// Not told, but a timer was due.
    PerhapsTimer(String),
}

impl WokeBy {
    pub fn sentence(&self) -> String {
        match self {
            WokeBy::Unknown => "Windows does not say".to_string(),
            WokeBy::PowerButton => "The power button".to_string(),
            WokeBy::SleepButton => "The sleep button".to_string(),
            WokeBy::ToHibernate => "Windows itself, to go on from sleep to hibernation".to_string(),
            WokeBy::UserExpected => "Windows itself: it expected you back".to_string(),
            WokeBy::Device(name) if name.is_empty() => "A device".to_string(),
            WokeBy::Device(name) => format!("A device: {name}"),
            WokeBy::Timer { what, owner } => match (what.is_empty(), owner.is_empty()) {
                (true, true) => "A wake timer".to_string(),
                (true, false) => format!("A wake timer of {owner}"),
                (false, true) => format!("A wake timer: {what}"),
                (false, false) => format!("A wake timer of {owner}: {what}"),
            },
            WokeBy::DriverTimer => "A timer a driver set".to_string(),
            WokeBy::PerhapsTimer(what) if what.is_empty() => {
                "Windows does not say; perhaps a timer".to_string()
            }
            WokeBy::PerhapsTimer(what) => format!("Windows does not say; perhaps a timer: {what}"),
        }
    }
}

/// What woke it, from the System log's record of a wake: the kind of
/// source (the values of the Power-Troubleshooter provider's wake source
/// map), its text, and the owner of the timer.
pub(crate) fn woke_by(kind: u64, text: &str, owner: &str) -> WokeBy {
    // "Device -" and "Timer -" are followed by the name in the log's own
    // sentence; the name alone is kept.
    let text = text.trim().trim_start_matches('-').trim();
    match kind {
        1 => WokeBy::PowerButton,
        2 => WokeBy::SleepButton,
        3 => WokeBy::ToHibernate,
        4 => WokeBy::UserExpected,
        5 => WokeBy::Device(text.to_string()),
        6 => WokeBy::Timer {
            what: text.to_string(),
            owner: file_name(owner.trim()).to_string(),
        },
        7 => WokeBy::DriverTimer,
        8 => WokeBy::PerhapsTimer(text.to_string()),
        _ => WokeBy::Unknown,
    }
}

/// One time the PC slept and woke.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    /// When it went to sleep and when it woke, as FILETIMEs.
    pub slept: i64,
    pub woke: i64,
    pub by: WokeBy,
    /// It had hibernated, not slept.
    pub hibernated: bool,
}

/// Everything read at one time.
#[derive(Clone, Debug, Default)]
pub struct Awake {
    /// When it was read, as a FILETIME.
    pub at: i64,
    /// The requests that ask for something now; None where Windows does
    /// not tell (Anabolic is not elevated).
    pub requests: Option<Vec<Request>>,
    /// The timers set to wake the PC; None as above.
    pub timers: Option<Vec<WakeTimer>>,
    /// The devices allowed to wake it, by name.
    pub armed: Vec<String>,
    pub plan: Option<Plan>,
    /// The PC sleeps the modern way (standby with the network on, S0).
    pub modern: bool,
    /// The firmware offers sleep (S1 to S3), and hibernation is on.
    pub can_sleep: bool,
    pub can_hibernate: bool,
    /// The last times it slept and woke, newest first.
    pub wakes: Vec<Wake>,
    /// Why they are not known, when the System log could not be read.
    pub wakes_unknown: Option<String>,
    /// How far back the System log reaches, as a FILETIME.
    pub log_from: Option<i64>,
    /// What could not be read of who asks and of the timers, in
    /// sentences.
    pub notes: Vec<String>,
}

impl Awake {
    /// The requests with this effect on the PC's sleep.
    pub fn with(&self, effect: Effect) -> Vec<&Request> {
        self.requests
            .iter()
            .flatten()
            .filter(|r| r.effect(self.modern) == effect)
            .collect()
    }

    /// It would not go to sleep by itself now, whoever asks: the plan has
    /// sleep and hibernation at never.
    pub fn never_by_plan(&self) -> bool {
        self.plan
            .as_ref()
            .is_some_and(|p| p.sleep == Some(0) && matches!(p.hibernate, Some(0) | None))
    }

    /// The requests that ask for the screen, whatever else they ask: one
    /// that holds sleep off as well is among them.
    pub fn for_screen(&self) -> Vec<&Request> {
        self.requests
            .iter()
            .flatten()
            .filter(|r| r.asks.contains(&Ask::Display))
            .collect()
    }

    /// Who holds the PC awake now, each named once: the programs,
    /// services and drivers whose requests hold sleep off.
    pub fn holders(&self) -> Vec<String> {
        named_once(
            self.requests
                .iter()
                .flatten()
                .filter(|r| matches!(r.effect(self.modern), Effect::NoSleep | Effect::AwayMode)),
        )
    }

    /// Who keeps the screen on now, each named once.
    pub fn screen_holders(&self) -> Vec<String> {
        named_once(self.for_screen().into_iter())
    }

    /// What is to say of it in a line: for a list's entry.
    pub fn summary(&self) -> String {
        if self.requests.is_none() {
            return "What holds it awake".to_string();
        }
        match self.holders().len() {
            0 if self.never_by_plan() => "Set never to sleep".to_string(),
            0 => "Nothing holds it awake".to_string(),
            1 => "1 holds it awake".to_string(),
            n => format!("{n} hold it awake"),
        }
    }

    /// The answer in a sentence or two.
    pub fn verdict(&self) -> String {
        let holding = self.holders();
        let mut out = match (&self.requests, holding.len()) {
            (None, _) => "Who holds this PC awake is told to administrators only.".to_string(),
            (Some(_), 0) => "Nothing holds this PC awake now.".to_string(),
            (Some(_), _) => format!(
                "{} {} this PC from going to sleep by itself.",
                some_of(&holding),
                if holding.len() == 1 { "keeps" } else { "keep" }
            ),
        };
        if let Some(plan) = &self.plan {
            let after = |does: &str, would: &str, secs: u32| {
                if holding.is_empty() {
                    format!(
                        "By its power plan it {does} after {} without input.",
                        span(secs)
                    )
                } else {
                    format!(
                        "Otherwise it would {would} after {} without input.",
                        span(secs)
                    )
                }
            };
            let also = match (plan.sleep, plan.hibernate) {
                (Some(0), Some(0) | None) => Some(format!(
                    "It does not go to sleep by itself in any case: the power plan ({}) has \
                     sleep at never{}.",
                    plan.name,
                    if plan.on_battery { " on battery" } else { "" }
                )),
                (Some(secs), _) if secs > 0 => Some(after("sleeps", "sleep", secs)),
                (_, Some(secs)) if secs > 0 => Some(after("hibernates", "hibernate", secs)),
                _ => None,
            };
            if let Some(also) = also {
                out.push(' ');
                out.push_str(&also);
            }
        }
        // The screen is a question of its own: "why does it never turn off".
        let screen = self.screen_holders();
        if !screen.is_empty() {
            out.push_str(&format!(
                " {} {} the screen on.",
                some_of(&screen),
                if screen.len() == 1 { "keeps" } else { "keep" }
            ));
        }
        out
    }
}

/// The askers of some requests, each named once, in their order.
fn named_once<'a>(requests: impl Iterator<Item = &'a Request>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for r in requests {
        let name = r.asker.name();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// What a driver that asks without a name is called.
const NAMELESS: &str = "An unnamed driver";

/// Some names as a sentence lists them: the first three, and how many more
/// there are.
fn some_of(names: &[String]) -> String {
    let shown = names.len().min(3);
    let mut said: Vec<String> = names[..shown]
        .iter()
        .enumerate()
        .map(|(at, name)| {
            // Its capital is for where it begins the sentence.
            if at > 0 && name == NAMELESS {
                name.to_lowercase()
            } else {
                name.clone()
            }
        })
        .collect();
    if names.len() > shown {
        said.push(format!("{} more", names.len() - shown));
    }
    match said.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => said.concat(),
    }
}

/// Seconds as a plan's time without input reads: "never", "45 seconds",
/// "10 minutes", "1 hour", "1 hour 30 minutes".
pub fn span(secs: u32) -> String {
    let plural = |n: u32, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    match secs {
        0 => "never".to_string(),
        s if s < 60 => plural(s, "second"),
        s if s < 3600 => plural(s / 60, "minute"),
        s => {
            let (h, m) = (s / 3600, s % 3600 / 60);
            if m == 0 {
                plural(h, "hour")
            } else {
                format!("{} {}", plural(h, "hour"), plural(m, "minute"))
            }
        }
    }
}

/// What a plan allows of wake timers, in a few words.
pub fn wake_timers_label(setting: u32) -> &'static str {
    match setting {
        0 => "Not allowed",
        1 => "Allowed",
        2 => "Only Windows' important ones",
        _ => "Not known",
    }
}

/// Everything, read now: a quarter of a second, most of it for the
/// devices allowed to wake the PC and the System log. For a thread of its
/// own.
pub fn read() -> Awake {
    #[cfg(windows)]
    {
        imp::read(None)
    }
    #[cfg(not(windows))]
    {
        Awake {
            notes: vec![
                "This is read on Windows only. On Linux `systemd-inhibit --list` says who holds \
                 sleep off."
                    .to_string(),
            ],
            ..Default::default()
        }
    }
}

/// What changes from one moment to the next read anew (who asks, the wake
/// timers, the power plan), with the devices allowed to wake the PC and
/// its past wakes as they were read `before`: a few milliseconds.
pub fn again(before: &Awake) -> Awake {
    #[cfg(windows)]
    {
        imp::read(Some(before))
    }
    #[cfg(not(windows))]
    {
        before.clone()
    }
}

// ---- The kernel's lists ---------------------------------------------

/// Who asked, as the kernel's list has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    Driver { name: String, device: String },
    Program { path: String, pid: u32 },
    Service { path: String, pid: u32, tag: u32 },
}

/// Why, as the kernel's list has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    None,
    /// The words themselves.
    Text(String),
    /// A string of a file's resources, with what goes in its %1, %2.
    Resource {
        file: String,
        id: u16,
        inserts: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawRequest {
    /// How many times each kind is asked for, in the kernel's order.
    pub counts: [u32; 6],
    pub caller: Caller,
    pub reason: Reason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawTimer {
    /// Until it is due, in 100 ns.
    pub due_in: u64,
    pub period_ms: u32,
    pub caller: Caller,
    pub reason: Reason,
}

/// The most entries a list is believed to have: more says the bytes are
/// not what they are taken for.
const MOST: usize = 4096;
/// The longest text taken from a list, in UTF-16 units.
const LONGEST: usize = 2048;

/// The kernel's bytes, read with every bound checked: a layout that is
/// not the one known gives no answer, not a wrong one.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn get<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        self.0.get(at..at.checked_add(N)?)?.try_into().ok()
    }

    fn u16(&self, at: usize) -> Option<u16> {
        self.get(at).map(u16::from_le_bytes)
    }

    fn u32(&self, at: usize) -> Option<u32> {
        self.get(at).map(u32::from_le_bytes)
    }

    fn u64(&self, at: usize) -> Option<u64> {
        self.get(at).map(u64::from_le_bytes)
    }

    /// An offset stored in the list, from `base`.
    fn at(&self, base: usize, at: usize) -> Option<usize> {
        base.checked_add(usize::try_from(self.u64(at)?).ok()?)
    }

    /// A text that ends with a zero, and where the next one starts.
    fn text(&self, at: usize) -> Option<(String, usize)> {
        let mut units = Vec::new();
        let mut next = at;
        loop {
            let unit = self.u16(next)?;
            next += 2;
            if unit == 0 {
                break;
            }
            if units.len() == LONGEST {
                return None;
            }
            units.push(unit);
        }
        Some((String::from_utf16_lossy(&units), next))
    }

    /// The text an offset stored at `at` points to, from `base`; empty for
    /// an offset of zero.
    fn text_at(&self, base: usize, at: usize) -> Option<String> {
        if self.u64(at)? == 0 {
            return Some(String::new());
        }
        Some(self.text(self.at(base, at)?)?.0)
    }
}

/// Who asked and why: the block both lists carry for each entry. Its
/// offsets count from its own start, the reason's from the reason's.
///
/// +0x00 its size, +0x08 who (0 a driver, 1 a program, 2 a service),
/// +0x10 the offset of a name (the device's, or the file's), +0x18 the
/// offset of the device's path, or a process id and a service tag, +0x20
/// the offset of the reason (0 for none).
fn who_and_why(b: &Bytes, at: usize) -> Option<(Caller, Reason)> {
    let size = usize::try_from(b.u64(at)?).ok()?;
    // Everything it points to lies within it.
    if size < 0x28 || at.checked_add(size)? > b.0.len() {
        return None;
    }
    let inside = Bytes(&b.0[..at + size]);
    let name = inside.text_at(at, at + 0x10)?;
    let caller = match inside.u32(at + 8)? {
        0 => Caller::Driver {
            name,
            device: inside.text_at(at, at + 0x18)?,
        },
        1 => Caller::Program {
            path: name,
            pid: inside.u32(at + 0x18)?,
        },
        2 => Caller::Service {
            path: name,
            pid: inside.u32(at + 0x18)?,
            tag: inside.u32(at + 0x1c)?,
        },
        _ => return None,
    };
    let reason = if inside.u64(at + 0x20)? == 0 {
        Reason::None
    } else {
        let why = inside.at(at, at + 0x20)?;
        match inside.u32(why)? {
            // The words themselves: +8 their offset.
            1 => Reason::Text(inside.text_at(why, why + 8)?),
            // A resource: +8 the file's offset, +0x10 the string's id,
            // +0x14 how many texts go into it, +0x18 the offset of those
            // texts, one after another.
            2 => {
                let count = inside.u32(why + 0x14)? as usize;
                if count > 64 {
                    return None;
                }
                let mut inserts = Vec::with_capacity(count);
                if count > 0 {
                    let mut next = inside.at(why, why + 0x18)?;
                    for _ in 0..count {
                        let (text, after) = inside.text(next)?;
                        inserts.push(text);
                        next = after;
                    }
                }
                Reason::Resource {
                    file: inside.text_at(why, why + 8)?,
                    id: inside.u16(why + 0x10)?,
                    inserts,
                }
            }
            // A kind of reason not known: who asks is still told.
            _ => Reason::None,
        }
    };
    Some((caller, reason))
}

/// The kernel's list of power requests (NtPowerInformation's
/// GetPowerRequestList), as laid out since Windows 10 1607: the number of
/// requests, then as many offsets from the list's start; at each a mask
/// of the kinds the request can ask for, six counts (how many times each
/// kind is asked for now), four bytes unused, and at +0x20 who and why.
/// None when the bytes are not laid out so.
pub(crate) fn requests(list: &[u8]) -> Option<Vec<RawRequest>> {
    let b = Bytes(list);
    let count = usize::try_from(b.u64(0)?).ok()?;
    if count > MOST {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = b.at(0, 8 + 8 * i)?;
        let mut counts = [0u32; 6];
        for (kind, count) in counts.iter_mut().enumerate() {
            *count = b.u32(at.checked_add(4 + 4 * kind)?)?;
        }
        let (caller, reason) = who_and_why(&b, at.checked_add(0x20)?)?;
        out.push(RawRequest {
            counts,
            caller,
            reason,
        });
    }
    Some(out)
}

/// The kernel's list of wake timers (NtPowerInformation's WakeTimerList):
/// entries one after another, each with the offset of the next from its
/// own start (0 for the last), the time until it is due in 100 ns, its
/// period, and at +0x18 who and why. A list of none is all zeros.
pub(crate) fn timers(list: &[u8]) -> Option<Vec<RawTimer>> {
    let b = Bytes(list);
    let mut out = Vec::new();
    if list.is_empty() {
        return Some(out);
    }
    let mut at = 0usize;
    // An entry without a size: no timers, or no more of them.
    while b.u64(at.checked_add(0x18)?)? != 0 {
        let (caller, reason) = who_and_why(&b, at + 0x18)?;
        out.push(RawTimer {
            due_in: b.u64(at + 8)?,
            period_ms: b.u32(at + 0x10)?,
            caller,
            reason,
        });
        let next = usize::try_from(b.u64(at)?).ok()?;
        if next == 0 {
            break;
        }
        if out.len() > MOST {
            return None;
        }
        at = at.checked_add(next)?;
    }
    Some(out)
}

/// A resource string with its texts put in: "%1" and "%2", also written
/// "%1!s!", and "%%" for a percent sign.
pub(crate) fn fill(template: &str, inserts: &[String]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if let Some(stripped) = after.strip_prefix('%') {
            out.push('%');
            rest = stripped;
        } else if digits > 0 && digits <= 2 {
            let n: usize = after[..digits].parse().unwrap_or(0);
            let mut tail = &after[digits..];
            // A format between exclamation marks: "!s!", "!ws!".
            if let Some(format) = tail.strip_prefix('!')
                && let Some(end) = format.find('!')
                && (1..=8).contains(&end)
                && format[..end]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-+#*".contains(&c))
            {
                tail = &format[end + 1..];
            }
            match n.checked_sub(1).and_then(|i| inserts.get(i)) {
                Some(text) => out.push_str(text),
                // Nothing to put in: left as it was written.
                None => out.push_str(&rest[at..rest.len() - tail.len()]),
            }
            rest = tail;
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// The file a reason's string is in, when it is one of Windows' own: a
/// bare name is looked for in System32, and a full path is taken only
/// from under the Windows folder. Another file is not touched: a request
/// may name any, on any drive or another machine.
pub(crate) fn windows_file(name: &str, windows: &str) -> Option<String> {
    let name = name.trim().trim_matches('"').replace('/', "\\");
    let windows = windows.trim_end_matches('\\');
    if name.is_empty() || windows.is_empty() {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let full = if !name.contains('\\') && !name.contains(':') {
        format!("{windows}\\System32\\{name}")
    } else if let Some(rest) = ["%systemroot%\\", "%windir%\\", "\\systemroot\\"]
        .iter()
        .find_map(|prefix| {
            lower
                .strip_prefix(prefix)
                .map(|r| &name[name.len() - r.len()..])
        })
    {
        format!("{windows}\\{rest}")
    } else {
        name
    };
    let inside = full
        .to_ascii_lowercase()
        .strip_prefix(&windows.to_ascii_lowercase())
        .is_some_and(|rest| rest.starts_with('\\'));
    let climbs = full.split('\\').any(|part| part == "..");
    (inside && !climbs).then_some(full)
}

/// A raw request as one to show, when it asks for something now. `text`:
/// a string of a file's resources. `service`: the name of the service of
/// a process with this tag.
pub(crate) fn shown(
    raw: RawRequest,
    text: &mut dyn FnMut(&str, u16) -> Option<String>,
    service: &mut dyn FnMut(u32, u32) -> Option<String>,
) -> Option<Request> {
    let asks: Vec<Ask> = Ask::KERNEL
        .iter()
        .zip(raw.counts)
        .filter(|(_, count)| *count > 0)
        .map(|(ask, _)| *ask)
        .collect();
    if asks.is_empty() {
        return None;
    }
    Some(Request {
        asker: asker(raw.caller, service),
        asks,
        reason: reason(raw.reason, text),
        sound: Vec::new(),
        times: 1,
    })
}

/// The requests with those alike counted as one, in the order to show
/// them: what holds sleep off first, then by who asks.
pub(crate) fn alike(requests: Vec<Request>, modern: bool) -> Vec<Request> {
    let mut out: Vec<Request> = Vec::with_capacity(requests.len());
    for request in requests {
        match out.iter_mut().find(|r| {
            r.asker == request.asker && r.asks == request.asks && r.reason == request.reason
        }) {
            Some(same) => same.times += request.times,
            None => out.push(request),
        }
    }
    out.sort_by_cached_key(|r| {
        (
            r.effect(modern),
            r.asker.nameless(),
            r.asker.name().to_lowercase(),
        )
    });
    out
}

pub(crate) fn asker(caller: Caller, service: &mut dyn FnMut(u32, u32) -> Option<String>) -> Asker {
    match caller {
        Caller::Driver { name, device } => Asker::Driver { name, device },
        Caller::Program { path, pid } => Asker::Program { path, pid },
        Caller::Service { path, pid, tag } => Asker::Service {
            name: service(pid, tag).filter(|name| !name.is_empty()),
            path,
            pid,
        },
    }
}

pub(crate) fn reason(
    reason: Reason,
    text: &mut dyn FnMut(&str, u16) -> Option<String>,
) -> Option<String> {
    let said = match reason {
        Reason::None => return None,
        Reason::Text(words) => words.trim().to_string(),
        Reason::Resource { file, id, inserts } => fill(&text(&file, id)?, &inserts),
    };
    (!said.is_empty()).then_some(said)
}

/// The sound of a device's endpoints put to the request of its driver.
/// `sound`: each endpoint with the instance path of the device it is on.
pub(crate) fn with_sound(requests: &mut [Request], sound: &[(String, Sound)]) {
    for request in requests {
        let Asker::Driver { device, .. } = &request.asker else {
            continue;
        };
        if device.is_empty() {
            continue;
        }
        request.sound = sound
            .iter()
            .filter(|(of, s)| of.eq_ignore_ascii_case(device) && !s.pids.is_empty())
            .map(|(_, s)| s.clone())
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds the kernel's lists as they were read on Windows 11 (build
    /// 26300), with made-up callers.
    #[derive(Default)]
    struct Block(Vec<u8>);

    impl Block {
        fn u32(&mut self, v: u32) -> &mut Self {
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }

        fn u64(&mut self, v: u64) -> &mut Self {
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }

        fn set_u64(&mut self, at: usize, v: u64) {
            self.0[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }

        fn text(&mut self, s: &str) -> usize {
            let at = self.0.len();
            for unit in s.encode_utf16().chain([0]) {
                self.0.extend_from_slice(&unit.to_le_bytes());
            }
            at
        }

        fn align(&mut self) {
            while !self.0.len().is_multiple_of(8) {
                self.0.push(0);
            }
        }
    }

    enum Why<'a> {
        None,
        Text(&'a str),
        Resource(&'a str, u16, &'a [&'a str]),
    }

    /// Who and why, as a block of its own.
    fn block(caller: &Caller, why: &Why) -> Vec<u8> {
        let mut b = Block::default();
        b.u64(0); // the size, set at the end
        let (kind, name) = match caller {
            Caller::Driver { name, .. } => (0, name.as_str()),
            Caller::Program { path, .. } => (1, path.as_str()),
            Caller::Service { path, .. } => (2, path.as_str()),
        };
        b.u32(kind).u32(0);
        b.u64(0); // the name's offset
        match caller {
            Caller::Driver { .. } => b.u64(0),
            Caller::Program { pid, .. } => b.u32(*pid).u32(0),
            Caller::Service { pid, tag, .. } => b.u32(*pid).u32(*tag),
        };
        b.u64(0); // the reason's offset
        if !name.is_empty() {
            let at = b.text(name);
            b.set_u64(0x10, at as u64);
        }
        if let Caller::Driver { device, .. } = caller
            && !device.is_empty()
        {
            let at = b.text(device);
            b.set_u64(0x18, at as u64);
        }
        b.align();
        match why {
            Why::None => {}
            Why::Text(words) => {
                let at = b.0.len();
                b.set_u64(0x20, at as u64);
                b.u32(1).u32(0).u64(0x10);
                b.text(words);
            }
            Why::Resource(file, id, inserts) => {
                let at = b.0.len();
                b.set_u64(0x20, at as u64);
                b.u32(2).u32(0).u64(0x20);
                b.u32(u32::from(*id)).u32(inserts.len() as u32).u64(0);
                let file_at = b.text(file);
                assert_eq!(file_at - at, 0x20);
                let texts = b.0.len() - at;
                b.set_u64(at + 0x18, if inserts.is_empty() { 0 } else { texts as u64 });
                for text in *inserts {
                    b.text(text);
                }
            }
        }
        // As the kernel gives it: the size is to the last text's end.
        let size = b.0.len();
        b.set_u64(0, size as u64);
        b.align();
        b.0
    }

    fn request_list(entries: &[([u32; 6], Vec<u8>)]) -> Vec<u8> {
        let mut b = Block::default();
        b.u64(entries.len() as u64);
        for _ in entries {
            b.u64(0);
        }
        for (i, (counts, block)) in entries.iter().enumerate() {
            let at = b.0.len();
            b.set_u64(8 + 8 * i, at as u64);
            b.u32(0x3f);
            for count in counts {
                b.u32(*count);
            }
            b.u32(0);
            b.0.extend_from_slice(block);
        }
        b.0
    }

    fn timer_list(entries: &[(u64, u32, Vec<u8>)]) -> Vec<u8> {
        let mut b = Block::default();
        for (i, (due, period, block)) in entries.iter().enumerate() {
            let last = i + 1 == entries.len();
            b.u64(if last { 0 } else { 0x18 + block.len() as u64 });
            b.u64(*due).u32(*period).u32(0);
            b.0.extend_from_slice(block);
        }
        b.0
    }

    fn driver(name: &str, device: &str) -> Caller {
        Caller::Driver {
            name: name.into(),
            device: device.into(),
        }
    }

    fn program(path: &str, pid: u32) -> Caller {
        Caller::Program {
            path: path.into(),
            pid,
        }
    }

    const PLAYER: &str = r"\Device\HarddiskVolume3\Program Files\Player\player.exe";
    const HOST: &str = r"\Device\HarddiskVolume3\Windows\System32\svchost.exe";
    const SOUND_CARD: &str = r"HDAUDIO\FUNC_01&VEN_0000&DEV_0001\4&1234&0&0001";

    #[test]
    fn the_request_list_is_read_as_the_kernel_lays_it_out() {
        let service = Caller::Service {
            path: HOST.into(),
            pid: 4400,
            tag: 17,
        };
        let list = request_list(&[
            // A driver the old way: no name, no device, nothing more.
            ([0, 1, 0, 0, 0, 0], block(&driver("", ""), &Why::None)),
            (
                [0, 1, 0, 0, 0, 0],
                block(
                    &driver("Example High Definition Audio", SOUND_CARD),
                    &Why::Resource("mmres.dll", 900, &[]),
                ),
            ),
            (
                [1, 0, 0, 2, 0, 0],
                block(&program(PLAYER, 5120), &Why::Text("Playing video")),
            ),
            // One that asks for nothing now.
            (
                [0; 6],
                block(
                    &service,
                    &Why::Resource(
                        r"C:\Windows\System32\example.dll",
                        106,
                        &["first", "second"],
                    ),
                ),
            ),
        ]);
        let read = requests(&list).unwrap();
        assert_eq!(read.len(), 4);
        assert_eq!(read[0].counts, [0, 1, 0, 0, 0, 0]);
        assert_eq!(read[0].caller, driver("", ""));
        assert_eq!(read[0].reason, Reason::None);
        assert_eq!(
            read[1].caller,
            driver("Example High Definition Audio", SOUND_CARD)
        );
        assert_eq!(
            read[1].reason,
            Reason::Resource {
                file: "mmres.dll".into(),
                id: 900,
                inserts: vec![]
            }
        );
        assert_eq!(read[2].counts, [1, 0, 0, 2, 0, 0]);
        assert_eq!(read[2].caller, program(PLAYER, 5120));
        assert_eq!(read[2].reason, Reason::Text("Playing video".into()));
        assert_eq!(read[3].caller, service);
        assert_eq!(
            read[3].reason,
            Reason::Resource {
                file: r"C:\Windows\System32\example.dll".into(),
                id: 106,
                inserts: vec!["first".into(), "second".into()]
            }
        );
        // No requests at all.
        assert_eq!(requests(&0u64.to_le_bytes()), Some(vec![]));
    }

    #[test]
    fn bytes_that_are_not_the_list_give_no_answer() {
        let good = request_list(&[(
            [0, 1, 0, 0, 0, 0],
            block(&program(PLAYER, 5120), &Why::Text("Playing video")),
        )]);
        assert!(requests(&good).is_some());
        // Cut anywhere, it is not read: no text is taken from beyond it.
        for len in 0..good.len() - 8 {
            assert_eq!(requests(&good[..len]), None, "cut at {len}");
        }
        // A count no list has.
        let mut many = good.clone();
        many[..8].copy_from_slice(&(1u64 << 40).to_le_bytes());
        assert_eq!(requests(&many), None);
        // An offset that points outside.
        let mut out = good.clone();
        out[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(requests(&out), None);
        // A caller of a kind not known.
        let mut odd = good.clone();
        let at = 16 + 0x20 + 8;
        odd[at..at + 4].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(requests(&odd), None);
        // A name that points beyond the entry's own size.
        let mut far = good.clone();
        let at = 16 + 0x20 + 0x10;
        far[at..at + 8].copy_from_slice(&0x4000u64.to_le_bytes());
        assert_eq!(requests(&far), None);
        assert_eq!(requests(&[]), None);
    }

    #[test]
    fn the_wake_timer_list_is_read_one_entry_after_another() {
        let hour = 3600 * 10_000_000u64;
        let list = timer_list(&[
            (hour, 0, block(&program(PLAYER, 5120), &Why::None)),
            (
                2 * hour,
                0,
                block(
                    &Caller::Service {
                        path: HOST.into(),
                        pid: 4400,
                        tag: 9,
                    },
                    &Why::Resource(
                        "example.dll",
                        4,
                        &[r"NT TASK\Microsoft\Windows\Example\Nightly"],
                    ),
                ),
            ),
            (600_000_000, 0, block(&driver("", ""), &Why::None)),
        ]);
        let read = timers(&list).unwrap();
        assert_eq!(read.len(), 3);
        assert_eq!((read[0].due_in, read[0].period_ms), (hour, 0));
        assert_eq!(read[0].caller, program(PLAYER, 5120));
        assert_eq!(read[1].due_in, 2 * hour);
        assert_eq!(
            read[1].reason,
            Reason::Resource {
                file: "example.dll".into(),
                id: 4,
                inserts: vec![r"NT TASK\Microsoft\Windows\Example\Nightly".into()]
            }
        );
        assert_eq!(read[2].caller, driver("", ""));
        // No timers: nothing, or what the call leaves of a zeroed buffer.
        assert_eq!(timers(&[]), Some(vec![]));
        assert_eq!(timers(&[0u8; 4096]), Some(vec![]));
        // One that is cut is not read.
        assert_eq!(timers(&list[..list.len() - 24]), None);
    }

    #[test]
    fn a_request_is_shown_when_it_asks_for_something_now() {
        let mut text = |file: &str, id: u16| match (file, id) {
            ("mmres.dll", 900) => Some("An audio stream is currently in use.".to_string()),
            ("example.dll", 4) => Some("Windows will run '%1' at %2!s!.".to_string()),
            _ => None,
        };
        let mut service = |pid: u32, tag: u32| (pid == 4400 && tag == 17).then(|| "Example".into());
        let raw = |counts, caller, reason| RawRequest {
            counts,
            caller,
            reason,
        };
        let sound = shown(
            raw(
                [0, 1, 0, 0, 0, 0],
                driver("Example High Definition Audio", SOUND_CARD),
                Reason::Resource {
                    file: "mmres.dll".into(),
                    id: 900,
                    inserts: vec![],
                },
            ),
            &mut text,
            &mut service,
        )
        .unwrap();
        assert_eq!(sound.asks, vec![Ask::System]);
        assert_eq!(sound.asker.name(), "Example High Definition Audio");
        assert_eq!(
            sound.reason.as_deref(),
            Some("An audio stream is currently in use.")
        );
        let player = shown(
            raw(
                [1, 0, 0, 2, 0, 0],
                program(PLAYER, 5120),
                Reason::Text(" Playing video ".into()),
            ),
            &mut text,
            &mut service,
        )
        .unwrap();
        assert_eq!(player.asks, vec![Ask::Display, Ask::Execution]);
        assert_eq!(
            (player.asker.name().as_str(), player.asker.pid()),
            ("player.exe", Some(5120))
        );
        assert_eq!(player.reason.as_deref(), Some("Playing video"));
        // What a request to run on does depends on how the PC sleeps.
        assert_eq!(player.effect(false), Effect::NoSleep);
        assert_eq!(player.effect(true), Effect::ScreenOn);
        // A service is called by its name where Windows says which it is.
        let mut hosted = |tag| {
            shown(
                raw(
                    [0, 0, 1, 0, 0, 0],
                    Caller::Service {
                        path: HOST.into(),
                        pid: 4400,
                        tag,
                    },
                    Reason::Resource {
                        file: "example.dll".into(),
                        id: 4,
                        inserts: vec!["Nightly".into(), "03:00".into()],
                    },
                ),
                &mut text,
                &mut service,
            )
            .unwrap()
        };
        let named = hosted(17);
        assert_eq!(named.asker.name(), "Example");
        assert_eq!(
            named.reason.as_deref(),
            Some("Windows will run 'Nightly' at 03:00.")
        );
        assert_eq!(named.effect(false), Effect::AwayMode);
        assert_eq!(named.effect(true), Effect::Neither);
        assert_eq!(hosted(18).asker.name(), "svchost.exe");
        // A string that is not found is not shown as a file and a number.
        let unknown = shown(
            raw(
                [0, 1, 0, 0, 0, 0],
                driver("", ""),
                Reason::Resource {
                    file: "other.dll".into(),
                    id: 1,
                    inserts: vec![],
                },
            ),
            &mut text,
            &mut service,
        )
        .unwrap();
        assert_eq!(unknown.reason, None);
        assert!(unknown.asker.nameless());
        assert_eq!(unknown.asker.name(), "An unnamed driver");
        // One that asks for nothing now is left out.
        assert_eq!(
            shown(
                raw([0; 6], program(PLAYER, 1), Reason::None),
                &mut text,
                &mut service
            ),
            None
        );
    }

    #[test]
    fn texts_go_into_a_resource_string() {
        let inserts = vec!["one".to_string(), "two".to_string()];
        assert_eq!(fill("%1 and %2", &inserts), "one and two");
        assert_eq!(fill("%2!s!, then %1!ws!.", &inserts), "two, then one.");
        assert_eq!(fill("100 %% of %1", &inserts), "100 % of one");
        // Nothing to put in: left as it is written.
        assert_eq!(fill("%3 and %1", &inserts), "%3 and one");
        assert_eq!(fill("%1", &[]), "%1");
        assert_eq!(fill("50 % done", &[]), "50 % done");
        assert_eq!(fill("ends with %", &[]), "ends with %");
        assert_eq!(fill("  plain text \r\n", &[]), "plain text");
    }

    #[test]
    fn only_windows_own_files_are_read_for_a_reason() {
        let w = r"C:\Windows";
        assert_eq!(
            windows_file("mmres.dll", w).as_deref(),
            Some(r"C:\Windows\System32\mmres.dll")
        );
        assert_eq!(
            windows_file(r"c:\windows\system32\wiaservc.dll", w).as_deref(),
            Some(r"c:\windows\system32\wiaservc.dll")
        );
        assert_eq!(
            windows_file(r"%SystemRoot%\system32\schedsvc.dll", w).as_deref(),
            Some(r"C:\Windows\system32\schedsvc.dll")
        );
        assert_eq!(
            windows_file(r"\SystemRoot\System32\drivers\example.sys", w).as_deref(),
            Some(r"C:\Windows\System32\drivers\example.sys")
        );
        // Anything else is left alone.
        assert_eq!(windows_file(r"D:\Games\game.exe", w), None);
        assert_eq!(windows_file(r"\\server\share\reasons.dll", w), None);
        assert_eq!(windows_file(r"C:\WindowsOther\reasons.dll", w), None);
        assert_eq!(windows_file(r"C:\Windows\..\Users\x\reasons.dll", w), None);
        assert_eq!(windows_file("", w), None);
        assert_eq!(windows_file("mmres.dll", ""), None);
    }

    #[test]
    fn sound_is_put_to_the_request_of_its_device() {
        let mut requests = vec![
            Request {
                asker: Asker::Driver {
                    name: "Example High Definition Audio".into(),
                    device: SOUND_CARD.into(),
                },
                asks: vec![Ask::System],
                reason: None,
                sound: vec![],
                times: 1,
            },
            Request {
                asker: Asker::Driver {
                    name: String::new(),
                    device: String::new(),
                },
                asks: vec![Ask::System],
                reason: None,
                sound: vec![],
                times: 1,
            },
        ];
        let playing = Sound {
            endpoint: "Speakers (Example High Definition Audio)".into(),
            recording: false,
            pids: vec![0, 5120],
        };
        let silent = Sound {
            endpoint: "Digital Output".into(),
            recording: false,
            pids: vec![],
        };
        let other = Sound {
            endpoint: "Microphone".into(),
            recording: true,
            pids: vec![7],
        };
        with_sound(
            &mut requests,
            &[
                (SOUND_CARD.to_ascii_lowercase(), playing.clone()),
                (SOUND_CARD.into(), silent),
                (r"USB\VID_0001&PID_0002\1".into(), other),
            ],
        );
        assert_eq!(requests[0].sound, vec![playing]);
        assert!(requests[1].sound.is_empty());
    }

    fn holds(name: &str, asks: Vec<Ask>) -> Request {
        Request {
            asker: Asker::Program {
                path: format!(r"\Device\HarddiskVolume3\Apps\{name}"),
                pid: 1,
            },
            asks,
            reason: None,
            sound: vec![],
            times: 1,
        }
    }

    #[test]
    fn requests_alike_are_counted_as_one() {
        let mut second = holds("launcher.exe", vec![Ask::System]);
        second.reason = Some("Downloading".into());
        let merged = alike(
            vec![
                holds("clock.exe", vec![Ask::PerfBoost]),
                holds("launcher.exe", vec![Ask::System]),
                holds("Player.exe", vec![Ask::Display]),
                holds("launcher.exe", vec![Ask::System]),
                second.clone(),
                holds("launcher.exe", vec![Ask::System]),
                holds("browser.exe", vec![Ask::Execution]),
            ],
            false,
        );
        let told: Vec<(String, u32, Option<&str>)> = merged
            .iter()
            .map(|r| (r.asker.name(), r.times, r.reason.as_deref()))
            .collect();
        // What holds sleep off first, by name; then the screen; then the
        // rest. A request with another reason is another request.
        assert_eq!(
            told,
            vec![
                ("browser.exe".to_string(), 1, None),
                ("launcher.exe".to_string(), 3, None),
                ("launcher.exe".to_string(), 1, Some("Downloading")),
                ("Player.exe".to_string(), 1, None),
                ("clock.exe".to_string(), 1, None),
            ]
        );
    }

    #[test]
    fn names_are_listed_as_a_sentence_lists_them() {
        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(some_of(&names(&["a.exe"])), "a.exe");
        assert_eq!(some_of(&names(&["a.exe", "b.exe"])), "a.exe and b.exe");
        assert_eq!(
            some_of(&names(&["a.exe", NAMELESS, "c.exe"])),
            "a.exe, an unnamed driver and c.exe"
        );
        // It keeps its capital where it begins the sentence.
        assert_eq!(
            some_of(&names(&[NAMELESS, "b.exe"])),
            "An unnamed driver and b.exe"
        );
        assert_eq!(
            some_of(&names(&["a.exe", "b.exe", "c.exe", "d.exe", "e.exe"])),
            "a.exe, b.exe, c.exe and 2 more"
        );
        assert_eq!(some_of(&[]), "");
    }

    #[test]
    fn the_answer_is_told_in_a_sentence_or_two() {
        let plan = |sleep, hibernate| Plan {
            name: "Balanced".into(),
            sleep,
            hibernate,
            ..Default::default()
        };
        let mut a = Awake {
            requests: Some(vec![
                holds("player.exe", vec![Ask::Display, Ask::System]),
                holds("player.exe", vec![Ask::System]),
                holds("browser.exe", vec![Ask::Execution]),
                holds("clock.exe", vec![Ask::PerfBoost]),
            ]),
            plan: Some(plan(Some(1800), Some(0))),
            ..Default::default()
        };
        assert_eq!(
            a.verdict(),
            "player.exe and browser.exe keep this PC from going to sleep by itself. Otherwise \
             it would sleep after 30 minutes without input. player.exe keeps the screen on."
        );
        assert_eq!(a.summary(), "2 hold it awake");
        assert_eq!(a.holders(), ["player.exe", "browser.exe"]);
        // The one that asks for the screen and for the PC is told for both.
        assert_eq!(a.screen_holders(), ["player.exe"]);
        assert_eq!(a.for_screen().len(), 1);
        assert_eq!(a.with(Effect::ScreenOn).len(), 0);
        assert_eq!(a.with(Effect::NoSleep).len(), 3);
        assert_eq!(a.with(Effect::Neither).len(), 1);
        // Where the PC sleeps the modern way, running on is no stay awake.
        a.modern = true;
        assert_eq!(a.summary(), "1 holds it awake");
        assert_eq!(
            a.verdict(),
            "player.exe keeps this PC from going to sleep by itself. Otherwise it would sleep \
             after 30 minutes without input. player.exe keeps the screen on."
        );
        a.requests = Some(vec![holds("clock.exe", vec![Ask::Display])]);
        assert_eq!(
            a.verdict(),
            "Nothing holds this PC awake now. By its power plan it sleeps after 30 minutes \
             without input. clock.exe keeps the screen on."
        );
        // Nobody asks for the screen: nothing is said of it.
        a.requests = Some(vec![holds("clock.exe", vec![Ask::PerfBoost])]);
        assert_eq!(a.summary(), "Nothing holds it awake");
        a.plan = Some(plan(Some(0), Some(0)));
        assert_eq!(
            a.verdict(),
            "Nothing holds this PC awake now. It does not go to sleep by itself in any case: \
             the power plan (Balanced) has sleep at never."
        );
        assert!(a.never_by_plan());
        assert_eq!(a.summary(), "Set never to sleep");
        // Sleep at never, but hibernation after a while.
        a.plan = Some(plan(Some(0), Some(10800)));
        assert!(!a.never_by_plan());
        assert_eq!(
            a.verdict(),
            "Nothing holds this PC awake now. By its power plan it hibernates after 3 hours \
             without input."
        );
        // Not told to an account that is no administrator.
        a.requests = None;
        a.plan = None;
        assert_eq!(
            a.verdict(),
            "Who holds this PC awake is told to administrators only."
        );
        assert_eq!(a.summary(), "What holds it awake");
    }

    #[test]
    fn times_without_input_read_as_the_settings_do() {
        assert_eq!(span(0), "never");
        assert_eq!(span(45), "45 seconds");
        assert_eq!(span(60), "1 minute");
        assert_eq!(span(600), "10 minutes");
        assert_eq!(span(3600), "1 hour");
        assert_eq!(span(5400), "1 hour 30 minutes");
        assert_eq!(span(18000), "5 hours");
    }

    /// The values are those of the wake source map in the manifest of
    /// Microsoft-Windows-Power-Troubleshooter: 0 Unknown, 1 Power Button,
    /// 2 Sleep Button, 3 S4 Doze to Hibernate, 4 Predicted Presence User
    /// Return, 5 Device, 6 Timer, 7 Timer Set by Legacy Driver, 8 Unknown,
    /// but possibly due to timer.
    #[test]
    fn what_woke_it_is_told_from_the_logs_record() {
        assert_eq!(woke_by(1, "", "").sentence(), "The power button");
        assert_eq!(woke_by(2, "", "").sentence(), "The sleep button");
        assert_eq!(
            woke_by(5, "-Example Ethernet Controller", "").sentence(),
            "A device: Example Ethernet Controller"
        );
        assert_eq!(woke_by(5, "", "").sentence(), "A device");
        assert_eq!(
            woke_by(
                6,
                "- Windows will execute 'NT TASK\\Example\\Nightly' scheduled task that \
                 requested waking the computer.",
                r"\Device\HarddiskVolume3\Windows\System32\svchost.exe"
            )
            .sentence(),
            "A wake timer of svchost.exe: Windows will execute 'NT TASK\\Example\\Nightly' \
             scheduled task that requested waking the computer."
        );
        assert_eq!(woke_by(6, "", "").sentence(), "A wake timer");
        assert_eq!(woke_by(7, "", "").sentence(), "A timer a driver set");
        assert_eq!(
            woke_by(3, "", "").sentence(),
            "Windows itself, to go on from sleep to hibernation"
        );
        assert_eq!(woke_by(0, "", "").sentence(), "Windows does not say");
        assert_eq!(woke_by(99, "", "").sentence(), "Windows does not say");
        assert_eq!(
            woke_by(8, "", "").sentence(),
            "Windows does not say; perhaps a timer"
        );
    }
}
