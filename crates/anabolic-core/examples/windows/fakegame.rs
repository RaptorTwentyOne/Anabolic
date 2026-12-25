// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! A stand-in for a game: a Direct3D 11 window that presents at a steady
//! pace and hitches on purpose, each hitch of a known kind, so that a
//! recorded session can be checked against what really happened.
//!
//! cargo run -p anabolic-core --example fakegame -- [--fps N] [--seconds N]
//!     [--every-ms N] [--hitch-ms N] [--kinds own,worker,sleep,hog] [--log FILE]
//!     [--left N --top N] [--sound MS]
//!
//! own: the presenting thread computes. worker: another thread computes
//! while the presenting one waits for it. sleep: nothing runs. hog: another
//! program takes the processor (the whole process is then held to one
//! processor, as on a machine with too few).
//!
//! --sound MS: the game plays silence, and at each hitch stops feeding its
//! stream for MS, as a game that falls behind does to its sound. Nothing is
//! heard; Windows' audio engine finds the stream empty all the same.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDeviceAndSwapChain, ID3D11Device,
    ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGISwapChain,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioRenderClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, GetCurrentProcess,
    GetCurrentThreadId, HIGH_PRIORITY_CLASS, INFINITE, OpenEventW, SetEvent, SetPriorityClass,
    SetProcessAffinityMask, SetWaitableTimer, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, MSG,
    PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, WM_DESTROY,
    WM_QUIT, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

/// EVENT_MODIFY_STATE | SYNCHRONIZE.
const EVENT_ACCESS: u32 = 0x0002 | 0x0010_0000;
/// TIMER_ALL_ACCESS.
const TIMER_ACCESS: u32 = 0x001F_0003;

/// Computes for `span`, where a profiler finds it: in this program's module.
#[inline(never)]
fn compute(span: Duration) -> u64 {
    let until = Instant::now() + span;
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    while Instant::now() < until {
        for _ in 0..2_000 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
        }
    }
    std::hint::black_box(x)
}

fn option(name: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == name {
            return args.next();
        }
    }
    None
}

fn number(name: &str, default: u64) -> u64 {
    option(name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// The other program: holds `processor` for `ms` each time `event` is set.
fn hog(event: &str, processor: u32, ms: u64) {
    unsafe {
        let _ = SetProcessAffinityMask(GetCurrentProcess(), 1usize << processor);
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        let Ok(event) = OpenEventW(
            windows::Win32::System::Threading::SYNCHRONIZATION_ACCESS_RIGHTS(EVENT_ACCESS),
            false,
            &HSTRING::from(event),
        ) else {
            return;
        };
        // A minute without work: the game is gone.
        while WaitForSingleObject(event, 60_000).0 == 0 {
            compute(Duration::from_millis(ms));
        }
        let _ = CloseHandle(event);
    }
}

/// Plays silence on the default playback device, a tenth of a second
/// ahead, and leaves the stream unfed while `starve_until` (milliseconds
/// since `started`) is ahead. Returns only when something fails: a machine
/// without a playback device, say.
fn sound(started: Instant, starve_until: &AtomicU64) -> windows::core::Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = client.GetMixFormat()?;
        // A buffer of 100 ms, in units of 100 ns.
        let made = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, format, None);
        CoTaskMemFree(Some(format as _));
        made?;
        let frames = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;
        loop {
            let now = started.elapsed().as_millis() as u64;
            if now >= starve_until.load(Ordering::Relaxed) {
                let free = frames.saturating_sub(client.GetCurrentPadding()?);
                if free > 0 {
                    render.GetBuffer(free)?;
                    render.ReleaseBuffer(free, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Sleeps to `at`: a high resolution timer for most of it, the rest spun.
fn sleep_until(timer: HANDLE, at: Instant) {
    let left = at.saturating_duration_since(Instant::now());
    if left > Duration::from_micros(700) {
        // Negative: relative, in units of 100 ns.
        let due = -((left - Duration::from_micros(400)).as_nanos() as i64 / 100);
        unsafe {
            if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                WaitForSingleObject(timer, INFINITE);
            }
        }
    }
    while Instant::now() < at {
        std::hint::spin_loop();
    }
}

pub fn main() {
    if let Some(event) = option("--hog") {
        hog(
            &event,
            number("--processor", 0) as u32,
            number("--hitch-ms", 60),
        );
        return;
    }
    let fps = number("--fps", 144).clamp(10, 1000);
    let seconds = number("--seconds", 60);
    let every = Duration::from_millis(number("--every-ms", 3000).max(200));
    let hitch = Duration::from_millis(number("--hitch-ms", 60));
    let kinds: Vec<String> = option("--kinds")
        .unwrap_or_else(|| "own,worker,sleep".into())
        .split(',')
        .map(str::to_string)
        .collect();
    let mut log = option("--log").and_then(|path| std::fs::File::create(path).ok());
    let frame = Duration::from_nanos(1_000_000_000 / fps);
    let sound_ms = number("--sound", 0);
    let starve_until = Arc::new(AtomicU64::new(0));

    // Another program to take the processor away, and one processor for
    // both: only then is there nowhere else for the game to run.
    let mut other = None;
    let mut hog_event = None;
    if kinds.iter().any(|k| k == "hog") {
        let processor = number("--processor", 2) as u32;
        let name = format!("Local\\anabolic-fakegame-{}", std::process::id());
        unsafe {
            let _ = SetProcessAffinityMask(GetCurrentProcess(), 1usize << processor);
            hog_event = CreateEventW(None, false, false, &HSTRING::from(name.as_str())).ok();
        }
        let exe = std::env::current_exe().expect("this program's path");
        let copy = exe.with_file_name("anabolic-hog.exe");
        let _ = std::fs::copy(&exe, &copy);
        other = std::process::Command::new(&copy)
            .args(["--hog", &name, "--processor", &processor.to_string()])
            .args(["--hitch-ms", &hitch.as_millis().to_string()])
            .spawn()
            .ok();
    }

    // The worker computes when told and says when it is done.
    let (to_worker, worker_asked) = mpsc::channel::<Duration>();
    let (worker_done, from_worker) = mpsc::channel::<u32>();
    std::thread::spawn(move || {
        let tid = unsafe { GetCurrentThreadId() };
        for span in worker_asked {
            compute(span);
            let _ = worker_done.send(tid);
        }
    });

    unsafe {
        let instance = GetModuleHandleW(None).expect("the module");
        let class = w!("AnabolicFakeGame");
        RegisterClassW(&WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            Default::default(),
            class,
            w!("Fake game"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            // A place of its own on request, for tests that point at it.
            option("--left").map_or(CW_USEDEFAULT, |_| number("--left", 0) as i32),
            option("--top").map_or(CW_USEDEFAULT, |_| number("--top", 0) as i32),
            960,
            540,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .expect("the window");
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: 960,
                Height: 540,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: hwnd,
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let mut swap: Option<IDXGISwapChain> = None;
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDeviceAndSwapChain(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&desc),
            Some(&mut swap),
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .expect("Direct3D 11");
        let (swap, device, context) = (swap.unwrap(), device.unwrap(), context.unwrap());
        let back: ID3D11Texture2D = swap.GetBuffer(0).expect("the back buffer");
        let mut view: Option<ID3D11RenderTargetView> = None;
        device
            .CreateRenderTargetView(&back, None, Some(&mut view))
            .expect("the render target");
        let view = view.unwrap();
        let timer = CreateWaitableTimerExW(
            None,
            None,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ACCESS,
        )
        .expect("a timer");

        let presenter = GetCurrentThreadId();
        if let Some(log) = &mut log {
            let _ = writeln!(log, "pid {} presenter {presenter}", std::process::id());
        }
        let started = Instant::now();
        if sound_ms > 0 {
            let starve_until = starve_until.clone();
            std::thread::spawn(move || {
                if let Err(e) = sound(started, &starve_until) {
                    eprintln!("no sound: {e}");
                }
            });
        }
        let mut next = started + frame;
        let mut next_hitch = started + every;
        let mut hitches = 0usize;
        let mut frames = 0u64;
        'game: loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'game;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if started.elapsed() >= Duration::from_secs(seconds) {
                break;
            }
            // The game's own work of every frame.
            compute(Duration::from_micros(1500));
            if Instant::now() >= next_hitch {
                next_hitch += every;
                let kind = kinds[hitches % kinds.len()].as_str();
                hitches += 1;
                let at = started.elapsed().as_secs_f64();
                starve_until.store((at * 1000.0) as u64 + sound_ms, Ordering::Relaxed);
                let mut who = presenter;
                match kind {
                    "own" => {
                        compute(hitch);
                    }
                    "worker" => {
                        let _ = to_worker.send(hitch);
                        who = from_worker.recv().unwrap_or(0);
                    }
                    "sleep" => std::thread::sleep(hitch),
                    "hog" => {
                        if let Some(event) = hog_event {
                            let _ = SetEvent(event);
                        }
                        // Runnable all the while, and not run.
                        compute(Duration::from_micros(200));
                        who = other.as_ref().map_or(0, std::process::Child::id);
                    }
                    _ => {}
                }
                if let Some(log) = &mut log {
                    let _ = writeln!(log, "{at:.3} {kind} {} {who}", hitch.as_millis());
                    let _ = log.flush();
                }
            }
            let shade = (frames % 240) as f32 / 240.0;
            context.ClearRenderTargetView(&view, &[0.05, 0.1 + 0.3 * shade, 0.2, 1.0]);
            let _ = swap.Present(0, DXGI_PRESENT(0));
            frames += 1;
            sleep_until(timer, next);
            next += frame;
            // After a hitch the pace goes on from now: no burst to catch up.
            let now = Instant::now();
            if next < now {
                next = now + frame;
            }
        }
        let _ = CloseHandle(timer);
    }
    if let Some(mut other) = other {
        let _ = other.kill();
    }
    if let Some(log) = &mut log {
        let _ = writeln!(log, "end");
    }
}
