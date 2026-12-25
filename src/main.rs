#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Blink: hotkey screen sharing straight from one PC to another.
mod audio;
mod chooser;
mod code;
mod code_ui;
mod easy;
mod gpu;
mod home;
mod keys;
mod mixer;
mod net;
mod pattern;
mod picker;
mod profile;
mod rate;
mod room;
mod share;
mod skin;
mod ui;
mod viewer;
mod win;

use anyhow::{Context, Result, bail};
use std::{path::PathBuf, time::{Duration, Instant}};
use ui::{UiMsg, post};
use windows::{
    Win32::{
        Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFStartup},
        System::{Com::{COINIT_APARTMENTTHREADED, CoInitializeEx}, LibraryLoader::LoadLibraryW},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
        },
    },
    core::w,
};

fn main() {
    if let Err(e) = start() {
        log!("fatal: {e:#}");
        if !std::env::args().any(|a| a == "--background") {
            unsafe { MessageBoxW(None, &win::wide(&format!("Blink couldn't start.\n\n{e:#}")), w!("Blink"), MB_OK | MB_ICONERROR) };
        }
        std::process::exit(1);
    }
}

fn start() -> Result<()> {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |n: &str| args.iter().any(|a| a == n);
    let value = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let seconds = value("--seconds").and_then(|s| s.parse().ok()).unwrap_or(20);
    if flag("--test-tone") {
        return pattern::tone(seconds);
    }
    if flag("--test-pattern") {
        let size = if flag("--hd") { (1920, 1080) } else { (1280, 720) };
        return pattern::run(seconds, size, value("--fps").and_then(|s| s.parse().ok()).unwrap_or(60));
    }
    // Started by Windows: wait near the clock, and leave any open copy alone.
    let quiet = flag(easy::QUIET);
    if quiet && ui::is_running() || args.is_empty() && ui::already_running() {
        return Ok(());
    }
    if unsafe { LoadLibraryW(w!("mfplat.dll")) }.is_err() {
        bail!(
            "This edition of Windows is missing its video features.\n\nOpen Settings, search for \"Optional features\", \
             add \"Media Feature Pack\", restart, and open Blink again."
        );
    }
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE)? };

    let dir = match value("--profile") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(std::env::var_os("APPDATA").context("no APPDATA folder")?).join("Blink"),
    };
    let mut profile = profile::Profile::load(dir.clone())?;
    if let Some(n) = value("--name") {
        profile.set_name(n);
    }
    win::open_log(&dir);
    // Copies with their own profile are for tests, and never touch the user's desktop or Start menu.
    let place = match value("--easy-in") {
        Some(p) => Some(easy::Place::Test(p.into())),
        None => value("--profile").is_none().then_some(easy::Place::Real),
    };
    if let Some(p) = &place {
        p.follow();
    }
    let set = ui::Settings {
        offer: place.is_some() && !profile.offered() && !quiet,
        place,
        quiet,
        name: profile.name().to_string(),
        videos: profile.videos(),
        smooth: profile.smooth(),
        sound: profile.sound(),
        all_sound: flag("--all-sound"),
        keys: profile.keys(),
        volumes: profile.volumes().to_vec(),
        hotkeys: !flag("--no-hotkeys"),
        private: flag("--private"),
        auto_watch: flag("--auto-watch"),
        background: flag("--background"),
    };

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let net = rt.block_on(net::start(profile, flag("--local-only"), Box::new(|e| {
        log!("net: {}", net::describe(&e));
        post(UiMsg::Net(e));
    })))?;

    // Test hooks: drive the app from the command line instead of the keyboard.
    if flag("--window") {
        post(UiMsg::Hello);
    }
    if flag("--join-window") {
        post(UiMsg::JoinWindow);
    }
    if let Some(c) = value("--join") {
        post(UiMsg::Join(c));
    }
    for _ in 0..value("--invites").and_then(|s| s.parse().ok()).unwrap_or(0) {
        post(UiMsg::Invite);
    }
    if let Some(title) = value("--share-window") {
        let after = value("--share-after").and_then(|s| s.parse().ok()).unwrap_or(3.0);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(after));
            match pattern::find(&title) {
                Some(h) => post(UiMsg::Picked(share::Source::Window(h), true)),
                None => log!("test: window not found"),
            }
        });
    }
    if flag("--share-screen") {
        let after = value("--share-after").and_then(|s| s.parse().ok()).unwrap_or(1.0);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(after));
            let main = picker::monitors().into_iter().find(|m| {
                let r = win::monitor_rect(*m);
                (r.left, r.top) == (0, 0)
            });
            if let Some(m) = main {
                post(UiMsg::Picked(share::Source::Monitor(m.0 as isize), true));
            }
        });
    }
    // Encodes as if someone were watching, to measure what sharing costs this PC alone.
    share::PRETEND_WATCHED.store(flag("--pretend-watched"), std::sync::atomic::Ordering::Relaxed);
    if let Some(s) = value("--picker-after").and_then(|s| s.parse().ok()) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(s));
            post(UiMsg::ShareKey);
        });
    }
    if let Some(s) = value("--watch-after").and_then(|s| s.parse().ok()) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(s));
            post(UiMsg::WatchKey);
        });
    }
    if let Some(s) = value("--leave-after").and_then(|s| s.parse().ok()) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(s));
            post(UiMsg::Leave);
        });
    }
    if let Some(s) = value("--quit-after").and_then(|s| s.parse().ok()) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(s));
            post(UiMsg::Quit);
        });
    }
    ui::run(net, set, started)
}
