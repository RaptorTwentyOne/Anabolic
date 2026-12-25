// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Video memory that has run out, and whether a program would still fit.
//!
//! A graphics card whose own memory is full keeps what does not fit in
//! system memory and reads it across PCIe, many times slower: the game
//! stutters, and nothing on screen says why. How full the card is tells
//! little by itself (a game takes what is there); what tells is the
//! memory programs wanted in it and did not get, which Windows counts
//! for each process. Here that is turned into an answer: which card is
//! full, which programs are short, who holds the rest; and before a game
//! is started, whether what it asks for would fit and what to close to
//! make room.

use std::collections::HashMap;
use std::sync::Arc;

use crate::model::{ProcKey, ProcState, Snapshot};

/// From how much kept out of a card's memory the card is called full:
/// drivers keep a little in system memory at all times.
pub const FULL: u64 = 64 << 20;
/// How much of the card's memory is in use when it is: a program that is
/// held short while the card has room is not a full card.
const NEARLY_PCT: u64 = 85;
/// A card that was full stays so down to these, so that the notice does
/// not come and go around the line.
const STILL_FULL: u64 = FULL / 2;
const STILL_NEARLY_PCT: u64 = 80;

/// A program's hold on a card's memory: all its processes together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holding {
    pub name: Arc<str>,
    pub bytes: u64,
    pub processes: usize,
    /// Its process with the most.
    pub key: ProcKey,
}

/// A card whose own memory is full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Full {
    /// Which card: its place in the system's list.
    pub gpu: usize,
    pub name: Arc<str>,
    pub used: u64,
    pub total: u64,
    /// What programs wanted in it and keep in system memory instead.
    pub spilled: u64,
    /// The programs that are short, the most first, with what each keeps
    /// in system memory.
    pub short: Vec<Holding>,
    /// Who holds the card's memory, the most first.
    pub holders: Vec<Holding>,
}

/// Programs' bytes on one card, by a measure of each process, the most
/// first. Processes that have exited are left out.
fn by_program(
    snap: &Snapshot,
    gpu: usize,
    bytes: impl Fn(&crate::gpu::ProcAdapter) -> u64,
) -> Vec<Holding> {
    // By name in small letters: the program, its bytes, its processes,
    // and its largest process with that one's bytes.
    let mut by: HashMap<String, (Holding, u64)> = HashMap::new();
    for p in &snap.processes {
        if p.state == ProcState::Exited {
            continue;
        }
        let Some(on) = snap
            .system
            .gpu_processes
            .get(&p.key)
            .and_then(|g| g.adapters.iter().find(|a| a.gpu == gpu))
        else {
            continue;
        };
        let bytes = bytes(on);
        if bytes == 0 {
            continue;
        }
        let (holding, largest) = by.entry(p.name.to_lowercase()).or_insert_with(|| {
            (
                Holding {
                    name: p.name.clone(),
                    bytes: 0,
                    processes: 0,
                    key: p.key,
                },
                0,
            )
        });
        holding.bytes += bytes;
        holding.processes += 1;
        if bytes > *largest {
            *largest = bytes;
            holding.key = p.key;
        }
    }
    let mut out: Vec<Holding> = by.into_values().map(|(holding, _)| holding).collect();
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Who holds a card's own memory, by program, the most first.
pub fn holders(snap: &Snapshot, gpu: usize) -> Vec<Holding> {
    by_program(snap, gpu, |a| a.dedicated)
}

/// The programs that are short of a card's memory, the most first, with
/// what each keeps in system memory instead.
pub fn short(snap: &Snapshot, gpu: usize) -> Vec<Holding> {
    by_program(snap, gpu, |a| a.spilled)
}

/// The card whose own memory is full, when one is: the one with the most
/// kept out of it. The processor's own graphics have no memory of their
/// own to fill. `already`: one was full a moment ago, which lowers the
/// line a little.
pub fn full(snap: &Snapshot, already: bool) -> Option<Full> {
    let (kept_out, pct) = if already {
        (STILL_FULL, STILL_NEARLY_PCT)
    } else {
        (FULL, NEARLY_PCT)
    };
    snap.system
        .gpus
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            !g.integrated
                && g.dedicated_total > 0
                && g.spilled >= kept_out
                && g.dedicated_used.saturating_mul(100) >= g.dedicated_total.saturating_mul(pct)
        })
        .max_by_key(|(_, g)| g.spilled)
        .map(|(gpu, g)| Full {
            gpu,
            name: g.name.clone(),
            used: g.dedicated_used,
            total: g.dedicated_total,
            spilled: g.spilled,
            short: short(snap, gpu),
            holders: holders(snap, gpu),
        })
}

/// Whether so much more would fit in a card's memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fit {
    /// In what is free now.
    Fits,
    /// Once these programs are closed, the largest first.
    AfterClosing(Vec<Holding>),
    /// Not even with every program closed: so much would be free then.
    Never { at_most: u64 },
}

/// Windows' own, which hold video memory and are not there to be closed.
const NOT_TO_CLOSE: [&str; 5] = [
    "dwm.exe",
    "csrss.exe",
    "winlogon.exe",
    "explorer.exe",
    "system",
];

/// The holders that closing would take out of a card's memory: not
/// Windows' own, and not `own`, this process.
pub fn closable(holders: &[Holding], own: u32) -> impl Iterator<Item = &Holding> {
    holders.iter().filter(move |h| {
        h.key.pid != own && !NOT_TO_CLOSE.contains(&h.name.to_ascii_lowercase().as_str())
    })
}

/// Whether `needed` bytes more would fit in a card with `total` of its own
/// memory, `used` of it in use. `holders`: who holds it, the most first.
/// `own`: this process, which is not offered to be closed either.
pub fn fit(total: u64, used: u64, holders: &[Holding], needed: u64, own: u32) -> Fit {
    let free = total.saturating_sub(used);
    if needed <= free {
        return Fit::Fits;
    }
    let closable = || closable(holders, own);
    let at_most = free + closable().map(|h| h.bytes).sum::<u64>();
    if needed > at_most {
        return Fit::Never { at_most };
    }
    // The largest first: the fewest programs to close.
    let mut close = Vec::new();
    let mut room = free;
    for holding in closable() {
        if room >= needed {
            break;
        }
        room += holding.bytes;
        close.push(holding.clone());
    }
    Fit::AfterClosing(close)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::{AdapterGpuStats, GpuProcessMap, ProcAdapter, ProcGpu};
    use crate::model::ProcessInfo;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

    fn process(pid: u32, name: &str) -> ProcessInfo {
        let key = ProcKey {
            pid,
            create_time: i64::from(pid),
        };
        ProcessInfo::blank(key, 0, name.into())
    }

    /// A machine with these processes: (pid, name, card, bytes held in
    /// the card's memory, bytes kept out of it).
    fn machine(cards: Vec<AdapterGpuStats>, held: &[(u32, &str, usize, u64, u64)]) -> Snapshot {
        let mut snap = Snapshot::empty(1, Arc::new(crate::history::History::new(4, 1, &[])));
        let mut map = GpuProcessMap::default();
        for &(pid, name, gpu, dedicated, spilled) in held {
            let p = process(pid, name);
            let entry: &mut ProcGpu = map.entry(p.key).or_default();
            entry.add(ProcAdapter {
                gpu,
                dedicated,
                spilled,
                shared: spilled,
                ..Default::default()
            });
            if !snap.processes.iter().any(|q| q.pid == pid) {
                snap.processes.push(p);
            }
        }
        snap.system.gpus = cards;
        crate::gpu::add_spilled(&mut snap.system.gpus, &map);
        snap.system.gpu_processes = Arc::new(map);
        snap
    }

    fn card(name: &str, used: u64, total: u64) -> AdapterGpuStats {
        AdapterGpuStats {
            name: name.into(),
            dedicated_used: used,
            dedicated_total: total,
            ..Default::default()
        }
    }

    #[test]
    fn a_card_is_full_when_programs_are_kept_out_of_it() {
        let snap = machine(
            vec![card("Example 16 GB", 16 * GB - 200 * MB, 16 * GB)],
            &[
                (100, "game.exe", 0, 11 * GB, 1200 * MB),
                (200, "browser.exe", 0, GB, 0),
                (204, "Browser.exe", 0, 2 * GB, 40 * MB),
                (300, "dwm.exe", 0, 700 * MB, 0),
            ],
        );
        let full = full(&snap, false).unwrap();
        assert_eq!((full.gpu, &*full.name), (0, "Example 16 GB"));
        assert_eq!(full.spilled, 1240 * MB);
        let told = |list: &[Holding]| -> Vec<(String, u64, usize, u32)> {
            list.iter()
                .map(|h| (h.name.to_string(), h.bytes, h.processes, h.key.pid))
                .collect()
        };
        // A program's processes are one, under the name of the first; its
        // largest process is the one to show.
        assert_eq!(
            told(&full.holders),
            vec![
                ("game.exe".to_string(), 11 * GB, 1, 100),
                ("browser.exe".to_string(), 3 * GB, 2, 204),
                ("dwm.exe".to_string(), 700 * MB, 1, 300),
            ]
        );
        // Only one of the browser's processes is short: it is named as
        // that one spells itself.
        assert_eq!(
            told(&full.short),
            vec![
                ("game.exe".to_string(), 1200 * MB, 1, 100),
                ("Browser.exe".to_string(), 40 * MB, 1, 204),
            ]
        );
    }

    #[test]
    fn a_card_with_room_or_a_little_kept_out_is_not_full() {
        // Drivers keep a little in system memory at all times.
        let little = machine(
            vec![card("Example", 16 * GB - 100 * MB, 16 * GB)],
            &[(100, "game.exe", 0, 15 * GB, 30 * MB)],
        );
        assert_eq!(full(&little, false), None);
        // Held short while the card has room: not the card's being full.
        let roomy = machine(
            vec![card("Example", 6 * GB, 16 * GB)],
            &[(100, "background.exe", 0, GB, 500 * MB)],
        );
        assert_eq!(full(&roomy, false), None);
        // The processor's own graphics have no memory of their own.
        let mut built_in = card("Built in", 500 * MB, 512 * MB);
        built_in.integrated = true;
        let own = machine(vec![built_in], &[(100, "game.exe", 0, 400 * MB, 900 * MB)]);
        assert_eq!(full(&own, false), None);
        // Of two full cards, the one with the most kept out of it.
        let two = machine(
            vec![
                card("First", 8 * GB, 8 * GB),
                card("Second", 12 * GB, 12 * GB),
            ],
            &[
                (100, "a.exe", 0, 7 * GB, 100 * MB),
                (200, "b.exe", 1, 11 * GB, 900 * MB),
            ],
        );
        assert_eq!(full(&two, false).map(|f| f.gpu), Some(1));
        // One that was full stays so a little below the line.
        let easing = machine(
            vec![card("Example", 13 * GB, 16 * GB)],
            &[(100, "game.exe", 0, 12 * GB, 40 * MB)],
        );
        assert_eq!(full(&easing, false), None);
        assert_eq!(full(&easing, true).map(|f| f.spilled), Some(40 * MB));
        // A process that has exited holds nothing.
        let mut gone = machine(
            vec![card("Example", 16 * GB, 16 * GB)],
            &[(100, "game.exe", 0, 15 * GB, GB)],
        );
        gone.processes[0].state = ProcState::Exited;
        assert!(holders(&gone, 0).is_empty());
    }

    fn holding(pid: u32, name: &str, bytes: u64) -> Holding {
        Holding {
            name: name.into(),
            bytes,
            processes: 1,
            key: ProcKey {
                pid,
                create_time: 0,
            },
        }
    }

    #[test]
    fn what_to_close_to_make_room_is_the_largest_first() {
        let holders = [
            holding(1, "game.exe", 6 * GB),
            holding(2, "browser.exe", 2 * GB),
            holding(3, "dwm.exe", GB),
            holding(4, "chat.exe", GB),
            holding(5, "anabolic.exe", 300 * MB),
        ];
        // 16 GB, 11 in use: 5 free.
        let fit = |needed| fit(16 * GB, 11 * GB, &holders, needed, 5);
        assert_eq!(fit(4 * GB), Fit::Fits);
        assert_eq!(fit(5 * GB), Fit::Fits);
        // One more than is free: the largest makes room alone.
        assert_eq!(
            fit(6 * GB),
            Fit::AfterClosing(vec![holding(1, "game.exe", 6 * GB)])
        );
        assert_eq!(
            fit(12 * GB),
            Fit::AfterClosing(vec![
                holding(1, "game.exe", 6 * GB),
                holding(2, "browser.exe", 2 * GB)
            ])
        );
        // Windows' own and Anabolic itself are not offered: 5 free and 9
        // that could be closed.
        assert_eq!(fit(15 * GB), Fit::Never { at_most: 14 * GB });
        assert_eq!(
            fit(14 * GB),
            Fit::AfterClosing(vec![
                holding(1, "game.exe", 6 * GB),
                holding(2, "browser.exe", 2 * GB),
                holding(4, "chat.exe", GB),
            ])
        );
        // More in use than the card has (a driver's count that runs
        // ahead): nothing is free, and nothing goes below zero.
        assert_eq!(
            super::fit(8 * GB, 9 * GB, &[], GB, 0),
            Fit::Never { at_most: 0 }
        );
    }
}
