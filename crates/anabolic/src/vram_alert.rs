// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The notice that a graphics card's own memory is full: when it is
//! given, and what the bar, the notification and the Overview say.

use std::time::{Duration, Instant};

use anabolic_core::vram::{self, Full};

use crate::fmt;

/// How long a card is full before it is said: loading a level spills for
/// a moment and settles.
const LASTING: Duration = Duration::from_secs(10);
/// Closing a program is advised from this much of the card's memory.
const WORTH_CLOSING: u64 = 256 << 20;

#[derive(Default)]
pub struct VramAlert {
    full: Option<Full>,
    since: Option<Instant>,
    /// Its bar was closed: hidden until the card has room again.
    pub dismissed: bool,
    /// The notification was shown, or the window was up to show the bar.
    pub told: bool,
}

impl VramAlert {
    /// Whether a card counted as full at the last look, said yet or not.
    pub fn is_full(&self) -> bool {
        self.full.is_some()
    }

    /// Takes the latest look.
    pub fn update(&mut self, full: Option<Full>, now: Instant) {
        match full {
            Some(full) => {
                self.since.get_or_insert(now);
                self.full = Some(full);
            }
            None => *self = Self::default(),
        }
    }

    /// The full card, once it has stayed full long enough to be said.
    pub fn shown(&self, now: Instant) -> Option<&Full> {
        let since = self.since?;
        self.full
            .as_ref()
            .filter(|_| now.saturating_duration_since(since) >= LASTING)
    }
}

/// The card by its short name: "RTX 5080".
pub fn card(full: &Full) -> String {
    crate::overview_page::short_gpu_name(&full.name)
}

/// Who is short, and by how much.
pub fn short(full: &Full) -> String {
    let Some(most) = full.short.first() else {
        return format!(
            "{} that programs wanted in it is kept in system memory",
            fmt::bytes(full.spilled)
        );
    };
    let mut out = format!(
        "{} keeps {} of what it wanted there in system memory",
        most.name,
        fmt::bytes(most.bytes)
    );
    let others = &full.short[1..];
    let more: u64 = others.iter().map(|h| h.bytes).sum();
    match others {
        [] => {}
        [one] => out.push_str(&format!(", {} {}", one.name, fmt::bytes(one.bytes))),
        _ => out.push_str(&format!(
            ", {} other programs {}",
            others.len(),
            fmt::bytes(more)
        )),
    }
    out
}

/// What would make room: the program holding the most of the card's
/// memory that is not short itself, when closing it is worth it.
pub fn room(full: &Full, own: u32) -> Option<String> {
    vram::closable(&full.holders, own)
        .find(|h| !full.short.iter().any(|s| s.key == h.key))
        .filter(|h| h.bytes >= WORTH_CLOSING)
        .map(|h| format!("Closing {} would free {}", h.name, fmt::bytes(h.bytes)))
}

/// What the bar says after its title.
pub fn line(full: &Full, own: u32) -> String {
    let mut out = format!("{}: {}", card(full), short(full));
    if let Some(room) = room(full, own) {
        out.push_str("   ·   ");
        out.push_str(&room);
    }
    out
}

/// The notification's text, and the Overview's.
pub fn told(full: &Full, own: u32) -> String {
    format!(
        "{}, and the card reads it many times slower: games stutter. {}.",
        short(full),
        room(full, own)
            .unwrap_or_else(|| "Lower texture settings, or a lower resolution, make room".into())
    )
}

/// A made-up full card for trying the notice: the first card with memory
/// of its own and its real holders, the largest of them short.
#[cfg(debug_assertions)]
pub fn sample(snap: &anabolic_core::Snapshot) -> Option<Full> {
    let (gpu, g) = snap
        .system
        .gpus
        .iter()
        .enumerate()
        .find(|(_, g)| !g.integrated && g.dedicated_total > 0)?;
    let holders = vram::holders(snap, gpu);
    let spilled = 1400 << 20;
    let short = holders
        .first()
        .map(|h| vram::Holding {
            bytes: spilled,
            processes: 1,
            ..h.clone()
        })
        .into_iter()
        .collect();
    Some(Full {
        gpu,
        name: g.name.clone(),
        used: g.dedicated_total.saturating_sub(150 << 20),
        total: g.dedicated_total,
        spilled,
        short,
        holders,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anabolic_core::ProcKey;
    use anabolic_core::vram::Holding;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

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

    fn full(short: Vec<Holding>, holders: Vec<Holding>) -> Full {
        Full {
            gpu: 0,
            name: "NVIDIA GeForce RTX 4070".into(),
            used: 12 * GB - 100 * MB,
            total: 12 * GB,
            spilled: short.iter().map(|h| h.bytes).sum(),
            short,
            holders,
        }
    }

    #[test]
    fn it_is_said_once_it_has_lasted_and_until_there_is_room() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let card = || full(vec![holding(1, "game.exe", GB)], Vec::new());
        let mut alert = VramAlert::default();
        alert.update(Some(card()), at(0));
        assert!(alert.is_full());
        assert!(alert.shown(at(0)).is_none());
        alert.update(Some(card()), at(9));
        assert!(alert.shown(at(9)).is_none());
        alert.update(Some(card()), at(10));
        assert!(alert.shown(at(10)).is_some());
        // Closed, it stays closed while the card is full.
        alert.dismissed = true;
        alert.told = true;
        alert.update(Some(card()), at(60));
        assert!(alert.dismissed && alert.told);
        // Room again: the next time counts from its own start.
        alert.update(None, at(61));
        assert!(!alert.is_full() && !alert.dismissed && !alert.told);
        alert.update(Some(card()), at(62));
        assert!(alert.shown(at(70)).is_none());
        assert!(alert.shown(at(72)).is_some());
    }

    #[test]
    fn it_names_who_is_short_and_what_would_make_room() {
        let holders = vec![
            holding(1, "game.exe", 8 * GB),
            holding(2, "browser.exe", 2 * GB),
            holding(3, "dwm.exe", GB),
            holding(4, "chat.exe", 300 * MB),
        ];
        let one = full(vec![holding(1, "game.exe", 1200 * MB)], holders.clone());
        assert_eq!(
            line(&one, 9),
            "RTX 4070: game.exe keeps 1.17 GB of what it wanted there in system memory   ·   \
             Closing browser.exe would free 2.00 GB"
        );
        assert_eq!(
            told(&one, 9),
            "game.exe keeps 1.17 GB of what it wanted there in system memory, and the card \
             reads it many times slower: games stutter. Closing browser.exe would free 2.00 GB."
        );
        // The program that is short is not the one to close, and neither
        // are Windows' own or Anabolic itself.
        let browser_too = full(
            vec![
                holding(1, "game.exe", 1200 * MB),
                holding(2, "browser.exe", 100 * MB),
            ],
            holders.clone(),
        );
        assert_eq!(
            short(&browser_too),
            "game.exe keeps 1.17 GB of what it wanted there in system memory, browser.exe 100 MB"
        );
        assert_eq!(
            room(&browser_too, 9).as_deref(),
            Some("Closing chat.exe would free 300 MB")
        );
        assert_eq!(room(&browser_too, 4), None);
        assert!(
            told(&browser_too, 4)
                .ends_with("Lower texture settings, or a lower resolution, make room.")
        );
        let many = full(
            vec![
                holding(1, "game.exe", GB),
                holding(2, "browser.exe", 100 * MB),
                holding(4, "chat.exe", 28 * MB),
            ],
            holders,
        );
        assert_eq!(
            short(&many),
            "game.exe keeps 1.00 GB of what it wanted there in system memory, 2 other programs 128 MB"
        );
        // No process is counted short (the card's count alone says so).
        let nobody = Full {
            spilled: 500 * MB,
            ..full(Vec::new(), Vec::new())
        };
        assert_eq!(
            short(&nobody),
            "500 MB that programs wanted in it is kept in system memory"
        );
    }
}
