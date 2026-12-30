//! Web wallpapers in WebView2 (the Edge engine that ships with Windows).

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::Win32::Foundation::{HWND, RECT};
use windows_core::{HSTRING, Interface, PWSTR, w};

use super::{Frame, Wallpaper};
use crate::{
    config::{Adjust, Config, local_dir},
    gpu::Gpu,
    media,
    source::{Media, Props, lively_value, lively_values},
    system,
};

/// Starts the browser engine the first time a page needs it.
#[derive(Default)]
pub struct Browser {
    env: Option<ICoreWebView2Environment>,
}

pub fn environment(profile: &str) -> Result<ICoreWebView2Environment> {
    let data = HSTRING::from(local_dir().join(profile).as_os_str());
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        // RustPaper decides what is hidden; the browser would guess wrong
        // because the desktop is always "behind" something.
        options.set_additional_browser_arguments(
            "--autoplay-policy=no-user-gesture-required --disable-features=CalculateNativeWinOcclusion".into(),
        );
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let (tx, rx) = std::sync::mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(None, &data, &options, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |result, env| {
            result?;
            let _ = tx.send(env);
            Ok(())
        }),
    )
    .map_err(|e| anyhow!("WebView2 did not start: {e:?}"))?;
    rx.recv()?.context("WebView2 returned nothing")
}

pub fn controller(env: &ICoreWebView2Environment, hwnd: HWND) -> Result<ICoreWebView2Controller> {
    let (tx, rx) = std::sync::mpsc::channel();
    let env = env.clone();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            env.CreateCoreWebView2Controller(hwnd, &handler).map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |result, c| {
            result?;
            let _ = tx.send(c);
            Ok(())
        }),
    )
    .map_err(|e| anyhow!("WebView2 could not open a page: {e:?}"))?;
    rx.recv()?.context("WebView2 returned nothing")
}

/// Call `f` with every string the page posts.
pub fn on_message(view: &ICoreWebView2, mut f: impl FnMut(String) + 'static) -> Result<()> {
    let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let mut text = PWSTR::null();
            if unsafe { args.TryGetWebMessageAsString(&mut text) }.is_ok() {
                f(take_pwstr(text));
            }
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { view.add_WebMessageReceived(&handler, &mut token)? };
    Ok(())
}

/// No popups, no permission prompts, no dev tools.
pub fn lock_down(view: &ICoreWebView2) -> Result<()> {
    let mut token = 0;
    unsafe {
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| match args {
                Some(a) => a.SetHandled(true),
                None => Ok(()),
            })),
            &mut token,
        )?;
        view.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| match args {
                Some(a) => a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY),
                None => Ok(()),
            })),
            &mut token,
        )?;
        let s = view.Settings()?;
        s.SetAreDevToolsEnabled(false)?;
        s.SetAreDefaultContextMenusEnabled(false)?;
        s.SetIsStatusBarEnabled(false)?;
        s.SetIsZoomControlEnabled(false)?;
        s.SetAreDefaultScriptDialogsEnabled(false)?;
        s.SetAreHostObjectsAllowed(false)?;
    }
    Ok(())
}

impl Browser {
    pub fn open(&mut self, hwnd: HWND, size: (u32, u32), from: &Media) -> Result<Web> {
        let env = match &self.env {
            Some(e) => e.clone(),
            None => self.env.insert(environment("browser")?).clone(),
        };
        let controller = controller(&env, hwnd)?;
        // Closes the page if anything below fails.
        let mut web = Web {
            view: unsafe { controller.CoreWebView2()? },
            controller,
            wants_audio: Rc::default(),
            wants_track: Rc::default(),
            wants_system: Rc::default(),
            sent_track: None,
            sent_system: Instant::now(),
            crashed: Rc::default(),
            loaded: Rc::default(),
            arrived: false,
            engine: matches!(from, Media::Page { props: Props::WallpaperEngine(_), .. }),
            sent_fps: 0,
            cursor: None,
            clicks: false,
            pressed: false,
            style: Default::default(),
        };
        let view = &web.view;
        unsafe {
            web.controller.cast::<ICoreWebView2Controller2>()?.SetDefaultBackgroundColor(
                COREWEBVIEW2_COLOR { A: 255, R: 0, G: 0, B: 0 },
            )?;
            web.controller.SetBounds(RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 })?;
            lock_down(view)?;
            stay(view)?;
            let props = match from {
                Media::Page { props: Props::Lively(p), .. } => {
                    serde_json::json!({ "lively": lively_values(p) })
                }
                Media::Page { props: Props::WallpaperEngine(p), .. } => serde_json::json!({ "engine": p }),
                _ => serde_json::Value::Null,
            };
            let script = format!("window.__rustpaperProps = {props};\n{}", include_str!("web.js"));
            let added = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|r, _| r));
            view.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(script), &added)?;

            let wants = web.wants_audio.clone();
            let (track, system) = (web.wants_track.clone(), web.wants_system.clone());
            let loaded = web.loaded.clone();
            on_message(view, move |m| match m.as_str() {
                "audio" => wants.set(true),
                "track" => track.set(true),
                "system" => system.set(true),
                "loaded" => loaded.set(true),
                _ => {}
            })?;
            let crashed = web.crashed.clone();
            let mut token = 0;
            view.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, _| {
                    crashed.set(true);
                    Ok(())
                })),
                &mut token,
            )?;

            let url = match from {
                Media::Page { root, file, .. } => {
                    view.cast::<ICoreWebView2_3>()?.SetVirtualHostNameToFolderMapping(
                        w!("wallpaper.rustpaper"),
                        &HSTRING::from(root.as_os_str()),
                        COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
                    )?;
                    format!("https://wallpaper.rustpaper/{}", escape(file))
                }
                Media::Url(u) => u.clone(),
                _ => return Err(anyhow!("not a web wallpaper")),
            };
            view.Navigate(&HSTRING::from(url))?;
            web.controller.SetIsVisible(true)?;
        }
        web.sent_fps = 0;
        Ok(web)
    }
}

fn escape(file: &str) -> String {
    file.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub struct Web {
    controller: ICoreWebView2Controller,
    view: ICoreWebView2,
    wants_audio: Rc<Cell<bool>>,
    wants_track: Rc<Cell<bool>>,
    wants_system: Rc<Cell<bool>>,
    /// The song the page knows about: its title, artist and cover.
    sent_track: Option<Option<(String, String, u32)>>,
    sent_system: Instant,
    crashed: Rc<Cell<bool>>,
    /// A page has just arrived and knows nothing yet.
    loaded: Rc<Cell<bool>>,
    arrived: bool,
    /// Made for Wallpaper Engine rather than Lively.
    engine: bool,
    sent_fps: u32,
    cursor: Option<(i32, i32)>,
    /// Clicks are passed on, as set, and the button is down.
    clicks: bool,
    pressed: bool,
    /// CSS filter and transform.
    style: [String; 2],
}

impl Web {
    fn send(&self, json: serde_json::Value) {
        unsafe {
            let _ = self.view.PostWebMessageAsJson(&HSTRING::from(json.to_string()));
        }
    }
}

impl Web {
    /// Tell the page about the mouse, in pixels from its top left.
    fn mouse(&self, what: &str, (x, y): (i32, i32)) -> Result<()> {
        let mut scale = 1.0;
        unsafe {
            let _ = self.controller.cast::<ICoreWebView2Controller3>()?.RasterizationScale(&mut scale);
            let mut event = serde_json::json!({ "type": what, "x": x as f64 / scale, "y": y as f64 / scale });
            if self.pressed || what != "mouseMoved" {
                event["button"] = "left".into();
                event["buttons"] = ((what != "mouseReleased") as u32).into();
                event["clickCount"] = ((what != "mouseMoved") as u32).into();
            }
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
            let _ = self.view.CallDevToolsProtocolMethod(w!("Input.dispatchMouseEvent"), &HSTRING::from(event.to_string()), &done);
        }
        Ok(())
    }

    fn press(&mut self, down: bool, at: (i32, i32)) -> Result<()> {
        if self.pressed == down {
            return Ok(());
        }
        self.pressed = down;
        self.mouse(if down { "mousePressed" } else { "mouseReleased" }, at)
    }
}

/// A click may not turn the wallpaper into another site, start a program or
/// fetch a file.
fn stay(view: &ICoreWebView2) -> Result<()> {
    let mut token = 0;
    unsafe {
        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|here, args| {
                let (Some(here), Some(a)) = (here, args) else { return Ok(()) };
                let (mut by_hand, mut to, mut from) = (Default::default(), PWSTR::null(), PWSTR::null());
                a.IsUserInitiated(&mut by_hand)?;
                a.Uri(&mut to)?;
                here.Source(&mut from)?;
                let (to, from) = (take_pwstr(to), take_pwstr(from));
                // Our own first step counts as one by hand, too.
                if by_hand.as_bool() && from != "about:blank" && host(&to) != host(&from) {
                    a.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        if let Ok(v) = view.cast::<ICoreWebView2_4>() {
            v.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(|_, args| match args {
                    Some(a) => a.SetCancel(true),
                    None => Ok(()),
                })),
                &mut token,
            )?;
        }
        if let Ok(v) = view.cast::<ICoreWebView2_18>() {
            v.add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| match args {
                    Some(a) => a.SetCancel(true),
                    None => Ok(()),
                })),
                &mut token,
            )?;
        }
    }
    Ok(())
}

/// `https://a.b/c?d` is at `https://a.b`.
fn host(url: &str) -> &str {
    let start = url.find("://").map_or(0, |i| i + 3);
    url[start..].find(['/', '?', '#']).map_or(url, |i| &url[..start + i])
}

/// A cover as text, the way pages take it.
fn picture(cover: &image::RgbaImage) -> Option<String> {
    let mut png = std::io::Cursor::new(Vec::new());
    cover.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(base64(png.get_ref()))
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { SIGNS[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

impl Wallpaper for Web {
    fn frame(&mut self, _: &Gpu, f: &Frame) -> Result<()> {
        if self.crashed.get() {
            return Err(anyhow!("the page crashed"));
        }
        // Repeated now and then because a page that is still loading misses it.
        let loaded = self.loaded.take();
        self.arrived |= loaded;
        if self.sent_fps == 0 || loaded {
            self.send(serde_json::json!({ "fps": f.fps, "paused": false, "style": self.style }));
            self.sent_fps = f.fps * 2;
        }
        self.sent_fps -= 1;
        if self.wants_audio.get() {
            self.send(serde_json::json!({ "audio": f.audio.as_slice() }));
        }
        if self.wants_track.get() {
            media::watch(media::WALLPAPER, true);
            let now = media::now();
            let id = now.as_ref().map(|t| (t.title.clone(), t.artist.clone(), t.cover_id));
            if self.sent_track.as_ref() != Some(&id) {
                self.sent_track = Some(id);
                let track = now.map(|t| {
                    serde_json::json!({
                        "Title": t.title, "Artist": t.artist, "AlbumArtist": t.artist, "AlbumTitle": "",
                        "Thumbnail": t.cover.as_ref().and_then(|c| picture(c)),
                    })
                });
                self.send(serde_json::json!({ "track": track }));
            }
        }
        if self.wants_system.get() && self.sent_system.elapsed() >= Duration::from_secs(1) {
            self.sent_system = Instant::now();
            if let Some(l) = system::load() {
                self.send(serde_json::json!({ "system": l }));
            }
        }
        if let Some(at) = f.cursor
            && self.cursor != f.cursor
        {
            // The desktop swallows mouse input, so moves are passed along.
            self.mouse("mouseMoved", at)?;
        }
        self.cursor = f.cursor;
        for &(down, at) in f.taps {
            self.press(down, at)?;
        }
        Ok(())
    }

    fn set_paused(&mut self, paused: bool, hidden: bool) {
        if paused && self.pressed {
            // It would be held forever.
            let _ = self.press(false, self.cursor.unwrap_or_default());
        }
        self.send(serde_json::json!({ "paused": paused }));
        self.sent_fps = 0;
        unsafe {
            // Only when nobody can see it: an invisible page draws black.
            let _ = self.controller.SetIsVisible(!(paused && hidden));
            if let Ok(v) = self.view.cast::<ICoreWebView2_3>() {
                if paused && hidden {
                    let _ = v.TrySuspend(&TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(()))));
                } else {
                    let _ = v.Resume();
                }
            }
        }
    }

    fn adjust(&mut self, _: &Gpu, a: &Adjust) -> Result<()> {
        let part = |v: i32| 1.0 + v as f32 / 100.0;
        self.style = [String::new(), String::new()];
        if a.recolors() {
            self.style[0] = format!(
                "brightness({}) contrast({}) saturate({}) sepia({}) blur({}vh)",
                part(a.brightness), part(a.contrast), part(a.color),
                a.warmth.max(0) as f32 / 300.0, (a.blur * a.blur) as f32 / 2500.0
            );
        }
        if a.zoom > 100 {
            let shift = |v: i32| -v as f32 / 200.0 * (a.zoom - 100) as f32;
            self.style[1] = format!("translate({}%, {}%) scale({})", shift(a.x), shift(a.y), a.zoom as f32 / 100.0);
        }
        self.sent_fps = 0;
        Ok(())
    }

    fn property(&mut self, name: &str, definition: &serde_json::Value) {
        // Wallpaper Engine pages get the whole definition, as they do there.
        let value = match definition.get("folder") {
            Some(_) => lively_value(definition, &definition["value"]),
            None if self.engine => definition.clone(),
            None => definition["value"].clone(),
        };
        self.send(serde_json::json!({ "property": [name, value] }));
    }

    fn ready(&self) -> bool {
        self.arrived
    }

    fn configure(&mut self, config: &Config) {
        if let Ok(v) = self.view.cast::<ICoreWebView2_8>() {
            let _ = unsafe { v.SetIsMuted(config.wallpaper.volume == 0) };
        }
        self.clicks = config.wallpaper.clicks;
    }

    fn wants_audio(&self) -> bool {
        self.wants_audio.get()
    }

    fn wants_taps(&self) -> bool {
        self.clicks || self.pressed
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        if self.wants_track.get() {
            media::watch(media::WALLPAPER, false);
        }
        unsafe {
            let _ = self.controller.Close();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_like_everyone_else() {
        let all = ["", "f", "fo", "foo", "foob"].map(|t| super::base64(t.as_bytes()));
        assert_eq!(all, ["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg=="]);
    }

    #[test]
    fn knows_when_a_link_leads_away() {
        use super::host;
        assert_eq!(host("https://a.b/c?d"), host("https://a.b#x"));
        assert_ne!(host("https://a.b.evil/c"), host("https://a.b/c"));
        assert_ne!(host("steam://run/1"), host("https://run/1"));
        assert_eq!((host("mailto:x@y.z"), host("https://ü.de/ß")), ("mailto:x@y.z", "https://ü.de"));
    }

    /// A page in a window nobody sees. Set `RUSTPAPER_HOME` to an empty folder.
    #[test]
    #[ignore]
    fn clicks_arrive_and_links_stay() {
        use super::*;
        use windows::Win32::{System::Com::*, UI::WindowsAndMessaging::*};
        assert!(std::env::var_os("RUSTPAPER_HOME").is_some());
        let root = std::env::temp_dir().join(format!("rustpaper-click-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.html"), "<body style='margin:0'><a href='https://example.com/' style='position:absolute;left:300px;top:0;width:100px;height:100px'>away</a>\
            <a href='steam://nothing' style='position:absolute;left:300px;top:200px;width:100px;height:100px'>program</a><script>let t='';\
            for (const k of ['pointerdown','mousemove','pointerup','click']) addEventListener(k, e => { t += k[5]+k[7]+e.buttons+(e.isTrusted?'':'!')+' '; document.title = t; })</script>").unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap();
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), None, WS_POPUP | WS_DISABLED, 0, 0, 800, 600, None, None, None, None).unwrap();
            let front = GetForegroundWindow();
            let gpu = Gpu::new().unwrap();
            let mut web = Browser::default().open(hwnd, (800, 600), &Media::Page { root: root.clone(), file: "a.html".into(), props: Props::None }).unwrap();
            let mut c = Config::default();
            web.configure(&c);
            assert!(!web.wants_taps());
            c.wallpaper.clicks = true;
            web.configure(&c);
            assert!(web.wants_taps());
            let run = |web: &mut Web, cursor, taps: &[(bool, (i32, i32))]| {
                web.frame(&gpu, &Frame { time: 0.0, fps: 30, cursor, drift: [0.0; 2], taps, audio: &crate::audio::SILENCE }).unwrap();
                for _ in 0..30 {
                    let mut m = MSG::default();
                    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&m);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            let read = |web: &Web| {
                let (mut title, mut url) = (PWSTR::null(), PWSTR::null());
                web.view.DocumentTitle(&mut title).unwrap();
                web.view.Source(&mut url).unwrap();
                (take_pwstr(title), take_pwstr(url))
            };
            for _ in 0..20 {
                run(&mut web, None, &[]);
                if web.arrived {
                    break;
                }
            }
            assert!(web.arrived, "the page did not load");
            run(&mut web, Some((50, 50)), &[(true, (50, 50))]);
            run(&mut web, Some((80, 60)), &[]);
            run(&mut web, Some((80, 60)), &[(false, (80, 60))]);
            let (title, url) = read(&web);
            println!("{title} at {url}");
            for at in [(350, 50), (350, 250)] {
                run(&mut web, Some(at), &[(true, at), (false, at)]);
                run(&mut web, Some(at), &[]);
                run(&mut web, Some(at), &[]);
                assert_eq!(read(&web).1, url, "a link led away");
            }
            println!("{}", read(&web).0);
            println!("the window in use changed: {}", GetForegroundWindow() != front);
            assert!(!web.pressed && !title.contains('!'));
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
