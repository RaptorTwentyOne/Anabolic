// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! What Docker's engine answers, as the JSON it is: a container's
//! counters, and what the engine keeps on its disk. Counted the way
//! `docker stats` and `docker system df` count, so the figures here are
//! the ones those print.

use std::collections::HashMap;
use std::time::Instant;

use serde_json::Value;

use super::{DockerSpace, Rates, Stored, clip};

/// The most ports listed of one container.
const PORTS: usize = 12;
/// Between two readings closer than this no rate is worked out.
const APART: f64 = 0.5;
/// Nor between two further apart than this: it would be of a time long
/// past.
const STALE: f64 = 120.0;

/// A container's counters as its /stats has them at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Figures {
    /// What it uses, without the files Linux keeps cached for it.
    pub memory: Option<u64>,
    /// The most it may use, as the engine tells it: all the machine has
    /// where none is set.
    pub limit: Option<u64>,
    /// The processor time it has had, and that of all its machine's
    /// processors together, in the same unit.
    pub cpu: Option<(u64, u64)>,
    pub tasks: Option<u32>,
    /// Bytes over all its networks.
    pub received: u64,
    pub sent: u64,
    /// Bytes from and to all its disks.
    pub read: u64,
    pub written: u64,
}

pub(crate) fn figures_of(json: &[u8]) -> Option<Figures> {
    let stats: Value = serde_json::from_slice(json).ok()?;
    let number = |value: &Value, path: &[&str]| -> Option<u64> {
        path.iter()
            .try_fold(value, |at, key| at.get(key))
            .and_then(Value::as_u64)
    };
    // As `docker stats` counts: what it uses less the files kept cached
    // for it, which Linux drops when the room is needed. A container of
    // Windows tells what it has to itself instead.
    let memory = number(&stats, &["memory_stats", "usage"])
        .map(|usage| {
            let cached = ["inactive_file", "total_inactive_file"]
                .iter()
                .find_map(|key| number(&stats, &["memory_stats", "stats", *key]))
                .unwrap_or(0);
            usage.saturating_sub(cached)
        })
        .or_else(|| number(&stats, &["memory_stats", "privateworkingset"]));
    let cpu = number(&stats, &["cpu_stats", "cpu_usage", "total_usage"])
        .zip(number(&stats, &["cpu_stats", "system_cpu_usage"]));
    let (mut received, mut sent) = (0u64, 0u64);
    if let Some(networks) = stats.get("networks").and_then(Value::as_object) {
        for network in networks.values() {
            received = received.saturating_add(number(network, &["rx_bytes"]).unwrap_or(0));
            sent = sent.saturating_add(number(network, &["tx_bytes"]).unwrap_or(0));
        }
    }
    let (mut read, mut written) = (0u64, 0u64);
    let moved = stats
        .get("blkio_stats")
        .and_then(|b| b.get("io_service_bytes_recursive"))
        .and_then(Value::as_array);
    for entry in moved.into_iter().flatten() {
        let bytes = number(entry, &["value"]).unwrap_or(0);
        match entry.get("op").and_then(Value::as_str) {
            Some(op) if op.eq_ignore_ascii_case("read") => read = read.saturating_add(bytes),
            Some(op) if op.eq_ignore_ascii_case("write") => written = written.saturating_add(bytes),
            _ => {}
        }
    }
    Some(Figures {
        memory,
        limit: number(&stats, &["memory_stats", "limit"]),
        cpu,
        tasks: number(&stats, &["pids_stats", "current"])
            .map(|n| n.min(u64::from(u32::MAX)) as u32),
        received,
        sent,
        read,
        written,
    })
}

/// A container's counters at one reading, and what they told then.
#[derive(Debug)]
struct Seen {
    at: Instant,
    figures: Figures,
    told: (Option<f32>, Option<Rates>),
}

/// The containers' counters at the reading before.
#[derive(Debug, Default)]
pub(crate) struct Before {
    seen: HashMap<String, Seen>,
}

impl Before {
    /// Takes a container's counters as read at `at`: says what share of
    /// its machine's processors it had since those before, and what it
    /// moved in a second, and keeps these. None for both at its first
    /// reading, and for either where its counters started anew.
    pub(crate) fn take(
        &mut self,
        id: &str,
        now: &Figures,
        at: Instant,
    ) -> (Option<f32>, Option<Rates>) {
        let Some(seen) = self.seen.get_mut(id) else {
            self.seen.insert(
                id.to_string(),
                Seen {
                    at,
                    figures: *now,
                    told: (None, None),
                },
            );
            return (None, None);
        };
        let apart = at.saturating_duration_since(seen.at).as_secs_f64();
        // Readings too close are held against the older one, and tell
        // what that one told.
        if apart < APART {
            return seen.told;
        }
        let before = seen.figures;
        // What it did over minutes is not what it does now.
        let told = if apart > STALE {
            (None, None)
        } else {
            let cpu = now.cpu.zip(before.cpu).and_then(|(now, before)| {
                let (used, all) = (now.0.checked_sub(before.0)?, now.1.checked_sub(before.1)?);
                (all > 0).then(|| (used as f64 / all as f64 * 100.0).clamp(0.0, 100.0) as f32)
            });
            // A counter below the one before: the container started
            // anew in between.
            let rate =
                |now: u64, before: u64| now.checked_sub(before).map(|bytes| bytes as f64 / apart);
            let rates = rate(now.received, before.received)
                .zip(rate(now.sent, before.sent))
                .zip(rate(now.read, before.read).zip(rate(now.written, before.written)))
                .map(|((received, sent), (read, written))| Rates {
                    received,
                    sent,
                    read,
                    written,
                });
            (cpu, rates)
        };
        *seen = Seen {
            at,
            figures: *now,
            told,
        };
        told
    }

    /// Forgets the containers not among `ids`: they are gone.
    pub(crate) fn keep(&mut self, ids: &[&str]) {
        self.seen.retain(|id, _| ids.contains(&id.as_str()));
    }
}

/// A container's ports on this PC, from the "Ports" of the engine's list:
/// "127.0.0.1:8080" where the container's port is the same, else
/// "0.0.0.0:8080→80", with "/udp" for what is not TCP. A port that is
/// not given out on this PC is left out.
pub(crate) fn ports(list: Option<&Value>) -> Vec<String> {
    let mut seen: Vec<(u64, String)> = Vec::new();
    for port in list.and_then(Value::as_array).into_iter().flatten() {
        let Some(public) = port.get("PublicPort").and_then(Value::as_u64) else {
            continue;
        };
        let private = port.get("PrivatePort").and_then(Value::as_u64);
        let address = port.get("IP").and_then(Value::as_str).unwrap_or("");
        // The same port on every address is listed for IPv4 and again for
        // IPv6: once is enough.
        let address = match address {
            "" | "::" => "0.0.0.0".to_string(),
            a if a.contains(':') => format!("[{}]", clip(a)),
            a => clip(a),
        };
        let mut text = format!("{address}:{public}");
        if let Some(private) = private.filter(|p| *p != public) {
            text.push_str(&format!("\u{2192}{private}"));
        }
        match port.get("Type").and_then(Value::as_str) {
            Some("tcp") | None => {}
            Some(kind) => text.push_str(&format!("/{}", clip(kind))),
        }
        if !seen.iter().any(|(_, known)| *known == text) {
            seen.push((public, text));
        }
    }
    seen.sort();
    seen.truncate(PORTS);
    seen.into_iter().map(|(_, text)| text).collect()
}

/// What the engine is part of, from its /version: "Docker Desktop 4.44.3
/// (202357)". None where it says nothing of the kind (Docker's own
/// service on Linux names nothing there).
pub(crate) fn platform_of(json: &[u8]) -> Option<String> {
    let version: Value = serde_json::from_slice(json).ok()?;
    let name = version.get("Platform")?.get("Name")?.as_str()?.trim();
    (!name.is_empty()).then(|| clip(name))
}

/// All the memory the engine's machine has, from its /info.
pub(crate) fn memory_of_machine(json: &[u8]) -> Option<u64> {
    let info: Value = serde_json::from_slice(json).ok()?;
    info.get("MemTotal")?.as_u64().filter(|total| *total > 0)
}

/// What the engine keeps on its disk, from its /system/df, counted as
/// `docker system df` counts.
pub(crate) fn space_of(json: &[u8]) -> Option<DockerSpace> {
    let df: Value = serde_json::from_slice(json).ok()?;
    if !df.is_object() {
        return None;
    }
    let list = |key: &str| df.get(key).and_then(Value::as_array);
    // A size not worked out is told as -1.
    let size = |value: &Value, key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
    let known = |value: &Value, key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0) >= 0;

    // Images share layers: all the layers are counted once, and what
    // would be freed is all of them less what the images in use have to
    // themselves.
    let mut images = Stored {
        size: size(&df, "LayersSize"),
        ..Stored::default()
    };
    let mut needed = 0u64;
    for image in list("Images").into_iter().flatten() {
        images.count += 1;
        if image.get("Containers").and_then(Value::as_i64).unwrap_or(0) > 0 {
            images.in_use += 1;
            if known(image, "Size") && known(image, "SharedSize") {
                needed = needed
                    .saturating_add(size(image, "Size").saturating_sub(size(image, "SharedSize")));
            }
        }
    }
    images.unused = images.size.saturating_sub(needed);

    let mut containers = Stored::default();
    for container in list("Containers").into_iter().flatten() {
        let bytes = size(container, "SizeRw");
        containers.count += 1;
        containers.size = containers.size.saturating_add(bytes);
        let state = container.get("State").and_then(Value::as_str).unwrap_or("");
        if matches!(state, "running" | "paused" | "restarting") {
            containers.in_use += 1;
        } else {
            containers.unused = containers.unused.saturating_add(bytes);
        }
    }

    let mut volumes = Stored::default();
    for volume in list("Volumes").into_iter().flatten() {
        let usage = volume.get("UsageData");
        let bytes = usage.map_or(0, |u| size(u, "Size"));
        volumes.count += 1;
        volumes.size = volumes.size.saturating_add(bytes);
        if usage
            .and_then(|u| u.get("RefCount"))
            .and_then(Value::as_i64)
            .unwrap_or(0)
            > 0
        {
            volumes.in_use += 1;
        } else {
            volumes.unused = volumes.unused.saturating_add(bytes);
        }
    }

    // What one record shares with another is counted with that other.
    let mut build_cache = Stored::default();
    for record in list("BuildCache").into_iter().flatten() {
        let flag = |key: &str| record.get(key).and_then(Value::as_bool).unwrap_or(false);
        build_cache.count += 1;
        if flag("InUse") {
            build_cache.in_use += 1;
        }
        if flag("Shared") {
            continue;
        }
        let bytes = size(record, "Size");
        build_cache.size = build_cache.size.saturating_add(bytes);
        if !flag("InUse") {
            build_cache.unused = build_cache.unused.saturating_add(bytes);
        }
    }

    Some(DockerSpace {
        images,
        containers,
        volumes,
        build_cache,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn reads_a_containers_counters() {
        // As Docker 28 answers for a container on the second kind of
        // cgroups.
        let stats = br#"{"read":"2026-12-25T17:57:42.781685375Z",
            "pids_stats":{"current":50,"limit":18446744073709551615},
            "blkio_stats":{"io_service_bytes_recursive":[
                {"major":8,"minor":48,"op":"read","value":154406912},
                {"major":8,"minor":48,"op":"write","value":28672},
                {"major":8,"minor":64,"op":"read","value":48496640},
                {"major":8,"minor":64,"op":"write","value":0}],
                "io_serviced_recursive":null},
            "cpu_stats":{"cpu_usage":{"total_usage":2460870176000,"usage_in_kernelmode":1},
                "system_cpu_usage":3487712240000000,"online_cpus":32},
            "precpu_stats":{"cpu_usage":{"total_usage":0}},
            "memory_stats":{"usage":533925888,"stats":{"inactive_file":64221184,"file":195342336},
                "limit":50510008320},
            "networks":{"eth0":{"rx_bytes":6634637763,"tx_bytes":3084621080},
                "eth1":{"rx_bytes":10368,"tx_bytes":8891}}}"#;
        assert_eq!(
            figures_of(stats),
            Some(Figures {
                memory: Some(533_925_888 - 64_221_184),
                limit: Some(50_510_008_320),
                cpu: Some((2_460_870_176_000, 3_487_712_240_000_000)),
                tasks: Some(50),
                received: 6_634_637_763 + 10_368,
                sent: 3_084_621_080 + 8891,
                read: 154_406_912 + 48_496_640,
                written: 28_672,
            })
        );
        // The first kind of cgroups: other names, capitals.
        let old = br#"{"memory_stats":{"usage":100,"stats":{"total_inactive_file":40}},
            "blkio_stats":{"io_service_bytes_recursive":[{"op":"Read","value":7},
                {"op":"Write","value":9},{"op":"Total","value":16}]}}"#;
        let read = figures_of(old).expect("reads");
        assert_eq!(read.memory, Some(60));
        assert_eq!((read.read, read.written), (7, 9));
        assert_eq!((read.cpu, read.tasks, read.limit), (None, None, None));
        // A container that has just stopped has nothing.
        assert_eq!(
            figures_of(br#"{"memory_stats":{}}"#),
            Some(Figures::default())
        );
        // One of Windows.
        let windows = br#"{"memory_stats":{"commitbytes":900,"privateworkingset":700},
            "cpu_stats":{"cpu_usage":{"total_usage":5}},"num_procs":3}"#;
        let read = figures_of(windows).expect("reads");
        assert_eq!((read.memory, read.cpu), (Some(700), None));
        assert_eq!(figures_of(b"not json"), None);
    }

    #[test]
    fn rates_are_what_changed_between_two_readings() {
        let at = |cpu: u64, all: u64, received: u64, written: u64| Figures {
            cpu: Some((cpu, all)),
            received,
            written,
            ..Figures::default()
        };
        let mut before = Before::default();
        let t0 = Instant::now();
        assert_eq!(before.take("a", &at(100, 1000, 0, 0), t0), (None, None));
        // A tenth of all the processors' time, and 500 bytes a second in.
        let (cpu, rates) = before.take("a", &at(200, 2000, 5000, 20), t0 + Duration::from_secs(10));
        assert!((cpu.expect("a share") - 10.0).abs() < 0.001);
        let rates = rates.expect("rates");
        assert_eq!((rates.received, rates.written), (500.0, 2.0));
        assert_eq!((rates.sent, rates.read), (0.0, 0.0));
        // Readings too close tell what the one before told, and do not
        // move what is held against.
        let (cpu, rates) = before.take(
            "a",
            &at(210, 2100, 5100, 20),
            t0 + Duration::from_millis(10_100),
        );
        assert!((cpu.expect("a share") - 10.0).abs() < 0.001);
        assert_eq!(rates.expect("rates").received, 500.0);
        let (cpu, rates) = before.take("a", &at(700, 3000, 6000, 20), t0 + Duration::from_secs(12));
        assert!((cpu.expect("a share") - 50.0).abs() < 0.001);
        assert_eq!(rates.expect("rates").received, 500.0);
        // Started anew: its counters are below those before. Nothing is
        // told of what went backwards, and the next reading counts from
        // here.
        let (cpu, rates) = before.take("a", &at(5, 3500, 10, 0), t0 + Duration::from_secs(20));
        assert_eq!((cpu, rates), (None, None));
        let (cpu, rates) = before.take("a", &at(55, 4000, 110, 0), t0 + Duration::from_secs(30));
        assert!((cpu.expect("a share") - 10.0).abs() < 0.001);
        assert_eq!(rates.expect("rates").received, 10.0);
        // No processor time told (a container of Windows): no share, the
        // rest all the same.
        let plain = Figures {
            sent: 300,
            ..Figures::default()
        };
        before.take("w", &Figures::default(), t0);
        let (cpu, rates) = before.take("w", &plain, t0 + Duration::from_secs(3));
        assert_eq!(cpu, None);
        assert_eq!(rates.expect("rates").sent, 100.0);
        // Readings minutes apart say nothing of now; the next counts
        // from the later one.
        let late = t0 + Duration::from_secs(600);
        assert_eq!(
            before.take("a", &at(900, 90_000, 900, 0), late),
            (None, None)
        );
        let (cpu, _) = before.take(
            "a",
            &at(1000, 91_000, 900, 0),
            late + Duration::from_secs(5),
        );
        assert!((cpu.expect("a share") - 10.0).abs() < 0.001);
        // Gone: forgotten, and new when it comes again.
        before.keep(&["w"]);
        assert_eq!(
            before.take("a", &at(60, 95_000, 200, 0), late + Duration::from_secs(40)),
            (None, None)
        );
    }

    #[test]
    fn ports_are_written_short() {
        let list: Value = serde_json::from_str(
            r#"[{"IP":"127.0.0.1","PrivatePort":8787,"PublicPort":8787,"Type":"tcp"},
                {"IP":"0.0.0.0","PrivatePort":80,"PublicPort":8080,"Type":"tcp"},
                {"IP":"::","PrivatePort":80,"PublicPort":8080,"Type":"tcp"},
                {"PrivatePort":5432,"Type":"tcp"},
                {"IP":"0.0.0.0","PrivatePort":53,"PublicPort":53,"Type":"udp"},
                {"IP":"::1","PrivatePort":9000,"PublicPort":9000,"Type":"tcp"}]"#,
        )
        .expect("json");
        assert_eq!(
            ports(Some(&list)),
            [
                "0.0.0.0:53/udp",
                "0.0.0.0:8080\u{2192}80",
                "127.0.0.1:8787",
                "[::1]:9000"
            ]
        );
        assert!(ports(None).is_empty());
        assert!(ports(Some(&Value::Null)).is_empty());
        // No more than a line holds.
        let many: Vec<Value> = (0..40)
            .map(|n| serde_json::json!({"IP":"0.0.0.0","PrivatePort":n,"PublicPort":1000 + n}))
            .collect();
        assert_eq!(ports(Some(&Value::Array(many))).len(), PORTS);
    }

    #[test]
    fn reads_what_the_engine_is_and_has() {
        let version = br#"{"Platform":{"Name":"Docker Desktop 4.44.3 (202357)"},
            "Version":"28.3.2","ApiVersion":"1.51"}"#;
        assert_eq!(
            platform_of(version).as_deref(),
            Some("Docker Desktop 4.44.3 (202357)")
        );
        assert_eq!(
            platform_of(br#"{"Platform":{"Name":""},"Version":"28"}"#),
            None
        );
        assert_eq!(platform_of(br#"{"Version":"28"}"#), None);
        assert_eq!(
            memory_of_machine(br#"{"MemTotal":50510008320,"NCPU":32}"#),
            Some(50_510_008_320)
        );
        assert_eq!(memory_of_machine(br#"{"MemTotal":0}"#), None);
        assert_eq!(memory_of_machine(b"[]"), None);
    }

    #[test]
    fn counts_what_docker_keeps_as_docker_does() {
        let df = br#"{"LayersSize":1000,
            "Images":[
                {"Id":"a","Size":600,"SharedSize":200,"Containers":2},
                {"Id":"b","Size":300,"SharedSize":200,"Containers":0},
                {"Id":"c","Size":500,"SharedSize":-1,"Containers":1},
                {"Id":"d","Size":100,"SharedSize":0,"Containers":-1}],
            "Containers":[
                {"Id":"1","SizeRw":50,"SizeRootFs":900,"State":"running"},
                {"Id":"2","SizeRw":30,"State":"exited"},
                {"Id":"3","State":"created"},
                {"Id":"4","SizeRw":5,"State":"paused"}],
            "Volumes":[
                {"Name":"v1","UsageData":{"Size":70,"RefCount":1}},
                {"Name":"v2","UsageData":{"Size":20,"RefCount":0}},
                {"Name":"v3","UsageData":{"Size":-1,"RefCount":0}},
                {"Name":"v4"}],
            "BuildCache":[
                {"ID":"x","Size":400,"InUse":false,"Shared":false},
                {"ID":"y","Size":100,"InUse":true,"Shared":false},
                {"ID":"z","Size":900,"InUse":false,"Shared":true}]}"#;
        let space = space_of(df).expect("reads");
        // All layers once; freed would be all but what the image in use
        // has to itself (the one whose share is not worked out counts as
        // needing nothing, as Docker counts it).
        assert_eq!(
            space.images,
            Stored {
                count: 4,
                in_use: 2,
                size: 1000,
                unused: 600
            }
        );
        assert_eq!(
            space.containers,
            Stored {
                count: 4,
                in_use: 2,
                size: 85,
                unused: 30
            }
        );
        assert_eq!(
            space.volumes,
            Stored {
                count: 4,
                in_use: 1,
                size: 90,
                unused: 20
            }
        );
        assert_eq!(
            space.build_cache,
            Stored {
                count: 3,
                in_use: 1,
                size: 500,
                unused: 400
            }
        );
        assert_eq!(space.size(), 1000 + 85 + 90 + 500);
        assert_eq!(space.unused(), 600 + 30 + 20 + 400);
        // An engine with nothing, and what is no answer of this kind.
        assert_eq!(space_of(b"{}"), Some(DockerSpace::default()));
        assert_eq!(
            space_of(br#"{"message":"no"}"#),
            Some(DockerSpace::default())
        );
        assert_eq!(space_of(b"[]"), None);
        assert_eq!(space_of(b"no"), None);
    }
}
