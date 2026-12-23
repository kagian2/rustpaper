//! Web wallpapers in WebView2 (the Edge engine that ships with Windows).

use std::{cell::Cell, rc::Rc};

use anyhow::{Context, Result, anyhow};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::Win32::Foundation::{HWND, RECT};
use windows_core::{HSTRING, Interface, PWSTR, w};

use super::{Frame, Wallpaper};
use crate::{
    config::{Adjust, Config, local_dir},
    gpu::Gpu,
    source::{Media, Props, lively_values},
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
    pub fn open(&mut self, hwnd: HWND, size: (u32, u32), media: &Media) -> Result<Web> {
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
            crashed: Rc::default(),
            loaded: Rc::default(),
            arrived: false,
            sent_fps: 0,
            cursor: None,
            style: Default::default(),
        };
        let view = &web.view;
        unsafe {
            web.controller.cast::<ICoreWebView2Controller2>()?.SetDefaultBackgroundColor(
                COREWEBVIEW2_COLOR { A: 255, R: 0, G: 0, B: 0 },
            )?;
            web.controller.SetBounds(RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 })?;
            lock_down(view)?;
            let props = match media {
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
            let loaded = web.loaded.clone();
            on_message(view, move |m| {
                if m == "audio" {
                    wants.set(true);
                } else if m == "loaded" {
                    loaded.set(true);
                }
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

            let url = match media {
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
    crashed: Rc<Cell<bool>>,
    /// A page has just arrived and knows nothing yet.
    loaded: Rc<Cell<bool>>,
    arrived: bool,
    sent_fps: u32,
    cursor: Option<(i32, i32)>,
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
        if let Some((x, y)) = f.cursor
            && self.cursor != f.cursor
        {
            // The desktop swallows mouse input, so moves are passed along.
            let mut scale = 1.0;
            unsafe {
                let _ = self.controller.cast::<ICoreWebView2Controller3>()?.RasterizationScale(&mut scale);
                let event = serde_json::json!({
                    "type": "mouseMoved", "x": x as f64 / scale, "y": y as f64 / scale
                });
                let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
                let _ = self.view.CallDevToolsProtocolMethod(
                    w!("Input.dispatchMouseEvent"),
                    &HSTRING::from(event.to_string()),
                    &done,
                );
            }
        }
        self.cursor = f.cursor;
        Ok(())
    }

    fn set_paused(&mut self, paused: bool, hidden: bool) {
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

    fn ready(&self) -> bool {
        self.arrived
    }

    fn configure(&mut self, config: &Config) {
        if let Ok(v) = self.view.cast::<ICoreWebView2_8>() {
            let _ = unsafe { v.SetIsMuted(config.wallpaper.volume == 0) };
        }
    }

    fn wants_audio(&self) -> bool {
        self.wants_audio.get()
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
        }
    }
}
