// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! GPU engine utilisation and video memory from the kernel graphics
//! statistics interface (D3DKMT), the same source Task Manager reads; the
//! temperature and fan speed the driver reports through it; and, for
//! NVIDIA's, the power draw and temperature limits from NVML.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use windows::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTER_PERFDATA, D3DKMT_ADAPTER_PERFDATACAPS, D3DKMT_ADAPTERADDRESS,
    D3DKMT_ADAPTERINFO, D3DKMT_ADAPTERTYPE, D3DKMT_CLOSEADAPTER, D3DKMT_ENUMADAPTERS2,
    D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL, D3DKMT_NODEMETADATA, D3DKMT_QUERYADAPTERINFO,
    D3DKMT_QUERYSTATISTICS, D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_NODE,
    D3DKMT_QUERYSTATISTICS_PROCESS_ADAPTER, D3DKMT_QUERYSTATISTICS_PROCESS_NODE,
    D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT, D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP,
    D3DKMT_QUERYSTATISTICS_SEGMENT, D3DKMT_QUERYSTATISTICS_TYPE, D3DKMT_WDDM_2_7_CAPS,
    D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTQueryAdapterInfo, D3DKMTQueryStatistics,
    KMTQAITYPE_ADAPTERADDRESS, KMTQAITYPE_ADAPTERPERFDATA, KMTQAITYPE_ADAPTERPERFDATA_CAPS,
    KMTQAITYPE_ADAPTERTYPE, KMTQAITYPE_NODEMETADATA, KMTQAITYPE_WDDM_2_7_CAPS,
    KMTQUERYADAPTERINFOTYPE,
};
use windows::Win32::Foundation::{HANDLE, LUID};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION};
use windows::core::{PCSTR, s, w};

use crate::model::{ProcKey, Snapshot};
use crate::sensors::{Sensor, SensorKind};
use crate::util::{OwnedHandle, filetime_to_i64, from_wide};

use super::*;

fn query(
    kind: D3DKMT_QUERYSTATISTICS_TYPE,
    luid: LUID,
    process: HANDLE,
    id: u32,
) -> Option<D3DKMT_QUERYSTATISTICS> {
    // SAFETY: plain data; every union variant is valid when zeroed.
    let mut q: D3DKMT_QUERYSTATISTICS = unsafe { std::mem::zeroed() };
    q.Type = kind;
    q.AdapterLuid = luid;
    q.hProcess = process;
    // QueryNode, QuerySegment and QueryProcessNode all start with their id.
    q.Anonymous.QueryNode.NodeId = id;
    // The call fills in QueryResult despite the const pointer in its signature.
    unsafe { D3DKMTQueryStatistics(&q) }.is_ok().then_some(q)
}

/// Asks an adapter's driver for one block of facts.
fn adapter_info<T: Default>(handle: u32, kind: KMTQUERYADAPTERINFOTYPE) -> Option<T> {
    let mut data = T::default();
    let mut info = D3DKMT_QUERYADAPTERINFO {
        hAdapter: handle,
        Type: kind,
        pPrivateDriverData: (&raw mut data).cast(),
        PrivateDriverDataSize: size_of::<T>() as u32,
    };
    unsafe { D3DKMTQueryAdapterInfo(&mut info) }
        .is_ok()
        .then_some(data)
}

/// Hz as MHz.
fn mhz(hz: u64) -> u32 {
    (hz / 1_000_000).min(u32::MAX as u64) as u32
}

/// Tenths of a degree, as the driver reports them; 0 is no sensor.
fn deci_celsius(value: u32) -> Option<f32> {
    (value > 0 && value < 2000).then_some(value as f32 / 10.0)
}

/// How often the driver is asked for temperatures, fans and power: often
/// enough to follow a load, not on every tick.
const SENSORS_EVERY: Duration = Duration::from_secs(2);

/// D3DKMT_ADAPTERTYPE's HybridDiscrete bit: a laptop's discrete GPU, which
/// sleeps while the integrated one draws.
const HYBRID_DISCRETE: u32 = 1 << 4;

const NVIDIA: u32 = 0x10DE;

struct Node {
    name: Arc<str>,
    prev: i64,
}

struct Adapter {
    luid: LUID,
    /// Kept open for the driver's performance data.
    handle: u32,
    name: Arc<str>,
    nodes: Vec<Node>,
    segments: u32,
    dedicated_total: u64,
    shared_total: u64,
    /// Where the driver warns, and the most it allows.
    warning: Option<f32>,
    max: Option<f32>,
    /// It has a fan the driver reports (stopped or not).
    fan: bool,
    /// A laptop's discrete GPU: asked for its sensors only while it works.
    hybrid: bool,
    nvidia: bool,
    /// To find it in NVML.
    pci: PciIdentity,
    /// Its NVML device (a handle as an address), once found.
    nvml: Option<usize>,
    /// Per memory segment: in system memory (an aperture), not its own.
    apertures: Vec<bool>,
    integrated: bool,
    readings: Readings,
    read_at: Option<Instant>,
}

/// What the driver (and NVML) say of an adapter, read every
/// `SENSORS_EVERY`.
#[derive(Clone, Default)]
struct Readings {
    sensors: Vec<Sensor>,
    /// MHz, now and the most.
    memory_clock: (u32, u32),
    power_pct: Option<f32>,
    power_limit_w: Option<f32>,
    pstate: Option<u8>,
    held_back: Option<HeldBack>,
    memory_load: Option<f32>,
    /// Bytes per second, received and sent.
    pcie: Option<(f64, f64)>,
    resets: u32,
}

/// D3DKMT_QUERYSTATISTICS_SEGMENT_INFORMATION's SegmentProperties: the
/// segment is memory the firmware set aside (an integrated GPU's).
const RESERVED_BY_FIRMWARE: u64 = 1 << 1;

/// Each memory segment of an adapter: whether it is an aperture (system
/// memory the GPU maps), and whether its own memory is RAM the firmware
/// set aside, which makes it the processor's integrated GPU.
fn segments_of(luid: LUID, count: u32) -> (Vec<bool>, bool) {
    let mut apertures = Vec::with_capacity(count as usize);
    let (mut own, mut reserved) = (false, false);
    for id in 0..count {
        let Some(q) = query(D3DKMT_QUERYSTATISTICS_SEGMENT, luid, HANDLE::default(), id) else {
            apertures.push(false);
            continue;
        };
        let info = unsafe { q.QueryResult.SegmentInformation };
        let aperture = info.Aperture != 0;
        apertures.push(aperture);
        if !aperture {
            own = true;
            reserved |= info.SegmentProperties._bitfield & RESERVED_BY_FIRMWARE != 0;
        }
    }
    // An integrated GPU with no segment of its own has nothing but system
    // memory.
    (apertures, reserved || !own)
}

/// Engine names on this adapter, deduplicated ("Copy", "Copy 2").
fn node_names(handle: u32, count: u32) -> Vec<Arc<str>> {
    let mut seen: HashMap<String, u32> = HashMap::new();
    (0..count)
        .map(|node| {
            // SAFETY: plain data.
            let mut meta: D3DKMT_NODEMETADATA = unsafe { std::mem::zeroed() };
            meta.NodeOrdinalAndAdapterIndex = node;
            let mut info = D3DKMT_QUERYADAPTERINFO {
                hAdapter: handle,
                Type: KMTQAITYPE_NODEMETADATA,
                pPrivateDriverData: (&raw mut meta).cast(),
                PrivateDriverDataSize: size_of::<D3DKMT_NODEMETADATA>() as u32,
            };
            let mut name = String::new();
            if unsafe { D3DKMTQueryAdapterInfo(&mut info) }.is_ok() {
                // Copy out of the packed struct before borrowing.
                let (friendly, engine) = (meta.NodeData.FriendlyName, meta.NodeData.EngineType);
                name = from_wide(&friendly);
                if name.is_empty() {
                    // Many drivers leave the name blank; the type is what Task Manager shows then.
                    name = match engine.0 {
                        1 => "3D",
                        2 => "Video Decode",
                        3 => "Video Encode",
                        4 => "Video Processing",
                        5 => "Scene Assembly",
                        6 => "Copy",
                        7 => "Overlay",
                        8 => "Crypto",
                        _ => "",
                    }
                    .to_string();
                }
            }
            if name.is_empty() {
                name = format!("Engine {node}");
            }
            let n = seen.entry(name.clone()).or_default();
            *n += 1;
            Arc::from(if *n > 1 { format!("{name} {n}") } else { name })
        })
        .collect()
}

pub struct GpuSampler {
    adapters: Vec<Adapter>,
    last: Option<Instant>,
}

impl GpuSampler {
    /// Hardware adapters that DXGI also reports (skips the basic render driver).
    pub fn new() -> Self {
        // LUID -> (name, dedicated, shared, physical identity)
        type Physical = (u32, u32, u32, u32, u64);
        let mut dxgi: HashMap<(u32, i32), (String, u64, u64, Physical)> = HashMap::new();
        if let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() } {
            let mut i = 0;
            while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
                if let Ok(d) = unsafe { adapter.GetDesc1() }
                    && d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
                {
                    let physical = (
                        d.VendorId,
                        d.DeviceId,
                        d.SubSysId,
                        d.Revision,
                        d.DedicatedVideoMemory as u64,
                    );
                    dxgi.insert(
                        (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart),
                        (
                            from_wide(&d.Description),
                            d.DedicatedVideoMemory as u64,
                            d.SharedSystemMemory as u64,
                            physical,
                        ),
                    );
                }
                i += 1;
            }
        }

        let mut adapters = Vec::new();
        let mut list = D3DKMT_ENUMADAPTERS2 {
            NumAdapters: 0,
            pAdapters: std::ptr::null_mut(),
        };
        if unsafe { D3DKMTEnumAdapters2(&mut list) }.is_ok() && list.NumAdapters > 0 {
            let mut infos = vec![D3DKMT_ADAPTERINFO::default(); list.NumAdapters as usize];
            list.pAdapters = infos.as_mut_ptr();
            if unsafe { D3DKMTEnumAdapters2(&mut list) }.is_ok() {
                infos.truncate(list.NumAdapters as usize);
                let mut seen = std::collections::HashSet::new();
                for info in &infos {
                    let luid = info.AdapterLuid;
                    // One physical GPU can show up under several LUIDs (and
                    // a LUID once per display source); count it once.
                    if let Some((name, dedicated, shared, physical)) =
                        dxgi.get(&(luid.LowPart, luid.HighPart))
                        && seen.insert(*physical)
                        && let Some(q) =
                            query(D3DKMT_QUERYSTATISTICS_ADAPTER, luid, HANDLE::default(), 0)
                    {
                        let stats = unsafe { q.QueryResult.AdapterInformation };
                        let caps = adapter_info::<D3DKMT_ADAPTER_PERFDATACAPS>(
                            info.hAdapter,
                            KMTQAITYPE_ADAPTERPERFDATA_CAPS,
                        )
                        .unwrap_or_default();
                        let kind = adapter_info::<D3DKMT_ADAPTERTYPE>(
                            info.hAdapter,
                            KMTQAITYPE_ADAPTERTYPE,
                        )
                        .map_or(0, |t| unsafe { t.Anonymous.Value });
                        let address = adapter_info::<D3DKMT_ADAPTERADDRESS>(
                            info.hAdapter,
                            KMTQAITYPE_ADAPTERADDRESS,
                        );
                        let (apertures, integrated) = segments_of(luid, stats.NbSegments);
                        adapters.push(Adapter {
                            luid,
                            handle: info.hAdapter,
                            warning: deci_celsius(caps.TemperatureWarning),
                            max: deci_celsius(caps.TemperatureMax),
                            fan: caps.MaxFanRPM > 0,
                            hybrid: kind & HYBRID_DISCRETE != 0,
                            nvidia: physical.0 == NVIDIA,
                            pci: PciIdentity {
                                device: physical.1 << 16 | physical.0,
                                subsystem: physical.2,
                                // Unknown is all ones.
                                bus: address.map(|a| a.BusNumber).filter(|&b| b < 256),
                            },
                            nvml: None,
                            apertures,
                            integrated,
                            readings: Readings::default(),
                            read_at: None,
                            name: Arc::from(name.as_str()),
                            nodes: node_names(info.hAdapter, stats.NodeCount)
                                .into_iter()
                                .map(|name| Node { name, prev: 0 })
                                .collect(),
                            segments: stats.NbSegments,
                            dedicated_total: *dedicated,
                            shared_total: *shared,
                        });
                    }
                }
            }
            for info in &infos {
                if adapters.iter().any(|a: &Adapter| a.handle == info.hAdapter) {
                    continue;
                }
                close_adapter(info.hAdapter);
            }
        }
        Self {
            adapters,
            last: None,
        }
    }

    /// Engines per adapter, for sizing history buffers.
    pub fn layout(&self) -> Vec<usize> {
        self.adapters.iter().map(|a| a.nodes.len()).collect()
    }

    /// What the per-process sampler asks of each adapter.
    fn targets(&self) -> Vec<Target> {
        self.adapters
            .iter()
            .map(|a| Target {
                luid: a.luid,
                nodes: a.nodes.len() as u32,
                apertures: a.apertures.clone(),
                integrated: a.integrated,
            })
            .collect()
    }

    pub fn sample(&mut self) -> Vec<AdapterGpuStats> {
        let now = Instant::now();
        let elapsed = self
            .last
            .replace(now)
            .map(|t| (now - t).as_nanos() as f64 / 100.0);
        self.adapters
            .iter_mut()
            .map(|a| {
                let mut out = AdapterGpuStats {
                    name: a.name.clone(),
                    dedicated_total: a.dedicated_total,
                    shared_total: a.shared_total,
                    ..Default::default()
                };
                let mut worked = false;
                for (id, node) in a.nodes.iter_mut().enumerate() {
                    let info = query(
                        D3DKMT_QUERYSTATISTICS_NODE,
                        a.luid,
                        HANDLE::default(),
                        id as u32,
                    )
                    .map(|q| unsafe { q.QueryResult.NodeInformation });
                    // The engine's clock comes with it, where the driver
                    // tells (NVIDIA's on the 3D engine, AMD's on each).
                    if let Some(perf) = info.map(|i| i.NodePerfData) {
                        let (now, most) = (mhz(perf.Frequency), mhz(perf.MaxFrequency));
                        if now > out.clock_mhz {
                            out.clock_mhz = now;
                            out.clock_max_mhz = most;
                        }
                    }
                    let running = info
                        .map(|i| i.GlobalInformation.RunningTime)
                        .unwrap_or(node.prev);
                    let usage = match elapsed {
                        Some(e) if e > 0.0 => ((running - node.prev).max(0) as f64 * 100.0 / e)
                            .clamp(0.0, 100.0) as f32,
                        _ => 0.0,
                    };
                    worked |= elapsed.is_some() && running > node.prev;
                    node.prev = running;
                    out.usage = out.usage.max(usage);
                    out.engines.push(EngineStats {
                        name: node.name.clone(),
                        usage,
                    });
                }
                for id in 0..a.segments {
                    if let Some(q) = query(
                        D3DKMT_QUERYSTATISTICS_SEGMENT,
                        a.luid,
                        HANDLE::default(),
                        id,
                    ) {
                        let segment = unsafe { q.QueryResult.SegmentInformation };
                        // Aperture segments live in system memory.
                        if segment.Aperture != 0 {
                            out.shared_used += segment.BytesResident;
                        } else {
                            out.dedicated_used += segment.BytesResident;
                        }
                    }
                }
                // A laptop's discrete GPU sleeps while unused: it is asked
                // only while it works, so a reading never wakes it, and
                // asleep it reports none.
                if a.hybrid && !worked {
                    a.readings = Readings::default();
                    a.read_at = None;
                } else if a.read_at.is_none_or(|t| now - t >= SENSORS_EVERY) {
                    a.readings = readings(a);
                    a.read_at = Some(now);
                }
                let r = &a.readings;
                out.temperature = r
                    .sensors
                    .iter()
                    .find(|s| s.kind == SensorKind::Temperature)
                    .map(|s| s.value);
                out.sensors = r.sensors.clone();
                (out.memory_clock_mhz, out.memory_clock_max_mhz) = r.memory_clock;
                out.power_pct = r.power_pct;
                out.power_limit_w = r.power_limit_w;
                out.pstate = r.pstate;
                out.held_back = r.held_back;
                out.memory_load = r.memory_load;
                (out.pcie_rx_rate, out.pcie_tx_rate) = (r.pcie.map(|p| p.0), r.pcie.map(|p| p.1));
                out.resets = r.resets;
                out.integrated = a.integrated;
                out
            })
            .collect()
    }
}

impl Default for GpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for GpuSampler {
    fn drop(&mut self) {
        for a in &self.adapters {
            close_adapter(a.handle);
        }
    }
}

/// Hardware-accelerated GPU scheduling: whether a GPU here supports it,
/// and whether it is on, as the drivers report it (the registry holds a
/// value only once someone has set it).
pub fn gpu_scheduling() -> Option<(bool, bool)> {
    let mut list = D3DKMT_ENUMADAPTERS2 {
        NumAdapters: 0,
        pAdapters: std::ptr::null_mut(),
    };
    if unsafe { D3DKMTEnumAdapters2(&mut list) }.is_err() || list.NumAdapters == 0 {
        return None;
    }
    let mut infos = vec![D3DKMT_ADAPTERINFO::default(); list.NumAdapters as usize];
    list.pAdapters = infos.as_mut_ptr();
    if unsafe { D3DKMTEnumAdapters2(&mut list) }.is_err() {
        return None;
    }
    infos.truncate(list.NumAdapters as usize);
    let (mut supported, mut enabled) = (false, false);
    for info in &infos {
        if let Some(caps) =
            adapter_info::<D3DKMT_WDDM_2_7_CAPS>(info.hAdapter, KMTQAITYPE_WDDM_2_7_CAPS)
        {
            // HwSchSupported, HwSchEnabled: the first two bits.
            let bits = unsafe { caps.Anonymous.Value };
            supported |= bits & 1 != 0;
            enabled |= bits & 2 != 0;
        }
        close_adapter(info.hAdapter);
    }
    supported.then_some((supported, enabled))
}

fn close_adapter(handle: u32) {
    let close = D3DKMT_CLOSEADAPTER { hAdapter: handle };
    unsafe {
        let _ = D3DKMTCloseAdapter(&close);
    }
}

/// What the driver reports besides the engines' work: the temperature and
/// fan speed (Task Manager's "GPU temperature"), the memory clock and the
/// power drawn against the limit, and how often it was reset; for an
/// NVIDIA GPU, NVML adds its power draw and limit, where it slows down and
/// shuts off, its performance state, what holds its clock back, how busy
/// its memory is and its PCIe traffic.
fn readings(a: &mut Adapter) -> Readings {
    let mut out = Readings {
        resets: query(D3DKMT_QUERYSTATISTICS_ADAPTER, a.luid, HANDLE::default(), 0)
            .map_or(0, |q| unsafe {
                q.QueryResult.AdapterInformation.TdrDetectedCount
            }),
        ..Default::default()
    };
    let Some(perf) = adapter_info::<D3DKMT_ADAPTER_PERFDATA>(a.handle, KMTQAITYPE_ADAPTERPERFDATA)
    else {
        return out;
    };
    let nvml = if a.nvidia { nvml() } else { None };
    if let Some(nvml) = nvml
        && a.nvml.is_none()
    {
        a.nvml = nvml.device_at(a.pci);
    }
    let device = nvml.zip(a.nvml);
    let sensor = |label: &str, kind, value, high, critical| Sensor {
        device: a.name.clone(),
        label: Arc::from(label),
        kind,
        value,
        high,
        critical,
    };
    if let Some(t) = deci_celsius(perf.Temperature) {
        let (high, critical) = match device {
            Some((nvml, d)) => (
                nvml.threshold(d, NVML_TEMPERATURE_THRESHOLD_SLOWDOWN),
                nvml.threshold(d, NVML_TEMPERATURE_THRESHOLD_SHUTDOWN),
            ),
            None => (a.warning, a.max),
        };
        out.sensors.push(sensor(
            "Temperature",
            SensorKind::Temperature,
            t,
            high,
            critical,
        ));
    }
    if a.fan || perf.FanRPM > 0 {
        out.sensors.push(sensor(
            "Fan",
            SensorKind::Fan,
            perf.FanRPM as f32,
            None,
            None,
        ));
    }
    let memory = mhz(perf.MemoryFrequency);
    if memory > 0 {
        out.memory_clock = (memory, mhz(perf.MaxMemoryFrequency));
    }
    // Tenths of a percent of its power limit.
    if perf.Power > 0 && perf.Power < 2000 {
        out.power_pct = Some(perf.Power as f32 / 10.0);
    }
    if let Some((nvml, d)) = device {
        if let Some(watts) = nvml.power(d) {
            out.sensors
                .push(sensor("Power", SensorKind::Power, watts, None, None));
        }
        out.power_limit_w = nvml.power_limit(d);
        out.pstate = nvml.pstate(d);
        out.held_back = nvml.held_back(d);
        out.memory_load = nvml.memory_load(d);
        out.pcie = pcie_rates(nvml, d);
    }
    out
}

// NVML, NVIDIA's management library: nvml.dll comes with the driver.
// Started on a thread of its own the first time an NVIDIA GPU is asked
// (it takes a while), and never asked about one asleep: that would wake
// it.

const NVML_TEMPERATURE_THRESHOLD_SHUTDOWN: u32 = 0;
const NVML_TEMPERATURE_THRESHOLD_SLOWDOWN: u32 = 1;

#[repr(C)]
struct NvmlPciInfo {
    _bus_id_legacy: [u8; 16],
    _domain: u32,
    bus: u32,
    _device: u32,
    /// Device id in the high half, vendor id in the low one.
    pci_device_id: u32,
    pci_sub_system_id: u32,
    _bus_id: [u8; 32],
}

/// Which PCI device an adapter is: its ids as NVML puts them, and its bus
/// where the kernel reports it (not for every adapter).
#[derive(Clone, Copy)]
struct PciIdentity {
    device: u32,
    subsystem: u32,
    bus: Option<u32>,
}

type CountFn = unsafe extern "C" fn(*mut u32) -> u32;
type ByIndexFn = unsafe extern "C" fn(u32, *mut *mut c_void) -> u32;
type PciFn = unsafe extern "C" fn(*mut c_void, *mut NvmlPciInfo) -> u32;
type PowerFn = unsafe extern "C" fn(*mut c_void, *mut u32) -> u32;
type ThresholdFn = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> u32;
type ReasonsFn = unsafe extern "C" fn(*mut c_void, *mut u64) -> u32;
/// nvmlUtilization_t: the GPU's and its memory's busy share, percent.
type UtilizationFn = unsafe extern "C" fn(*mut c_void, *mut [u32; 2]) -> u32;

const NVML_PCIE_UTIL_TX_BYTES: u32 = 0;
const NVML_PCIE_UTIL_RX_BYTES: u32 = 1;

struct Nvml {
    count: CountFn,
    by_index: ByIndexFn,
    pci: PciFn,
    power: Option<PowerFn>,
    threshold: Option<ThresholdFn>,
    power_limit: Option<PowerFn>,
    pstate: Option<PowerFn>,
    reasons: Option<ReasonsFn>,
    utilization: Option<UtilizationFn>,
    /// KB/s over 20 ms, which it waits out: asked on a thread of its own.
    pcie: Option<ThresholdFn>,
}

impl Nvml {
    /// The device with these PCI ids (and on this bus, when it is known:
    /// two cards of one model have the same ids).
    fn device_at(&self, pci: PciIdentity) -> Option<usize> {
        let mut count = 0;
        if unsafe { (self.count)(&mut count) } != 0 {
            return None;
        }
        (0..count).find_map(|i| unsafe {
            let mut device = std::ptr::null_mut();
            let mut info: NvmlPciInfo = std::mem::zeroed();
            ((self.by_index)(i, &mut device) == 0
                && (self.pci)(device, &mut info) == 0
                && info.pci_device_id == pci.device
                && info.pci_sub_system_id == pci.subsystem
                && pci.bus.is_none_or(|bus| bus == info.bus))
            .then_some(device as usize)
        })
    }

    /// Watts the board draws.
    fn power(&self, device: usize) -> Option<f32> {
        let mut milliwatts = 0;
        (unsafe { self.power?(device as *mut c_void, &mut milliwatts) } == 0)
            .then_some(milliwatts as f32 / 1000.0)
    }

    /// The power limit it holds to, in watts.
    fn power_limit(&self, device: usize) -> Option<f32> {
        let mut milliwatts = 0;
        (unsafe { self.power_limit?(device as *mut c_void, &mut milliwatts) } == 0
            && milliwatts > 0)
            .then_some(milliwatts as f32 / 1000.0)
    }

    /// P0 (fastest) to P15; NVML says 32 when it does not know.
    fn pstate(&self, device: usize) -> Option<u8> {
        let mut state = 0;
        (unsafe { self.pstate?(device as *mut c_void, &mut state) } == 0 && state <= 15)
            .then_some(state as u8)
    }

    fn held_back(&self, device: usize) -> Option<HeldBack> {
        let mut reasons = 0;
        (unsafe { self.reasons?(device as *mut c_void, &mut reasons) } == 0)
            .then_some(HeldBack(reasons))
    }

    /// The share of the time its memory was read or written, percent.
    fn memory_load(&self, device: usize) -> Option<f32> {
        let mut busy = [0u32; 2];
        (unsafe { self.utilization?(device as *mut c_void, &mut busy) } == 0)
            .then_some(busy[1].min(100) as f32)
    }

    /// Bytes per second over PCIe in one direction; takes 20 ms.
    fn pcie(&self, device: usize, counter: u32) -> Option<f64> {
        let mut kb = 0;
        (unsafe { self.pcie?(device as *mut c_void, counter, &mut kb) } == 0)
            .then_some(kb as f64 * 1024.0)
    }

    fn threshold(&self, device: usize, which: u32) -> Option<f32> {
        let mut celsius = 0;
        (unsafe { self.threshold?(device as *mut c_void, which, &mut celsius) } == 0 && celsius > 0)
            .then_some(celsius as f32)
    }
}

/// The NVML devices whose PCIe traffic was asked for, when last, and what
/// was measured. NVML measures each direction for 20 ms and waits it out,
/// so a thread of its own does, and only for devices asked about lately:
/// a laptop's GPU that went to sleep is not asked (that would wake it).
#[derive(Default)]
struct Pcie {
    wanted: std::sync::Mutex<HashMap<usize, Instant>>,
    rates: std::sync::Mutex<HashMap<usize, (f64, f64)>>,
}

/// The latest PCIe traffic of an NVML device, (received, sent) in bytes
/// per second; None until first measured.
fn pcie_rates(nvml: &'static Nvml, device: usize) -> Option<(f64, f64)> {
    nvml.pcie?;
    static PCIE: OnceLock<Arc<Pcie>> = OnceLock::new();
    let pcie = PCIE.get_or_init(|| {
        let pcie = Arc::new(Pcie::default());
        let mine = pcie.clone();
        let _ = thread::Builder::new()
            .name("anabolic-pcie".into())
            .spawn(move || {
                crate::hardening::set_current_thread_priority(
                    crate::hardening::ThreadPriority::BelowNormal,
                );
                loop {
                    thread::sleep(SENSORS_EVERY);
                    let now = Instant::now();
                    let devices: Vec<usize> = {
                        let Ok(mut wanted) = mine.wanted.lock() else {
                            return;
                        };
                        wanted.retain(|_, at| now - *at < SENSORS_EVERY * 3);
                        wanted.keys().copied().collect()
                    };
                    let measured: HashMap<usize, (f64, f64)> = devices
                        .into_iter()
                        .filter_map(|d| {
                            let rx = nvml.pcie(d, NVML_PCIE_UTIL_RX_BYTES)?;
                            let tx = nvml.pcie(d, NVML_PCIE_UTIL_TX_BYTES)?;
                            Some((d, (rx, tx)))
                        })
                        .collect();
                    if let Ok(mut rates) = mine.rates.lock() {
                        *rates = measured;
                    }
                }
            });
        pcie
    });
    if let Ok(mut wanted) = pcie.wanted.lock() {
        wanted.insert(device, Instant::now());
    }
    pcie.rates.lock().ok()?.get(&device).copied()
}

/// NVML once started; None while it starts, or where there is none.
fn nvml() -> Option<&'static Nvml> {
    static NVML: OnceLock<Option<Nvml>> = OnceLock::new();
    static START: Once = Once::new();
    if let Some(nvml) = NVML.get() {
        return nvml.as_ref();
    }
    START.call_once(|| {
        let _ = thread::Builder::new()
            .name("anabolic-nvml".into())
            .spawn(|| {
                NVML.get_or_init(|| unsafe { load_nvml() });
            });
    });
    None
}

/// From System32 only, where the driver puts it: never a nvml.dll found
/// elsewhere on the search path.
unsafe fn load_nvml() -> Option<Nvml> {
    unsafe {
        let library = LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let symbol = |name: PCSTR| GetProcAddress(library, name);
        let init = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "C" fn() -> u32,
        >(symbol(s!("nvmlInit_v2"))?);
        if init() != 0 {
            return None;
        }
        Some(Nvml {
            count: std::mem::transmute::<unsafe extern "system" fn() -> isize, CountFn>(symbol(
                s!("nvmlDeviceGetCount_v2"),
            )?),
            by_index: std::mem::transmute::<unsafe extern "system" fn() -> isize, ByIndexFn>(
                symbol(s!("nvmlDeviceGetHandleByIndex_v2"))?,
            ),
            pci: std::mem::transmute::<unsafe extern "system" fn() -> isize, PciFn>(symbol(s!(
                "nvmlDeviceGetPciInfo_v3"
            ))?),
            power: symbol(s!("nvmlDeviceGetPowerUsage"))
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, PowerFn>(f)),
            threshold: symbol(s!("nvmlDeviceGetTemperatureThreshold")).map(|f| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, ThresholdFn>(f)
            }),
            power_limit: symbol(s!("nvmlDeviceGetEnforcedPowerLimit"))
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, PowerFn>(f)),
            pstate: symbol(s!("nvmlDeviceGetPerformanceState"))
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, PowerFn>(f)),
            // Renamed in later drivers; the old name stays.
            reasons: symbol(s!("nvmlDeviceGetCurrentClocksEventReasons"))
                .or_else(|| symbol(s!("nvmlDeviceGetCurrentClocksThrottleReasons")))
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, ReasonsFn>(f)),
            utilization: symbol(s!("nvmlDeviceGetUtilizationRates")).map(|f| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, UtilizationFn>(f)
            }),
            pcie: symbol(s!("nvmlDeviceGetPcieThroughput")).map(|f| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, ThresholdFn>(f)
            }),
        })
    }
}

/// An adapter as the per-process sampler sees it.
#[derive(Clone)]
struct Target {
    luid: LUID,
    nodes: u32,
    /// Per memory segment: system memory the GPU maps.
    apertures: Vec<bool>,
    integrated: bool,
}

/// One process' use of each adapter: its engines' work since `prev` (the
/// running time per adapter and engine at the last look, -1 when there was
/// none, which this updates) over `elapsed` (100 ns units), and its memory.
fn process_use(handle: HANDLE, targets: &[Target], prev: &mut [Vec<i64>], elapsed: f64) -> ProcGpu {
    let mut out = ProcGpu::default();
    for (gpu, t) in targets.iter().enumerate() {
        // Most processes never open a GPU, and asking each of their engines
        // was ~25,000 refused calls a second here. One question per adapter
        // says whether to ask the engines.
        if query(D3DKMT_QUERYSTATISTICS_PROCESS_ADAPTER, t.luid, handle, 0).is_none() {
            prev[gpu].fill(-1);
            continue;
        }
        let mut a = ProcAdapter {
            gpu,
            ..Default::default()
        };
        let mut engines = vec![0f32; t.nodes as usize];
        for node in 0..t.nodes {
            let Some(q) = query(D3DKMT_QUERYSTATISTICS_PROCESS_NODE, t.luid, handle, node) else {
                continue;
            };
            let running = unsafe { q.QueryResult.ProcessNodeInformation.RunningTime };
            let before = std::mem::replace(&mut prev[gpu][node as usize], running);
            if before >= 0 && elapsed > 0.0 {
                let usage =
                    ((running - before).max(0) as f64 * 100.0 / elapsed).clamp(0.0, 100.0) as f32;
                engines[node as usize] = usage;
                a.usage = a.usage.max(usage);
            }
        }
        if a.usage > 0.0 {
            a.engines = engines;
        }
        // Its memory as Task Manager counts it: what it committed in the
        // adapter's own segments, and in those mapping system memory.
        for (id, &aperture) in t.apertures.iter().enumerate() {
            if let Some(q) = query(
                D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT,
                t.luid,
                handle,
                id as u32,
            ) {
                let bytes = unsafe { q.QueryResult.ProcessSegmentInformation.BytesCommitted };
                if aperture {
                    a.shared += bytes;
                } else {
                    a.dedicated += bytes;
                }
            }
        }
        // Its share of the adapter's own memory, and what it had to keep
        // in system memory beyond it (demoted, by priority). An integrated
        // GPU's memory is all system memory: nothing to spill.
        if !t.integrated
            && let Some(q) = query(
                D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP,
                t.luid,
                handle,
                D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL.0 as u32,
            )
        {
            let group = unsafe { q.QueryResult.ProcessSegmentGroupInformation };
            a.budget = group.Budget;
            a.spilled = group.Demoted.iter().sum();
        }
        if a.usage > 0.0 || a.dedicated > 0 || a.shared > 0 {
            out.add(a);
        }
    }
    out
}

struct Tracked {
    key: ProcKey,
    handle: OwnedHandle,
    /// Running time per adapter and engine at the last sample.
    prev: Vec<Vec<i64>>,
}

/// A handle kept to a process that is ending would itself keep it from
/// going away.
fn running(h: &OwnedHandle) -> bool {
    crate::ending::flags(h.raw())
        .is_some_and(|f| !f.deleting && crate::ending::still_active(f.exit_status))
}

/// Opens a process for its GPU statistics (they refuse limited-query
/// handles), with its identity.
fn open_for_stats(pid: u32, targets: &[Target]) -> Option<Tracked> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) }.ok()?;
    let handle = OwnedHandle(h);
    if !running(&handle) {
        return None;
    }
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    unsafe {
        GetProcessTimes(
            handle.raw(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .ok()?;
    Some(Tracked {
        key: ProcKey {
            pid,
            create_time: filetime_to_i64(created),
        },
        handle,
        prev: targets.iter().map(|t| vec![-1; t.nodes as usize]).collect(),
    })
}

/// Starts the per-process GPU sampler. It holds a query handle to every
/// process and drops it as soon as the process exits, so it never keeps
/// zombies alive itself. The processes are the collector's latest snapshot:
/// enumerating them again here cost as much as the collector's own scan.
pub(crate) fn spawn_process_sampler(
    sampler: &GpuSampler,
    out: Arc<ArcSwap<GpuProcessMap>>,
    interval_ms: Arc<AtomicU64>,
    snapshot: Arc<ArcSwap<Snapshot>>,
) {
    let targets = sampler.targets();
    if targets.is_empty() {
        return;
    }
    thread::Builder::new()
        .name("anabolic-gpu".into())
        .spawn(move || {
            crate::hardening::set_current_thread_priority(
                crate::hardening::ThreadPriority::BelowNormal,
            );
            let mut tracked: HashMap<u32, Tracked> = HashMap::new();
            let mut last = Instant::now();
            loop {
                thread::sleep(Duration::from_millis(
                    interval_ms.load(Ordering::Relaxed).max(250),
                ));
                let now = Instant::now();
                let elapsed = (now - last).as_nanos() as f64 / 100.0;
                last = now;

                let live: Vec<u32> = snapshot
                    .load()
                    .processes
                    .iter()
                    .filter(|p| p.exited_at == 0 && p.key.pid > 4)
                    .map(|p| p.key.pid)
                    .collect();
                let alive: std::collections::HashSet<u32> = live.iter().copied().collect();
                tracked.retain(|pid, t| alive.contains(pid) && running(&t.handle));
                for pid in live {
                    if !tracked.contains_key(&pid)
                        && let Some(t) = open_for_stats(pid, &targets)
                    {
                        tracked.insert(pid, t);
                    }
                }

                let mut map = GpuProcessMap::new();
                for t in tracked.values_mut() {
                    let used = process_use(t.handle.raw(), &targets, &mut t.prev, elapsed);
                    if !used.is_empty() {
                        map.insert(t.key, used);
                    }
                }
                out.store(Arc::new(map));
            }
        })
        .expect("failed to spawn the GPU thread");
}

/// A GPU in brief, for the checkup.
#[derive(Clone, Debug)]
pub struct GpuBrief {
    pub name: Arc<str>,
    pub integrated: bool,
}

/// The GPUs here, in brief.
pub fn adapters() -> Vec<GpuBrief> {
    GpuSampler::new()
        .adapters
        .iter()
        .map(|a| GpuBrief {
            name: a.name.clone(),
            integrated: a.integrated,
        })
        .collect()
}

/// An engine that draws (3D, graphics, render), not one that copies,
/// decodes video or computes.
fn draws(engine: &str) -> bool {
    let e = engine.to_ascii_lowercase();
    e.contains("3d") || e.contains("graphics") || e.contains("render")
}

/// How much these processes drew on each GPU over `watch`: pid -> (its
/// place in the GPUs `adapters` lists, its busiest drawing engine there,
/// percent), for those that drew on one. Each is opened for its statistics
/// only, as the per-process sampler does.
pub fn watch_processes(pids: &[u32], watch: Duration) -> HashMap<u32, Vec<(usize, f32)>> {
    let sampler = GpuSampler::new();
    let targets = sampler.targets();
    let drawing: Vec<Vec<bool>> = sampler
        .adapters
        .iter()
        .map(|a| a.nodes.iter().map(|n| draws(&n.name)).collect())
        .collect();
    let mut tracked: Vec<Tracked> = pids
        .iter()
        .filter_map(|&pid| open_for_stats(pid, &targets))
        .collect();
    for t in &mut tracked {
        process_use(t.handle.raw(), &targets, &mut t.prev, 0.0);
    }
    let started = Instant::now();
    thread::sleep(watch);
    let elapsed = started.elapsed().as_nanos() as f64 / 100.0;
    tracked
        .iter_mut()
        .filter_map(|t| {
            let used = process_use(t.handle.raw(), &targets, &mut t.prev, elapsed);
            let busy: Vec<(usize, f32)> = used
                .adapters
                .iter()
                .map(|a| {
                    let drew = a
                        .engines
                        .iter()
                        .zip(&drawing[a.gpu])
                        .filter(|(_, d)| **d)
                        .map(|(u, _)| *u)
                        .fold(0.0, f32::max);
                    (a.gpu, drew)
                })
                .filter(|(_, drew)| *drew > 0.0)
                .collect();
            (!busy.is_empty()).then_some((t.key.pid, busy))
        })
        .collect()
}

/// Display adapters as Windows installed them: one numbered key each.
const DISPLAY_CLASS: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

/// The version of the driver of the adapter with this name, as its maker
/// numbers it where that can be told, with Windows' own number after it.
pub fn driver_version(adapter: &str) -> Option<String> {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;

    use crate::reg;

    let class = reg::open(HKEY_LOCAL_MACHINE, DISPLAY_CLASS, false)?;
    let mut first = None;
    for sub in reg::subkeys(&class) {
        // "0000", "0001", ...; "Properties" and the like are not adapters.
        if sub.len() != 4 || !sub.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some(key) = reg::open(
            HKEY_LOCAL_MACHINE,
            &format!(r"{DISPLAY_CLASS}\{sub}"),
            false,
        ) else {
            continue;
        };
        let (Some(name), Some(version)) = (
            reg::text(&key, "DriverDesc"),
            reg::text(&key, "DriverVersion"),
        ) else {
            continue;
        };
        let told = if name.to_ascii_lowercase().contains("nvidia") {
            nvidia_version(&version)
        } else {
            reg::text(&key, "RadeonSoftwareVersion").filter(|v| !v.trim().is_empty())
        };
        let version = match told {
            Some(told) => format!("{} ({version})", told.trim()),
            None => version,
        };
        if name.eq_ignore_ascii_case(adapter) {
            return Some(version);
        }
        first.get_or_insert(version);
    }
    // No name matched (a renamed or remote adapter): with one driver
    // installed there is no doubt all the same.
    first
}

/// NVIDIA's own number is the last five digits of Windows': 32.0.15.8157
/// is 581.57.
fn nvidia_version(windows: &str) -> Option<String> {
    let digits: String = windows
        .rsplit('.')
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if digits.len() < 5 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let last = &digits[digits.len() - 5..];
    Some(format!("{}.{}", &last[..3], &last[3..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tenths_of_a_degree() {
        assert_eq!(deci_celsius(0), None);
        assert_eq!(deci_celsius(452), Some(45.2));
        assert_eq!(deci_celsius(u32::MAX), None);
    }

    #[test]
    fn samples_adapters() {
        let mut sampler = GpuSampler::new();
        let first = sampler.sample();
        std::thread::sleep(Duration::from_millis(100));
        let second = sampler.sample();
        assert_eq!(first.len(), second.len());
        for a in &second {
            assert!(!a.engines.is_empty(), "{} has no engines", a.name);
            assert!(a.engines.iter().all(|e| (0.0..=100.0).contains(&e.usage)));
            assert!(a.dedicated_used <= a.dedicated_total.max(a.dedicated_used));
            println!(
                "{}: {:.1}% {:?} {:?} °C",
                a.name,
                a.usage,
                a.engines.iter().map(|e| &*e.name).collect::<Vec<_>>(),
                a.temperature
            );
        }
    }

    #[test]
    fn nvidias_version_is_read_from_the_end_of_windows_number() {
        assert_eq!(nvidia_version("32.0.15.8157").as_deref(), Some("581.57"));
        assert_eq!(nvidia_version("31.0.15.3623").as_deref(), Some("536.23"));
        assert_eq!(nvidia_version("27.21.14.5671").as_deref(), Some("456.71"));
        assert_eq!(nvidia_version("1.2"), None);
        assert_eq!(nvidia_version("not.a.version.x"), None);
    }

    /// Whatever draws here has a driver, and Windows knows its version.
    #[test]
    fn the_adapters_driver_has_a_version() {
        let mut sampler = GpuSampler::new();
        for adapter in sampler.sample() {
            let version = driver_version(&adapter.name);
            println!("{}: {version:?}", adapter.name);
            assert!(version.is_some_and(|v| !v.is_empty()));
        }
    }

    /// The sensors are read every two seconds, and NVML starts on a thread
    /// of its own: an NVIDIA GPU has its power within a few readings.
    #[test]
    fn reads_sensors_in_turn() {
        let mut sampler = GpuSampler::new();
        let first = sampler.sample();
        // Not again before their time.
        let again = sampler.sample();
        for (a, b) in first.iter().zip(&again) {
            assert_eq!(a.sensors.len(), b.sensors.len());
        }
        for _ in 0..3 {
            std::thread::sleep(SENSORS_EVERY);
            sampler.sample();
        }
        for a in sampler.sample() {
            for s in &a.sensors {
                println!(
                    "{} / {}: {:.1} {} (high {:?}, critical {:?})",
                    s.device,
                    s.label,
                    s.value,
                    s.kind.unit(),
                    s.high,
                    s.critical
                );
            }
        }
    }
}
