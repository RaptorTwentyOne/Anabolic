// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Recording a game's session by itself: begun once a game has been in
//! front for a few seconds, paused while it is not, ended when it has been
//! away for minutes (the collector ends it when the game exits). Only what
//! this began is paused or ended here; a recording someone asked for is
//! left alone, and none is begun while one runs.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anabolic_core::sessions::{Control, Started, Target};
use anabolic_core::{ProcKey, ProcState, Snapshot};

/// A game is recorded once it has been in front this long: passing through
/// one on the way to another window begins nothing.
const SETTLE: Duration = Duration::from_secs(5);
/// A recording whose game has been away from the front this long ends; its
/// next time in front is a new session.
const AWAY: Duration = Duration::from_secs(300);
/// A program in front that has drawn no frame of its own in this long is
/// not one to record: a browser's window is drawn by another process.
const SILENT: Duration = Duration::from_secs(20);
/// …and it is tried again after this long: it may have been loading.
const TRY_AGAIN: Duration = Duration::from_secs(300);
/// How long a recording asked for may take to show up in a refresh.
const SHOWS_WITHIN: Duration = Duration::from_secs(15);

/// The recording this began.
struct Own {
    key: ProcKey,
    asked: Instant,
    /// A refresh has shown it.
    seen: bool,
    paused: bool,
    /// Not in front since.
    away: Option<Instant>,
    /// In front and counting since, while it has drawn nothing.
    silent: Option<Instant>,
}

#[derive(Default)]
pub struct SessionWatch {
    own: Option<Own>,
    /// The game in front and since when, before it is recorded.
    candidate: Option<(ProcKey, Instant)>,
    /// Programs not recorded by themselves: until the moment given, or for
    /// as long as they run.
    skipped: Vec<(ProcKey, Option<Instant>)>,
    last_seq: u64,
}

impl SessionWatch {
    /// The recording that was ended by hand: its program is not recorded
    /// by itself again while it runs, or ending it would begin the next.
    pub fn ended_by_hand(&mut self, key: ProcKey) {
        if self.own.as_ref().is_some_and(|o| o.key == key) {
            self.own = None;
        }
        self.candidate = None;
        self.skip(key, None);
    }

    fn skip(&mut self, key: ProcKey, until: Option<Instant>) {
        self.skipped.retain(|(k, _)| *k != key);
        self.skipped.push((key, until));
    }

    /// Once per refresh: what to ask the collector. `game` is the game in
    /// front, `dir` where sessions are kept.
    pub fn step(
        &mut self,
        on: bool,
        snap: &Snapshot,
        game: Option<&(ProcKey, Arc<str>)>,
        dir: Option<&Path>,
        now: Instant,
    ) -> Vec<Control> {
        let mut out = Vec::new();
        if snap.seq == self.last_seq {
            return out;
        }
        self.last_seq = snap.seq;
        self.skipped.retain(|(key, until)| {
            until.is_none_or(|t| now < t)
                && snap
                    .find(*key)
                    .is_some_and(|p| p.state != ProcState::Exited)
        });
        let live = snap.system.session.as_deref();
        if let Some(own) = &mut self.own {
            let ours = live.filter(|l| l.pid == own.key.pid && l.started == Started::Game);
            let Some(ours) = ours else {
                // Ended (the game exited, a day went by, another recording
                // took its place), or not begun yet.
                if own.seen || now.duration_since(own.asked) >= SHOWS_WITHIN {
                    self.own = None;
                }
                return out;
            };
            own.seen = true;
            let key = own.key;
            if !on {
                out.push(Control::Stop(Some(key)));
                self.own = None;
                return out;
            }
            if game.is_some_and(|(k, _)| *k == key) {
                own.away = None;
                if std::mem::take(&mut own.paused) {
                    out.push(Control::Pause(false));
                }
                if ours.frames > 0 {
                    own.silent = None;
                } else if now.duration_since(*own.silent.get_or_insert(now)) >= SILENT {
                    out.push(Control::Stop(Some(key)));
                    self.own = None;
                    self.skip(key, Some(now + TRY_AGAIN));
                }
            } else {
                own.silent = None;
                if !std::mem::replace(&mut own.paused, true) {
                    out.push(Control::Pause(true));
                }
                if now.duration_since(*own.away.get_or_insert(now)) >= AWAY {
                    out.push(Control::Stop(Some(key)));
                    self.own = None;
                }
            }
            return out;
        }
        let (Some((key, name)), true, None, Some(dir)) = (game, on, live, dir) else {
            self.candidate = None;
            return out;
        };
        if self.skipped.iter().any(|(k, _)| k == key) {
            self.candidate = None;
            return out;
        }
        let since = match self.candidate {
            Some((k, since)) if k == *key => since,
            _ => {
                self.candidate = Some((*key, now));
                now
            }
        };
        if now.duration_since(since) >= SETTLE {
            self.candidate = None;
            self.own = Some(Own {
                key: *key,
                asked: now,
                seen: false,
                paused: false,
                away: None,
                silent: None,
            });
            out.push(Control::Start {
                target: Target {
                    key: *key,
                    name: name.clone(),
                    started: Started::Game,
                },
                dir: dir.to_path_buf(),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anabolic_core::ProcessInfo;
    use anabolic_core::history::History;
    use anabolic_core::sessions::Live;

    const GAME: ProcKey = ProcKey {
        pid: 100,
        create_time: 100,
    };

    fn game() -> (ProcKey, Arc<str>) {
        (GAME, "game.exe".into())
    }

    /// A refresh with the game running, and the recording under way if any.
    fn snapshot(seq: u64, live: Option<Live>) -> Snapshot {
        let mut snap = Snapshot::empty(1, Arc::new(History::new(4, 1, &[])));
        snap.seq = seq;
        snap.processes = vec![ProcessInfo::blank(GAME, 1, "game.exe".into())];
        snap.system.session = live.map(Arc::new);
        snap
    }

    fn live(started: Started, frames: u64) -> Live {
        Live {
            program: "game.exe".into(),
            pid: GAME.pid,
            started,
            frames,
            ..Default::default()
        }
    }

    fn words(controls: &[Control]) -> Vec<&'static str> {
        controls
            .iter()
            .map(|c| match c {
                Control::Start { .. } => "start",
                Control::Pause(true) => "pause",
                Control::Pause(false) => "go on",
                Control::Stop(_) => "stop",
            })
            .collect()
    }

    #[test]
    fn a_game_in_front_is_recorded_paused_while_away_and_ended_after_minutes() {
        let mut watch = SessionWatch::default();
        let dir = Path::new("sessions");
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let game = game();
        let mut seq = 1;
        let mut step = |watch: &mut SessionWatch, live, front: bool, secs| {
            seq += 1;
            let snap = snapshot(seq, live);
            let front = front.then_some(&game);
            words(&watch.step(true, &snap, front, Some(dir), at(secs)))
        };
        // In front, but not for long enough yet.
        assert!(step(&mut watch, None, true, 0).is_empty());
        assert!(step(&mut watch, None, true, 3).is_empty());
        assert_eq!(step(&mut watch, None, true, 5), ["start"]);
        // Asked for, not in a refresh yet: nothing is asked twice.
        assert!(step(&mut watch, None, true, 6).is_empty());
        let recording = || Some(live(Started::Game, 500));
        assert!(step(&mut watch, recording(), true, 7).is_empty());
        // Another window comes to the front, and the game back.
        assert_eq!(step(&mut watch, recording(), false, 60), ["pause"]);
        assert!(step(&mut watch, recording(), false, 61).is_empty());
        assert_eq!(step(&mut watch, recording(), true, 90), ["go on"]);
        // Away for five minutes: the session ends.
        assert_eq!(step(&mut watch, recording(), false, 100), ["pause"]);
        assert!(step(&mut watch, recording(), false, 399).is_empty());
        assert_eq!(step(&mut watch, recording(), false, 400), ["stop"]);
        // Its next time in front is a new one.
        assert!(step(&mut watch, None, true, 500).is_empty());
        assert_eq!(step(&mut watch, None, true, 505), ["start"]);
    }

    #[test]
    fn a_recording_someone_asked_for_is_left_alone() {
        let mut watch = SessionWatch::default();
        let dir = Path::new("sessions");
        let t0 = Instant::now();
        let game = game();
        for secs in 0..30 {
            let snap = snapshot(secs + 2, Some(live(Started::Asked, 500)));
            let asked = watch.step(
                true,
                &snap,
                Some(&game),
                Some(dir),
                t0 + Duration::from_secs(secs),
            );
            assert!(asked.is_empty(), "{:?}", words(&asked));
        }
    }

    #[test]
    fn what_draws_nothing_is_given_up_and_what_was_ended_by_hand_stays_ended() {
        let mut watch = SessionWatch::default();
        let dir = Path::new("sessions");
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let game = game();
        let mut seq = 1;
        let mut step = |watch: &mut SessionWatch, live, secs| {
            seq += 1;
            let snap = snapshot(seq, live);
            words(&watch.step(true, &snap, Some(&game), Some(dir), at(secs)))
        };
        assert!(step(&mut watch, None, 0).is_empty());
        assert_eq!(step(&mut watch, None, 5), ["start"]);
        // A browser in full screen: its window, another process' frames.
        let silent = || Some(live(Started::Game, 0));
        assert!(step(&mut watch, silent(), 6).is_empty());
        assert!(step(&mut watch, silent(), 25).is_empty());
        assert_eq!(step(&mut watch, silent(), 26), ["stop"]);
        // Not again for a while, then once more.
        assert!(step(&mut watch, None, 40).is_empty());
        assert!(step(&mut watch, None, 300).is_empty());
        assert!(step(&mut watch, None, 330).is_empty());
        assert_eq!(step(&mut watch, None, 335), ["start"]);
        assert!(step(&mut watch, Some(live(Started::Game, 900)), 336).is_empty());
        // Ended by hand: not begun again while the game runs.
        watch.ended_by_hand(GAME);
        assert!(step(&mut watch, None, 340).is_empty());
        assert!(step(&mut watch, None, 400).is_empty());
        assert!(step(&mut watch, None, 4000).is_empty());
    }

    #[test]
    fn switched_off_it_ends_what_it_began() {
        let mut watch = SessionWatch::default();
        let dir = Path::new("sessions");
        let t0 = Instant::now();
        let game = game();
        let front = Some(&game);
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        assert!(
            watch
                .step(true, &snapshot(2, None), front, Some(dir), at(0))
                .is_empty()
        );
        assert_eq!(
            words(&watch.step(true, &snapshot(3, None), front, Some(dir), at(5))),
            ["start"]
        );
        let recording = Some(live(Started::Game, 100));
        assert!(
            watch
                .step(
                    true,
                    &snapshot(4, recording.clone()),
                    front,
                    Some(dir),
                    at(6)
                )
                .is_empty()
        );
        assert_eq!(
            words(&watch.step(false, &snapshot(5, recording), front, Some(dir), at(7))),
            ["stop"]
        );
        assert!(
            watch
                .step(false, &snapshot(6, None), front, Some(dir), at(60))
                .is_empty()
        );
    }
}
