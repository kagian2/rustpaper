//! RustPaper: live wallpapers for Windows that stay off your GPU.

// The settings page gets its state as one large piece of JSON.
#![recursion_limit = "256"]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod admin;
mod again;
mod apps;
mod audio;
mod board;
mod breaks;
mod calendar;
mod click;
mod clips;
mod cmd;
mod colors;
mod config;
mod convert;
mod crisp;
mod dim;
mod dock;
mod engine;
mod extras;
mod faces;
mod fall;
mod files;
mod find;
mod games;
mod gallery;
mod genie;
mod geom;
mod glass;
mod governor;
mod gpu;
mod grab;
mod guard;
mod hint;
mod handy;
mod here;
mod hours;
mod hud;
mod icons;
mod index;
mod island;
mod keys;
mod library;
mod live;
mod load;
mod lights;
mod logger;
mod lyrics;
mod media;
mod menu;
mod mini;
mod mixer;
mod net;
mod notes;
mod overview;
mod pack;
mod paint;
mod panel;
mod parallax;
mod peek;
mod phone;
mod picker;
mod platform;
mod plugins;
mod popup;
mod quick;
mod float;
mod folders;
mod fix;
mod focus;
mod fonts;
mod cursors;
mod curtain;
mod deeds;
mod wheel;
mod todo;
mod preview;
mod profiles;
mod rename;
mod render;
mod replay;
mod rules;
mod saver;
mod scratch;
mod sensors;
mod seek;
mod setup;
mod shelf;
mod shell;
mod shop;
mod sizes;
mod skins;
mod snip;
mod sound;
mod spaces;
mod sorter;
mod source;
mod start;
mod status;
mod strip;
mod sums;
mod switcher;
mod system;
mod tap;
mod theme;
mod thumbs;
mod tile;
mod timer;
mod tint;
mod times;
mod toast;
mod top;
mod tray;
mod ui;
mod update;
mod volume;
mod wallrules;
mod weather;
mod who;
mod widgets;
mod wobble;

use anyhow::{Context, Result, bail};
use windows::Win32::{
    Foundation::*,
    System::{Com::*, Console::*, DataExchange::COPYDATASTRUCT, Threading::*},
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, w};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    admin::begin();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if !args.is_empty() {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    // With an administrator's rights: it may not touch files of the user.
    if args.first().is_some_and(|a| a == "guard") {
        let done = match args.get(1).map(String::as_str) {
            None => guard::help(),
            Some("on") => args.get(2).context("for whom?").and_then(|user| guard::install(user)),
            Some("off") => guard::remove(),
            _ => Err(anyhow::anyhow!("unknown command")),
        };
        std::process::exit(done.inspect_err(|e| eprintln!("rustpaper: {e:#}")).is_err() as i32);
    }
    if args.first().is_some_and(|a| a == "admin") {
        let done = match (args.get(1).map(String::as_str), args.get(2)) {
            (Some("on"), Some(user)) => admin::install(user, args.get(3).is_some_and(|b| b == "boot")),
            _ => Err(anyhow::anyhow!("unknown command")),
        };
        std::process::exit(done.inspect_err(|e| eprintln!("rustpaper: {e:#}")).is_err() as i32);
    }
    logger::start();
    // The uninstaller: nothing of ours stays in other programs.
    if args == ["tidy"] {
        tint::remove();
        let _ = handy::put_fetch(false);
        let folders = folders::restore();
        let done = fonts::set_system("").and(folders);
        std::process::exit(done.inspect_err(|e| eprintln!("rustpaper: {e:#}")).is_err() as i32);
    }
    if let Err(e) = start(&args) {
        log::error!("{e:#}");
        if args.is_empty() {
            let text = HSTRING::from(format!("RustPaper could not start.\n\n{e:#}"));
            unsafe { MessageBoxW(None, &text, w!("RustPaper"), MB_ICONERROR) };
        } else {
            eprintln!("rustpaper: {e:#}");
        }
        std::process::exit(1);
    }
}

fn start(args: &[String]) -> Result<()> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words[..] {
        ["help" | "--help" | "-h" | "/?"] => {
            println!("{}", cmd::HELP);
            return Ok(());
        }
        ["--version" | "-V"] => {
            println!("rustpaper {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        // Not for people: with the rights of the user, asked by the one with more.
        ["fetch", how @ ("on" | "off")] => return handy::put_fetch(how == "on"),
        ["snapshot", source, out] => return snapshot(source, out),
        // Not for people: how copies that fit the screen are made.
        ["fit", ref rest @ ..] => return render::fit::work(rest),
        _ => {}
    }
    // Resolve paths here: the running copy has a different current folder.
    let mut words: Vec<String> = args.to_vec();
    if words.first().is_some_and(|w| w == "set")
        && let Some(s) = words.get_mut(1)
        && std::path::Path::new(s).exists()
    {
        *s = std::path::absolute(&s)?.to_string_lossy().into_owned();
    }
    let borrowed: Vec<&str> = words.iter().map(String::as_str).collect();
    let command = cmd::parse(&borrowed);
    let settings = borrowed == ["settings"];
    let pick = matches!(borrowed[..], ["pick"] | ["pick", "next" | "previous" | "take" | "close"]);
    // For other keyboards, scripts and to try things.
    let menu = matches!(borrowed[..], ["start" | "overview" | "clipboard" | "top" | "scratch" | "quick" | "wheel" | "snip" | "board" | "replay" | "color" | "mini" | "awake" | "fix" | "reopen" | "explorer" | "find" | "phone" | "shelf" | "sort" | "convert" | "rename"]) || borrowed.first() == Some(&"tile") && tile::parse(&borrowed[1..]).is_some() || borrowed.first() == Some(&"space") && spaces::parse(&borrowed[1..]).is_some();
    if !words.is_empty() && command.is_none() && !settings && !pick && !menu {
        bail!("unknown command\n\n{}", cmd::HELP);
    }

    // The one with an administrator's rights cannot be found by its mutex.
    let small = pick || menu || command == Some(cmd::Cmd::Quit);
    let there = unsafe { FindWindowW(ui::CONTROL_CLASS, None) }.is_ok();
    if (!small || there) && admin::hand_over() {
        return match words.is_empty() {
            true if there => forward(&["settings".into()]),
            true => Ok(()),
            false => forward(&words),
        };
    }
    unsafe {
        let mut mutex = CreateMutexW(None, false, w!("RustPaper.SingleInstance"))?;
        let mut taken = GetLastError() == ERROR_ALREADY_EXISTS;
        // One that crashed takes a moment to be gone.
        for _ in 0..100 {
            if !taken || std::env::var_os(logger::AGAIN).is_none() {
                break;
            }
            let _ = CloseHandle(mutex);
            std::thread::sleep(std::time::Duration::from_millis(50));
            mutex = CreateMutexW(None, false, w!("RustPaper.SingleInstance"))?;
            taken = GetLastError() == ERROR_ALREADY_EXISTS;
        }
        if taken {
            return forward(&if words.is_empty() { vec!["settings".into()] } else { words });
        }
        if pick || menu || command == Some(cmd::Cmd::Quit) {
            return Ok(());
        }
        logger::STAYS.store(true, std::sync::atomic::Ordering::SeqCst);
        log::info!("RustPaper {}", env!("CARGO_PKG_VERSION"));
        update::tidy();
        phone::tidy();
        let config = config::Config::load_or_reset();
        // The first steps are part of the settings window.
        ui::start(!config.general.welcomed || settings);
        if let Some(c) = command {
            cmd::send(c);
        }
        let result = engine::run(config);
        ui::remove_tray();
        if update::AGAIN.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = CloseHandle(mutex);
            if admin::SWITCH.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                return result.and(admin::switch());
            }
            std::process::Command::new(std::env::current_exe()?).arg("settings").spawn()?;
        }
        result
    }
}

/// Pass the command to the copy that is already running.
fn forward(words: &[String]) -> Result<()> {
    unsafe {
        let hwnd = FindWindowW(ui::CONTROL_CLASS, None).context("RustPaper is still starting, try again")?;
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        let text = words.join("\n");
        let data = COPYDATASTRUCT { dwData: 0, cbData: text.len() as u32, lpData: text.as_ptr() as _ };
        let ok = SendMessageW(hwnd, WM_COPYDATA, None, Some(LPARAM(&data as *const _ as isize)));
        if ok.0 != 1 {
            bail!("the running copy did not accept that");
        }
        Ok(())
    }
}

fn snapshot(source: &str, out: &str) -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let source::Media::Shader(code) = source::resolve(source)?.media else {
        bail!("snapshot only works with shaders");
    };
    thumbs::snapshot(&gpu::Gpu::new()?, &code, 1920, 1080)?.save(out)?;
    println!("wrote {out}");
    Ok(())
}
