// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Game sessions in the app: recording a game by itself, recording and
//! ending by hand, and telling about the session a recording left.

use anabolic_core::sessions::{Control, Started, Target};

use super::*;

impl App {
    /// Once a pass, with the window closed too.
    pub(super) fn session_logic(&mut self, ctx: &egui::Context) {
        let on = self.settings.record_sessions && self.elevated;
        for control in self.session_watch.step(
            on,
            &self.snapshot,
            self.front_game.as_ref(),
            self.sessions_dir.as_deref(),
            Instant::now(),
        ) {
            self.collector.send(Command::Session(control));
        }
        if let Some(ended) = self.snapshot.system.session_ended.clone()
            && ended.count != self.session_told
        {
            self.session_told = ended.count;
            self.stutters.sessions.ended(&ended);
            match (&ended.kept, &ended.error) {
                (_, Some(e)) => self.toasts.error(format!(
                    "The session of {} could not be kept: {e}",
                    ended.program
                )),
                // One that began by itself and came to nothing (the game
                // only passed through the front) is not worth a word.
                (None, None) if ended.started == Started::Asked => self.toasts.info(format!(
                    "The recording of {} was too short to keep a session of.",
                    ended.program
                )),
                _ => {}
            }
        }
        let Some(entry) = self.stutters.sessions.poll(ctx) else {
            return;
        };
        let in_front = !self.hidden && ctx.input(|i| i.viewport().focused.unwrap_or(false));
        if in_front && self.settings.tab == Tab::Stutters && entry.summary.started == Started::Asked
        {
            // Asked for on the page and ended there: it opens.
            self.stutters.showing = crate::stutters_page::Showing::Sessions;
            self.stutters.sessions.show_session(entry.id);
            return;
        }
        let title = format!("Session recorded: {}", entry.summary.program);
        let text = crate::sessions_view::told(&entry.summary);
        match self.tray.as_ref().filter(|t| t.present()) {
            Some(tray) if !in_front => {
                tray.notify(
                    &title,
                    &format!("{text} It is under Stutters > Sessions."),
                    false,
                );
            }
            _ => self.toasts.info_with(
                format!("{title}. {text}"),
                "Open",
                UiCmd::ShowSession(entry.id),
            ),
        }
    }

    /// Records this process from now on; a recording under way ends first.
    pub(super) fn record_session(&mut self, pid: u32) {
        let Some(dir) = self.sessions_dir.clone() else {
            self.toasts
                .error("Sessions cannot be kept: there is no data folder.");
            return;
        };
        let Some(p) = self
            .snapshot
            .processes
            .iter()
            .find(|p| p.pid == pid && p.state != ProcState::Exited)
        else {
            self.toasts.error("That program has exited.");
            return;
        };
        self.collector.send(Command::Session(Control::Start {
            target: Target {
                key: p.key,
                name: p.name.clone(),
                started: Started::Asked,
            },
            dir,
        }));
    }

    /// Ends the recording under way and keeps its session.
    pub(super) fn stop_session(&mut self) {
        let Some(live) = self.snapshot.system.session.clone() else {
            return;
        };
        if live.started == Started::Game
            && let Some(p) = self.snapshot.processes.iter().find(|p| p.pid == live.pid)
        {
            // Or the game still in front would be recorded again at once.
            self.session_watch.ended_by_hand(p.key);
        }
        self.collector.send(Command::Session(Control::Stop(None)));
    }
}
