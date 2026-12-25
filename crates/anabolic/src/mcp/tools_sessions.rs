// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Game sessions: recording one program's frames with what each stutter was
//! spent on, and reading the sessions kept.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anabolic_core::collector::Command;
use anabolic_core::evidence::Cause;
use anabolic_core::model::{ProcKey, ProcState};
use anabolic_core::sessions::{
    Control, Ended, Entry, Live, Session, SessionStutter, Started, Store, Summary, Target, compare,
};
use crossbeam_channel::Sender;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::handler::{AnabolicMcp, blocking, fail, ok, progress};
use super::{Trace, json};
use crate::settings::McpKind;

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct RecordSessionArgs {
    /// The process to record. Give this or name; with neither, the program
    /// in front that draws frames.
    pub pid: Option<u32>,
    /// The program's file name (game.exe).
    pub name: Option<String>,
    /// "record" (the default): record for `seconds` and answer with the
    /// session. "start": begin and answer at once. "stop": end the
    /// recording under way and answer with its session.
    pub action: Option<String>,
    /// How long to record with action "record" (5 to 3600, default 30).
    pub seconds: Option<u32>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct SessionsArgs {
    /// One session in full, by its id from the list. Without it, the list.
    pub id: Option<String>,
    /// Only this program's sessions (its file name).
    pub program: Option<String>,
    /// How many of the list, the latest first (default 20).
    pub limit: Option<u32>,
}

const RECORD_SESSION: &str = "Records a game session: every frame one program draws, and for \
each stutter what the processors ran meanwhile, so the answer says what the late frames were \
spent on: the program's own work (which thread, in which module), a driver's interrupts (which \
driver), another program on its processors, Windows moving video memory, or waiting (on the \
graphics card, the disk, video memory that did not fit). Answers with the session: frame rate, \
1 % and 0.1 % lows, the stutters grouped by cause with their beat if they come at equal \
intervals, what the machine did meanwhile, the graphics driver and Windows build, and how it \
compares with the same program's session before. Sound that dropped out while the program had \
sound running is counted (sound_dropouts) and set against the stutters: Windows names the \
stream that ran dry, not its program, and what drops out in a recording's last three seconds \
comes too late to be counted. Give pid or name, or neither for the program \
in front. action=\"record\" (the default) records for `seconds` (5 to 3600, default 30) and \
reports progress; for a longer play use action=\"start\", let the user play, then \
action=\"stop\". The session is kept and listed by get_sessions. Windows only. Nothing is \
opened or injected: frames come from the graphics runtimes' own events and the rest from the \
kernel's sampling profiler (as administrator; without it only the frames are recorded). The \
traces cost some CPU while recording.";

const GET_SESSIONS: &str = "The game sessions Anabolic kept (recorded from its Stutters page, \
by record_session, or by themselves when a game is played, if the user turned that on), the \
latest first: each with its program, when and how long, frame rate, 1 % low, stutters and what \
most of them had in common, and the graphics driver and Windows build it ran on. With id, one \
session in full: its verdict in sentences, the stutters by cause, how often its sound \
dropped out, the longest stutters one by \
one with the threads, drivers and programs that ran during each, a timeline, the energy the \
processor and the graphics card drew (their own meters; the rest of the PC is not measured), \
and how it compares with the session before. Use it for \"it stuttered last night\" or \"is it worse \
since the driver update\". Also says whether a session is being recorded now.";

/// Ends the recording if the call that began it is dropped before it could
/// (its client went away).
struct StopOnDrop {
    collector: Sender<Command>,
    key: ProcKey,
    armed: bool,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if self.armed {
            let _ = self
                .collector
                .send(Command::Session(Control::Stop(Some(self.key))));
        }
    }
}

fn r1(x: f32) -> f64 {
    (f64::from(x) * 10.0).round() / 10.0
}

fn r2(x: f32) -> f64 {
    (f64::from(x) * 100.0).round() / 100.0
}

fn started_by(started: Started) -> &'static str {
    match started {
        Started::Asked => "asked",
        Started::Game => "a game came to the front",
    }
}

fn machine_json(m: &anabolic_core::sessions::Machine) -> Value {
    json!({
        "windows": m.os,
        "processor": m.cpu,
        "graphics_card": m.gpu,
        "graphics_driver": m.gpu_driver,
        "memory_bytes": m.memory,
    })
}

fn window_json(w: &anabolic_core::sessions::Window) -> Value {
    json!({
        "monitor": w.monitor, "refresh_hz": w.refresh_hz,
        "size": [w.width, w.height], "fullscreen": w.fullscreen,
    })
}

pub(super) fn summary_json(entry: &Entry) -> Value {
    let s = &entry.summary;
    json!({
        "id": entry.id,
        "program": s.program,
        "began": json::unix(s.began),
        "seconds": s.ended.saturating_sub(s.began),
        "played_seconds": r1(s.played),
        "started_by": started_by(s.started),
        "fps": r1(s.fps),
        "low_1_percent_fps": r1(s.low1_fps()),
        "low_01_percent_fps": r1(s.low01_fps()),
        "longest_frame_ms": r1(s.longest_ms),
        "stutters": s.stutters,
        "stutters_per_minute": r2(s.per_minute()),
        "most_stutters": s.cause,
        "most_stutters_count": s.cause.as_ref().map(|_| s.cause_stutters),
        "every_seconds": s.every_secs.map(r2),
        "graphics_driver": s.machine.gpu_driver,
        "windows": s.machine.os,
    })
}

fn live_json(live: &Live) -> Value {
    json!({
        "program": &*live.program,
        "pid": live.pid,
        "started_by": started_by(live.started),
        "began": json::unix(live.began),
        "seconds": r1(live.secs),
        "played_seconds": r1(live.played),
        "frames": live.frames,
        "fps": r1(live.fps),
        "low_1_percent_fps": if live.low1_ms > 0.0 { r1(1000.0 / live.low1_ms) } else { 0.0 },
        "stutters": live.stutters,
        "paused": live.paused,
        "processors_sampled": live.sampled,
        "not_sampled_because": live.unsampled.as_deref(),
        "latest_stutters": live.recent.iter().map(stutter_json).collect::<Vec<_>>(),
    })
}

fn stutter_json(s: &SessionStutter) -> Value {
    let cause = s.cause();
    let mut out = json!({
        "at_seconds": r1(s.at),
        "frame_ms": r1(s.frame_ms),
        "usual_frame_ms": r1(s.typical_ms),
        "cause": cause.title(),
        "explained": cause.sentence(),
    });
    if !s.started.is_empty() {
        out["programs_started"] = json!(s.started);
    }
    let Some(e) = &s.evidence else {
        return out;
    };
    if cause == Cause::Unknown {
        return out;
    }
    out["own_ms"] = json!(r1(e.own_ms));
    out["own_usual_ms"] = json!(r1(e.own_usual_ms));
    out["threads"] = e
        .threads
        .iter()
        .take(3)
        .map(|t| {
            json!({
                "tid": t.tid, "presents_the_frames": t.presents,
                "ms": r1(t.ms), "usual_ms": r1(t.usual_ms),
                "in": t.places.iter().take(3).map(|p| json!({
                    "module": p.module, "ms": r1(p.ms), "kernel": p.kernel,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let drivers: Vec<Value> = e
        .drivers
        .iter()
        .filter(|d| d.ms >= 0.5 || d.longest_us >= 500.0)
        .take(3)
        .map(|d| {
            json!({
                "driver": d.driver, "inside": d.inside,
                "ms": r2(d.ms), "usual_ms": r2(d.usual_ms),
                "on_the_program_ms": r2(d.on_program_ms),
                "longest_us": d.longest_us.round(),
            })
        })
        .collect();
    if !drivers.is_empty() {
        out["drivers"] = json!(drivers);
    }
    let others: Vec<Value> = e
        .others
        .iter()
        .filter(|o| o.ms >= 1.0)
        .take(3)
        .map(|o| json!({ "name": o.name, "ms": r1(o.ms), "usual_ms": r1(o.usual_ms) }))
        .collect();
    if !others.is_empty() {
        out["other_programs_on_its_processors"] = json!(others);
    }
    out["processors_busy"] = json!(r1(e.busy));
    out
}

/// A timeline in at most this many slices: an assistant reads every number.
const SLICES: usize = 60;

fn timeline_json(s: &Session) -> Value {
    let t = &s.timeline;
    let n = t.fps.len();
    let per = n.div_ceil(SLICES).max(1);
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len().max(1) as f32;
    let mean8 = |v: &[u8]| v.iter().map(|&x| u32::from(x)).sum::<u32>() / v.len().max(1) as u32;
    json!({
        "slice_seconds": t.secs as usize * per,
        "fps": t.fps.chunks(per).map(|c| mean(c).round()).collect::<Vec<_>>(),
        "longest_frame_ms": t.worst_ms.chunks(per)
            .map(|c| c.iter().copied().fold(0.0, f32::max).round()).collect::<Vec<_>>(),
        "cpu_percent": t.cpu.chunks(per).map(mean8).collect::<Vec<_>>(),
        "gpu_percent": t.gpu.chunks(per).map(mean8).collect::<Vec<_>>(),
    })
}

/// How many stutters are given one by one: the longest.
const LISTED: usize = 30;

/// A session in full. `earlier` are the same program's sessions before it,
/// the latest first.
pub(super) fn session_json(id: &str, s: &Session, earlier: &[Summary]) -> Value {
    let when = json::unix(s.began);
    let mut longest: Vec<&SessionStutter> = s.stutters.iter().collect();
    longest.sort_by(|a, b| b.frame_ms.total_cmp(&a.frame_ms));
    longest.truncate(LISTED);
    longest.sort_by(|a, b| a.at.total_cmp(&b.at));
    let d = &s.during;
    json!({
        "id": id,
        "program": s.program,
        "pid": s.pid,
        "started_by": started_by(s.started),
        "began": when,
        "seconds": s.ended.saturating_sub(s.began),
        "played_seconds": r1(s.played),
        "api": s.api,
        "window": s.window.as_ref().map(window_json),
        "frames": s.frames,
        "fps": r1(s.fps),
        "median_frame_ms": r2(s.median_ms),
        "low_1_percent_fps": r1(s.low1_fps()),
        "low_01_percent_fps": r1(s.low01_fps()),
        "longest_frame_ms": r1(s.longest_ms),
        "stutters": s.stutter_count,
        "stutters_per_minute": r2(s.per_minute()),
        "sound_dropouts": (s.sound.dropouts > 0).then(|| json!({
            "times": s.sound.dropouts,
            "longest_ms": r1(s.sound.longest_ms),
            "within_half_a_second_of_a_stutter": s.sound.with_stutters,
            "the_sound_devices_own": s.sound.device,
            "with_nothing_else_playing": s.sound.alone,
        })),
        "verdict": s.verdict(),
        "stutters_by_cause": s.causes().iter().map(|g| json!({
            "cause": g.title,
            "stutters": g.count,
            "late_ms": r1(g.late_ms),
            "every_seconds": g.pattern.map(|p| r2(p.every_secs)),
            "explained": g.example.sentence(),
        })).collect::<Vec<_>>(),
        "longest_stutters": longest.iter().map(|x| stutter_json(x)).collect::<Vec<_>>(),
        "during": {
            "cpu_percent": r1(d.cpu_avg), "cpu_most_percent": r1(d.cpu_max),
            "gpu_percent": r1(d.gpu_avg), "gpu_most_percent": r1(d.gpu_max),
            "gpu_hottest_c": d.gpu_temp_max.map(r1), "cpu_hottest_c": d.cpu_temp_max.map(r1),
            "video_memory_most_bytes": d.vram_peak, "video_memory_bytes": d.vram_total,
            "program_video_memory_kept_in_system_memory_bytes": d.spilled_peak,
            "memory_most_bytes": d.memory_peak, "memory_bytes": d.memory_total,
            "program_cpu_percent": r1(d.own_cpu_avg),
            "program_memory_most_bytes": d.own_memory_peak,
            "other_programs": d.background.iter()
                .map(|b| json!({ "name": b.name, "cpu_percent": r1(b.cpu) })).collect::<Vec<_>>(),
            "longest_dpc_or_interrupt": d.drivers.iter()
                .map(|x| json!({ "driver": x.driver, "us": x.highest_us.round() }))
                .collect::<Vec<_>>(),
        },
        "energy": d.energy.sentence().map(|said| json!({
            "watt_hours": r2(d.energy.wh()),
            "processor_watts": d.energy.cpu_watts().map(r1),
            "graphics_card_watts": d.energy.gpu_watts().map(r1),
            "said": said,
        })),
        "timeline": timeline_json(s),
        "machine": machine_json(&s.machine),
        "against_the_session_before": earlier.first().map(|before| json!({
            "id_began": json::unix(before.began),
            "differences": compare(&s.summary(), before),
        })),
        "processors_sampled": s.sampled,
        "lost_events": s.lost_events,
        "notes": s.notes,
        "report": s.text(when.as_str().unwrap_or(""), earlier),
    })
}

/// A kept session with the same program's sessions before it.
fn load(dir: PathBuf, id: String) -> Result<Value, String> {
    let store = Store::new(dir);
    let session = store.load(&id)?;
    let earlier: Vec<Summary> = store
        .list()
        .into_iter()
        .filter(|e| {
            e.id != id
                && e.summary.began <= session.began
                && e.summary.program.eq_ignore_ascii_case(&session.program)
        })
        .map(|e| e.summary)
        .collect();
    Ok(session_json(&id, &session, &earlier))
}

impl AnabolicMcp {
    fn sessions_dir(&self) -> Option<PathBuf> {
        self.shared.data_dir.as_ref().map(|d| d.join("sessions"))
    }

    /// The process to record: the one asked for, or the program in front
    /// that draws.
    async fn session_target(
        &self,
        args: &RecordSessionArgs,
        context: &RequestContext<RoleServer>,
    ) -> Result<(ProcKey, Arc<str>), String> {
        if let Some(pid) = args.pid {
            let snap = self.snapshot_with(pid).await;
            let process = json::find(&snap, pid).ok_or_else(|| json::no_process(pid))?;
            if process.state == ProcState::Exited {
                return Err(json::no_process(pid));
            }
            return Ok((process.key, process.name.clone()));
        }
        if let Some(name) = &args.name {
            let snap = self.snapshot().await;
            let bare = name.trim_end_matches(".exe");
            return snap
                .processes
                .iter()
                .filter(|p| p.state != ProcState::Exited)
                .filter(|p| {
                    p.name.eq_ignore_ascii_case(name)
                        || p.name.trim_end_matches(".exe").eq_ignore_ascii_case(bare)
                })
                // Of several, the one that draws: a game's helpers do not
                // use the graphics card.
                .max_by(|a, b| {
                    a.gpu
                        .total_cmp(&b.gpu)
                        .then(a.private_bytes.cmp(&b.private_bytes))
                })
                .map(|p| (p.key, p.name.clone()))
                .ok_or_else(|| format!("No process named {name} runs now."));
        }
        let snap = self.traced(Trace::Frames, 3, context).await;
        let Some(frames) = &snap.system.frames else {
            return Err(snap.system.frame_trace_error.clone().unwrap_or_else(|| {
                "Frames could not be watched here, so give the pid or the name of the program \
                 to record."
                    .into()
            }));
        };
        let drawing = frames
            .processes
            .iter()
            .max_by(|a, b| {
                let rank = |p: &anabolic_core::frames::ProcessFrames| {
                    let w = p.window.as_ref();
                    (
                        w.is_some_and(|w| w.foreground),
                        w.is_some_and(|w| w.fullscreen),
                    )
                };
                rank(a).cmp(&rank(b)).then(a.fps.total_cmp(&b.fps))
            })
            .ok_or(
                "No program is drawing frames now. Give the pid or the name of the one to record.",
            )?;
        let process =
            json::find(&snap, drawing.pid).ok_or_else(|| json::no_process(drawing.pid))?;
        Ok((process.key, process.name.clone()))
    }

    /// What became of the recording of `pid`, once the collector says: it
    /// is waited for a few seconds.
    async fn session_ended(&self, pid: u32, before: u64) -> Option<Arc<Ended>> {
        for _ in 0..80 {
            let snap = self.shared.snapshot.load_full();
            if let Some(ended) = &snap.system.session_ended
                && ended.count > before
                && ended.pid == pid
            {
                return Some(ended.clone());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        None
    }

    /// The answer for a recording that ended: its session, or why there is
    /// none.
    async fn session_answer(
        &self,
        dir: PathBuf,
        ended: Option<Arc<Ended>>,
    ) -> Result<CallToolResult, ErrorData> {
        let Some(ended) = ended else {
            return fail("The recording did not end in time; get_sessions will list it once kept.");
        };
        if let Some(e) = &ended.error {
            return fail(format!("The session could not be kept: {e}"));
        }
        let Some(id) = ended.kept.clone() else {
            return fail(format!(
                "Nothing was kept: {} drew too few frames while it was recorded to say anything \
                 about. A program must be drawing (not minimized) to be recorded.",
                ended.program
            ));
        };
        match blocking(move || load(dir, id)).await {
            Ok(session) => ok(session),
            Err(e) => fail(format!(
                "The session was kept but could not be read back: {e}"
            )),
        }
    }
}

#[tool_router(router = session_tools, vis = "pub(super)")]
impl AnabolicMcp {
    #[tool(
        description = RECORD_SESSION,
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn record_session(
        &self,
        Parameters(args): Parameters<RecordSessionArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Trace) {
            return refused;
        }
        if cfg!(not(windows)) {
            return fail(
                "Sessions are recorded on Windows only: Linux reports no frame times system-wide.",
            );
        }
        let Some(dir) = self.sessions_dir() else {
            return fail("Anabolic has no data folder here to keep sessions in.");
        };
        let action = args.action.as_deref().unwrap_or("record");
        if !matches!(action, "record" | "start" | "stop") {
            return fail(format!(
                "\"{action}\" is not an action: record, start or stop."
            ));
        }
        let snap = self.snapshot().await;
        let before = snap.system.session_ended.as_ref().map_or(0, |e| e.count);
        if action == "stop" {
            let Some(live) = &snap.system.session else {
                return fail("No session is being recorded.");
            };
            let _ = self
                .shared
                .collector
                .send(Command::Session(Control::Stop(None)));
            let ended = self.session_ended(live.pid, before).await;
            return self.session_answer(dir, ended).await;
        }
        if let Some(live) = &snap.system.session {
            return fail(format!(
                "A session of {} (PID {}) is already being recorded, {:.0} s so far. End it with \
                 action=\"stop\" first, or wait for it.",
                live.program, live.pid, live.secs
            ));
        }
        let (key, name) = match self.session_target(&args, &context).await {
            Ok(target) => target,
            Err(e) => return fail(e),
        };
        let _ = self.shared.collector.send(Command::Session(Control::Start {
            target: Target {
                key,
                name: name.clone(),
                started: Started::Asked,
            },
            dir: dir.clone(),
        }));
        if action == "start" {
            // The next refresh has it.
            for _ in 0..30 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let snap = self.shared.snapshot.load_full();
                if let Some(live) = snap.system.session.as_ref().filter(|l| l.pid == key.pid) {
                    return ok(json!({
                        "recording": live_json(live),
                        "next": "Let the user play, then call record_session with \
                                 action=\"stop\" for the session. It ends by itself when the \
                                 program exits.",
                    }));
                }
            }
            return fail(format!("The recording of {name} did not start."));
        }
        let secs = args.seconds.unwrap_or(30).clamp(5, 3600);
        let mut guard = StopOnDrop {
            collector: self.shared.collector.clone(),
            key,
            armed: true,
        };
        let mut seen = false;
        let mut frames = 0;
        for second in 1..=secs {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if context.ct.is_cancelled() {
                break;
            }
            let snap = self.shared.snapshot.load_full();
            match snap.system.session.as_ref().filter(|l| l.pid == key.pid) {
                Some(live) => {
                    seen = true;
                    frames = live.frames;
                    progress(
                        &context,
                        f64::from(second),
                        Some(f64::from(secs)),
                        format!(
                            "recording {name}: {second} of {secs} s, {:.0} fps, {} stutters",
                            live.fps, live.stutters
                        ),
                    )
                    .await;
                }
                // It ended by itself: the program exited, or the user
                // stopped it in the window.
                None if seen => break,
                None => {}
            }
            // Not a program that draws, or one minimized: no use waiting
            // the whole time for nothing.
            if second == 6 && frames == 0 {
                break;
            }
        }
        let _ = self
            .shared
            .collector
            .send(Command::Session(Control::Stop(Some(key))));
        guard.armed = false;
        let ended = self.session_ended(key.pid, before).await;
        self.session_answer(dir, ended).await
    }

    #[tool(
        description = GET_SESSIONS,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_sessions(
        &self,
        Parameters(args): Parameters<SessionsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let Some(dir) = self.sessions_dir() else {
            return fail("Anabolic has no data folder here.");
        };
        if let Some(id) = args.id {
            return match blocking(move || load(dir, id)).await {
                Ok(session) => ok(session),
                Err(e) => fail(format!(
                    "That session could not be read ({e}). get_sessions without id lists the \
                     ones kept."
                )),
            };
        }
        let limit = args.limit.unwrap_or(20).clamp(1, 100) as usize;
        let program = args.program;
        let entries = blocking(move || Store::new(dir).list()).await;
        let total = entries.len();
        let listed: Vec<Value> = entries
            .iter()
            .filter(|e| {
                program.as_deref().is_none_or(|p| {
                    e.summary.program.eq_ignore_ascii_case(p)
                        || e.summary
                            .program
                            .trim_end_matches(".exe")
                            .eq_ignore_ascii_case(p.trim_end_matches(".exe"))
                })
            })
            .take(limit)
            .map(summary_json)
            .collect();
        let snap = self.shared.snapshot.load_full();
        ok(json!({
            "sessions": listed,
            "kept": total,
            "recording_now": snap.system.session.as_deref().map(live_json),
        }))
    }
}
