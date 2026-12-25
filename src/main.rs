//! RustPaper: live wallpapers for Windows that stay off your GPU.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod apps;
mod audio;
mod calendar;
mod cmd;
mod clips;
mod colors;
mod config;
mod crisp;
mod dock;
mod engine;
mod extras;
mod find;
mod genie;
mod glass;
mod geom;
mod governor;
mod gpu;
mod grab;
mod icons;
mod island;
mod keys;
mod library;
mod lights;
mod logger;
mod media;
mod mixer;
mod overview;
mod paint;
mod peek;
mod picker;
mod platform;
mod popup;
mod render;
mod shell;
mod shop;
mod source;
mod start;
mod status;
mod strip;
mod sums;
mod switcher;
mod system;
mod tap;
mod thumbs;
mod tile;
mod tray;
mod ui;
mod update;

use anyhow::{Context, Result, bail};
use windows::Win32::{
    Foundation::*,
    System::{Com::*, Console::*, DataExchange::COPYDATASTRUCT, Threading::*},
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, w};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if !args.is_empty() {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    logger::start();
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
    let menu = matches!(borrowed[..], ["start" | "overview" | "clipboard"]) || borrowed.first() == Some(&"tile") && tile::parse(&borrowed[1..]).is_some();
    if !words.is_empty() && command.is_none() && !settings && !pick && !menu {
        bail!("unknown command\n\n{}", cmd::HELP);
    }

    unsafe {
        let mutex = CreateMutexW(None, false, w!("RustPaper.SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return forward(&if words.is_empty() { vec!["settings".into()] } else { words });
        }
        if pick || menu || command == Some(cmd::Cmd::Quit) {
            return Ok(());
        }
        log::info!("RustPaper {}", env!("CARGO_PKG_VERSION"));
        update::tidy();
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
