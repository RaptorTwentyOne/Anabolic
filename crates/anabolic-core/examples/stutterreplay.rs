// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Weighs the long frames of a stutterprobe recording the way a recorded
//! session's stutters are weighed, to try the arithmetic on a real game's
//! trace after the fact.
//!
//! cargo run --release -p anabolic-core --example stutterreplay PREFIX

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::sync::Arc;

use anabolic_core::evidence::{Ask, Gathered, Held, Names, Sample, weigh};
use anabolic_core::sessions::pattern;

#[derive(Default)]
struct Trace {
    freq: i64,
    target: u32,
    samples: Vec<Sample>,
    held: Vec<Held>,
    owners: HashMap<u32, u32>,
    programs: HashMap<u32, Arc<str>>,
    /// (base, end, name) by base, the target's and the kernel's.
    own: Vec<(u64, u64, Arc<str>)>,
    kernel: Vec<(u64, u64, Arc<str>)>,
}

impl Names for Trace {
    fn owner(&self, tid: u32) -> Option<u32> {
        if tid == 0 {
            return Some(0);
        }
        self.owners.get(&tid).copied()
    }

    fn program(&self, pid: u32) -> Option<Arc<str>> {
        self.programs.get(&pid).cloned()
    }

    fn module(&self, pid: u32, ip: u64) -> Option<Arc<str>> {
        let table = if ip >= 0xFFFF_8000_0000_0000 {
            &self.kernel
        } else if pid == self.target {
            &self.own
        } else {
            return None;
        };
        let at = table.partition_point(|i| i.0 <= ip);
        table
            .get(at.checked_sub(1)?)
            .filter(|i| ip < i.1)
            .map(|i| i.2.clone())
    }
}

fn main() {
    let Some(prefix) = std::env::args().nth(1) else {
        eprintln!("usage: stutterreplay PREFIX");
        return;
    };
    let mut t = Trace::default();
    let kernel = std::fs::File::open(format!("{prefix}.kernel.tsv")).expect("the kernel file");
    for line in BufReader::new(kernel).lines().map_while(Result::ok) {
        let p: Vec<&str> = line.split('\t').collect();
        let int = |i: usize| p.get(i).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        let hex = |i: usize| {
            p.get(i)
                .and_then(|v| u64::from_str_radix(v, 16).ok())
                .unwrap_or(0)
        };
        match p[0] {
            "Q" => {
                t.freq = int(1);
                t.target = int(2) as u32;
            }
            "S" => t.samples.push(Sample {
                at: int(1),
                cpu: int(2) as u16,
                tid: int(3) as u32,
                ip: hex(4),
                weight: 1,
            }),
            "D" | "I" => {
                let (end, start) = (int(1), int(3));
                if start > 0 && end >= start && end - start < t.freq {
                    t.held.push(Held {
                        start,
                        end,
                        cpu: int(2) as u16,
                        routine: hex(4),
                    });
                }
            }
            "T" => {
                t.owners.insert(int(3) as u32, int(2) as u32);
            }
            "P" => {
                t.programs
                    .insert(int(2) as u32, p.get(3).copied().unwrap_or("").into());
            }
            "M" => {
                let owner = int(2) as u32;
                let (base, size) = (hex(3), hex(4));
                let path = p.get(5).copied().unwrap_or("");
                let name: Arc<str> = path.rsplit('\\').next().unwrap_or(path).into();
                if owner == 0 {
                    t.kernel.push((base, base + size, name));
                } else if owner == t.target {
                    t.own.push((base, base + size, name));
                }
            }
            _ => {}
        }
    }
    t.own.sort_by_key(|i| i.0);
    t.kernel.sort_by_key(|i| i.0);

    // The target's busiest swap chain: (time, thread) of each present.
    let mut chains: HashMap<String, Vec<(i64, u32)>> = HashMap::new();
    let frames = std::fs::File::open(format!("{prefix}.frames.tsv")).expect("the frames file");
    for line in BufReader::new(frames).lines().map_while(Result::ok) {
        let p: Vec<&str> = line.split('\t').collect();
        if p.len() >= 5 && p[2].parse::<u32>().ok() == Some(t.target) {
            chains
                .entry(p[4].to_string())
                .or_default()
                .push((p[1].parse().unwrap_or(0), p[3].parse().unwrap_or(0)));
        }
    }
    let Some(mut presents) = chains.into_values().max_by_key(|v| v.len()) else {
        eprintln!("the target made no presents");
        return;
    };
    presents.sort();
    let ticks_per_ms = t.freq as f64 / 1000.0;
    let ms = |ticks: i64| (ticks as f64 / ticks_per_ms) as f32;
    let mut lengths: Vec<f32> = presents.windows(2).map(|w| ms(w[1].0 - w[0].0)).collect();
    lengths.sort_by(f32::total_cmp);
    let typical = lengths[lengths.len() / 2];
    let from = t.samples.iter().map(|s| s.at).min().unwrap_or(0);
    println!(
        "{} presents, typical frame {typical:.2} ms; {} samples, {} held stretches",
        presents.len(),
        t.samples.len(),
        t.held.len()
    );
    let got = Gathered {
        samples: &t.samples,
        held: &t.held,
        from,
        ticks_per_ms,
        sample_ms: 1.0,
        cpus: 32,
    };
    let mut times = Vec::new();
    for w in presents.windows(2) {
        let length = ms(w[1].0 - w[0].0);
        if length <= (2.5 * typical).max(15.0) {
            continue;
        }
        let ask = Ask {
            pid: t.target,
            start: w[0].0,
            end: w[1].0,
            typical_ms: typical,
            presenter: w[1].1,
        };
        let e = weigh(&ask, &got, &t);
        times.push(ms(w[1].0 - from) / 1000.0);
        println!(
            "\nat {:7.3} s, {length:.1} ms: {}",
            ms(w[1].0 - from) / 1000.0,
            e.cause().sentence()
        );
        println!(
            "   own {:.1} ms (usual {:.1}), {:.1} processors busy, {:.0} ms to spare",
            e.own_ms, e.own_usual_ms, e.busy, e.spare_ms
        );
        for th in &e.threads {
            let places: Vec<String> = th
                .places
                .iter()
                .map(|p| format!("{} {:.0}", p.module, p.ms))
                .collect();
            println!(
                "   thread {}{}: {:.1} ms (usual {:.1}) in {}",
                th.tid,
                if th.presents { " (presents)" } else { "" },
                th.ms,
                th.usual_ms,
                places.join(", ")
            );
        }
        for o in &e.others {
            println!(
                "   other {}: {:.1} ms (usual {:.1})",
                o.name, o.ms, o.usual_ms
            );
        }
        for d in &e.drivers {
            println!(
                "   driver {}{}: {:.2} ms (usual {:.2}), {:.2} on the program, longest {:.0} µs",
                d.driver,
                d.inside
                    .as_ref()
                    .map_or(String::new(), |i| format!(" (inside {i})")),
                d.ms,
                d.usual_ms,
                d.on_program_ms,
                d.longest_us
            );
        }
        for s in &e.system {
            println!("   System in {}: {:.1} ms over usual", s.module, s.ms);
        }
    }
    println!("\nbeat: {:?}", pattern(&times));
}
