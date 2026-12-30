//! Widgets that others made: a small web page in a folder, with a file that
//! says what it wants. A page may read its own folder, and only the sites and
//! facts its file names and the user agreed to. It cannot start programs, see
//! files or other windows, or take keys and clicks.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::Win32::{
    Foundation::*,
    Graphics::{DirectComposition::*, Dxgi::IDXGIDevice},
    System::{Com::*, Threading::GetCurrentThreadId},
    UI::{Shell::SHCreateMemStream, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, Interface, PWSTR, w};

use crate::{
    config::{self, Plugin},
    geom::{Rect, visible_fraction},
    icons, media, paint,
    platform::{self, Monitor, desktop::Desktop},
    render::web,
    sensors, widgets,
};

/// How the app wheel names their actions: this, the plugin, `/`, the action.
pub const MARK: &str = "plugin:";
const FILE: &str = "plugin.json";
const MOST: usize = 50;
const LARGEST: u64 = 32 << 20;
const FACTS: [&str; 2] = ["music", "pc"];

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Action {
    id: String,
    name: String,
    /// A website. Without one the page is told.
    open: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct About {
    name: String,
    author: String,
    about: String,
    page: String,
    width: u32,
    height: u32,
    wants: Vec<String>,
    sites: Vec<String>,
    actions: Vec<Action>,
}

/// Its folder, and what its file says or what is wrong with it.
type Found = (String, Result<About, String>);

static CONFIG: Mutex<Option<config::Plugins>> = Mutex::new(None);
static FOUND: Mutex<Option<(Instant, Vec<Found>)>> = Mutex::new(None);
static THREAD: AtomicU32 = AtomicU32::new(0);
static PLAN: LazyLock<Mutex<Plan>> = LazyLock::new(Default::default);
/// Actions for pages.
static ASKED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

#[derive(Clone, Default, PartialEq)]
struct Plan {
    desktop: Option<Desktop>,
    game: bool,
    spots: Vec<Spot>,
}

#[derive(Clone, PartialEq, Debug)]
struct Spot {
    id: String,
    about: About,
    at: Rect,
    scale: f32,
    seen: bool,
}

pub fn dir() -> PathBuf {
    config::Config::path().with_file_name("plugins")
}

/// Folders become part of an address.
fn plain(id: &str) -> bool {
    (1..=40).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !id.starts_with('-') && !id.ends_with('-')
}

/// `https://name.example`, without anything after it, so that it can stand in
/// the page's rules.
fn site(s: &str) -> bool {
    s.strip_prefix("https://").is_some_and(|h| {
        h.len() <= 100 && h.contains('.') && h.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    })
}

fn read(dir: &Path) -> Result<About> {
    let file = dir.join(FILE);
    ensure!(file.metadata().context("it has no plugin.json")?.len() < 64 << 10, "its plugin.json is too large");
    let text = std::fs::read_to_string(file)?;
    let mut a: About = serde_json::from_str(text.trim_start_matches('\u{feff}')).context("its plugin.json cannot be read")?;
    let tidy = |s: &str, n: usize| s.chars().filter(|c| !c.is_control() && !matches!(*c as u32, 0x202a..=0x202e | 0x2066..=0x2069)).take(n).collect::<String>().trim().to_string();
    (a.name, a.author, a.about) = (tidy(&a.name, 40), tidy(&a.author, 40), tidy(&a.about, 160));
    ensure!(!a.name.is_empty(), "it has no name");
    ensure!(a.page.is_empty() || inside(dir, &a.page).is_some(), "its page is not there");
    ensure!(!a.page.is_empty() || !a.actions.is_empty(), "it has neither a page nor actions");
    if let Some(w) = a.wants.iter().find(|w| !FACTS.contains(&w.as_str())) {
        anyhow::bail!("it wants {}, which this version does not have", tidy(w, 20));
    }
    if let Some(s) = a.sites.iter().find(|s| !site(s)) {
        anyhow::bail!("{} is not a site it can ask for", tidy(s, 60));
    }
    ensure!(a.sites.len() <= 8 && a.actions.len() <= 12, "it wants too much");
    (a.width, a.height) = (a.width.clamp(40, 1600), a.height.clamp(20, 1200));
    a.actions.iter_mut().for_each(|x| x.name = tidy(&x.name, 40));
    a.actions.retain(|x| plain(&x.id) && !x.name.is_empty() && (x.open.is_empty() || x.open.starts_with("https://") && !x.open.contains(['"', ' '])));
    Ok(a)
}

/// A file of a plugin, never one outside its folder, also not by a link.
fn inside(dir: &Path, name: &str) -> Option<PathBuf> {
    let rel = Path::new(name);
    let good = !name.is_empty() && !name.contains(':') && rel.components().all(|c| matches!(c, Component::Normal(_)));
    let (dir, file) = (dir.canonicalize().ok()?, dir.join(rel).canonicalize().ok().filter(|_| good)?);
    (file.starts_with(dir) && file.is_file()).then_some(file)
}

fn scan(dir: &Path) -> Vec<Found> {
    let mut all: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|d| d.path().is_dir()).take(MOST).map(|d| {
        let id = d.file_name().to_string_lossy().into_owned();
        let about = if plain(&id) { read(&d.path()).map_err(|e| format!("{e:#}")) } else { Err("its folder may only have small letters, digits and dashes in its name".into()) };
        (id, about)
    }).collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// All there are, as of a moment ago.
fn found() -> Vec<Found> {
    let mut f = FOUND.lock().unwrap();
    if f.as_ref().is_none_or(|f| f.0.elapsed() > Duration::from_secs(3)) {
        *f = Some((Instant::now(), scan(&dir())));
    }
    f.as_ref().map(|f| f.1.clone()).unwrap_or_default()
}

/// Everything it asks for, to agree to.
fn asks(a: &About) -> Vec<String> {
    let mut all: Vec<_> = a.wants.iter().chain(&a.sites).cloned().collect();
    all.sort();
    all.dedup();
    all
}

/// On, and it wants nothing the user did not agree to. A new version that
/// wants more waits.
fn allowed(p: &Plugin, a: &About) -> bool {
    p.on && asks(a).iter().all(|w| p.allows.contains(w))
}

pub fn configure(c: &config::Plugins) {
    *CONFIG.lock().unwrap() = Some(c.clone());
}

fn settings() -> config::Plugins {
    CONFIG.lock().unwrap().clone().unwrap_or_default()
}

/// Those that run now.
fn running() -> Vec<(String, Plugin, About)> {
    let c = settings();
    if !c.apps.values().any(|p| p.on) {
        return Vec::new();
    }
    found().into_iter().filter_map(|(id, a)| {
        let (p, a) = (c.apps.get(&id)?.clone(), a.ok()?);
        allowed(&p, &a).then_some((id, p, a))
    }).collect()
}

/// For the settings.
pub fn list() -> Value {
    let c = settings();
    found().into_iter().map(|(id, a)| match a {
        Ok(a) => json!({
            "id": id, "name": a.name, "author": a.author, "about": a.about, "page": !a.page.is_empty(), "wants": a.wants, "sites": a.sites, "asks": asks(&a),
            "actions": a.actions.iter().map(|x| &x.name).collect::<Vec<_>>(), "waits": c.apps.get(&id).is_some_and(|p| p.on && !allowed(p, &a)),
        }),
        Err(e) => json!({ "id": id, "error": e }),
    }).collect()
}

/// Their actions, the way the app wheel names them.
pub fn actions() -> Vec<(String, String)> {
    let all = running();
    all.iter().flat_map(|(id, _, a)| a.actions.iter().map(move |x| (format!("{MARK}{id}/{}", x.id), x.name.clone()))).collect()
}

pub fn act(id: &str) {
    let Some((plugin, action)) = id.trim_start_matches(MARK).split_once('/') else { return };
    let Some(x) = running().into_iter().find(|r| r.0 == plugin).and_then(|r| r.2.actions.into_iter().find(|x| x.id == action)) else { return };
    if !x.open.is_empty() {
        return icons::start(&x.open, "", w!("open"));
    }
    ASKED.lock().unwrap().push((plugin.into(), action.into()));
    poke();
}

/// A small one to look at and change.
pub fn example() -> Result<()> {
    let dir = (1..100).map(|n| dir().join(if n == 1 { "my-widget".to_string() } else { format!("my-widget-{n}") })).find(|d| !d.exists()).context("there are too many")?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(FILE), include_str!("../assets/plugin/plugin.json"))?;
    std::fs::write(dir.join("index.html"), include_str!("../assets/plugin/index.html"))?;
    *FOUND.lock().unwrap() = None;
    Ok(())
}

fn poke() {
    let thread = THREAD.load(SeqCst);
    if thread != 0 {
        let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// From the engine, along with [`widgets::look`].
pub fn look(desktop: Option<Desktop>, monitors: &[Monitor], covers: &[Rect], away: bool, game: bool) {
    let mut plan = Plan { desktop, game, spots: Vec::new() };
    for (id, p, about) in running().into_iter().filter(|r| !r.2.page.is_empty()) {
        let named = monitors.iter().find(|m| m.id == p.at.monitor);
        let Some(m) = named.or_else(|| monitors.iter().find(|m| m.primary)).or(monitors.first()).map(|m| m.rect) else { continue };
        let scale = widgets::dpi(m) * p.at.size.clamp(40, 300) as f32 / 100.0;
        let (w, h) = ((about.width as f32 * scale) as i32, (about.height as f32 * scale) as i32);
        let place = |from: i32, to: i32, part: u32, long: i32| (from + (to - from) * part.min(100) as i32 / 100 - long / 2).min(to - long).max(from);
        let (x, y) = (place(m.l, m.r, p.at.x, w), place(m.t, m.b, p.at.y, h));
        let at = Rect::new(x, y, x + w, y + h);
        let seen = !away && !game && visible_fraction(at, covers) > 0.01;
        plan.spots.push(Spot { id, about, at, scale, seen });
    }
    let mut now = PLAN.lock().unwrap();
    if platform::moving() {
        for s in &mut plan.spots {
            s.seen &= now.spots.iter().any(|o| o.id == s.id && o.seen);
        }
    }
    if *now == plan || plan.spots.is_empty() && now.spots.is_empty() {
        return;
    }
    *now = plan;
    drop(now);
    static START: Once = Once::new();
    START.call_once(|| platform::keep("plugins", run, || THREAD.store(0, SeqCst)));
    poke();
}

struct Page {
    spot: Spot,
    hwnd: HWND,
    control: ICoreWebView2Controller,
    view: ICoreWebView2,
    _target: IDCompositionTarget,
    crashed: Rc<RefCell<bool>>,
    on: bool,
    told: HashMap<&'static str, String>,
}

impl Drop for Page {
    fn drop(&mut self) {
        unsafe {
            let _ = self.control.Close();
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn kind(file: &Path) -> &'static str {
    match file.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        _ => "application/octet-stream",
    }
}

fn host(id: &str) -> String {
    format!("https://{id}.plugin.rustpaper")
}

/// What the browser lets the page do.
fn rules(a: &About) -> String {
    let sites = a.sites.join(" ");
    format!(
        "default-src 'self' 'unsafe-inline' data: blob:; connect-src 'self' {sites}; img-src 'self' data: blob: {sites}; frame-src 'none'; worker-src 'self' blob:; object-src 'none'; form-action 'none'; base-uri 'self'"
    )
}

/// The file an address of a plugin means.
fn asked(dir: &Path, host: &str, url: &str) -> Option<PathBuf> {
    let path = url.strip_prefix(host)?.strip_prefix('/')?.split(['?', '#']).next()?;
    let mut bytes = Vec::new();
    let mut rest = path.bytes();
    while let Some(b) = rest.next() {
        bytes.push(if b == b'%' {
            let hex = [rest.next()?, rest.next()?];
            u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
        } else {
            b
        });
    }
    inside(dir, &String::from_utf8(bytes).ok()?)
}

const SCRIPT: &str = "(() => {
  const all = { music: [], pc: [], action: [] }, last = {};
  for (const k of ['RTCPeerConnection', 'webkitRTCPeerConnection', 'RTCDataChannel']) delete window[k];
  const hear = chrome.webview;
  hear.addEventListener('message', e => { for (const [k, v] of Object.entries(e.data)) { if (k !== 'action') last[k] = v; for (const f of all[k] || []) f(v); } });
  Object.defineProperty(window, 'rustpaper', { value: Object.freeze({ on(kind, f) { if (!all[kind]) throw new Error('rustpaper.on: music, pc or action'); all[kind].push(f); if (kind in last) f(last[kind]); } }) });
})();";

impl Page {
    fn new(env: &ICoreWebView2Environment, dcomp: &IDCompositionDevice, desktop: &Desktop, spot: Spot) -> Result<Self> {
        let hwnd = desktop.create_widget(spot.at)?;
        let made = Self::open(env, dcomp, hwnd, spot);
        if made.is_err() {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        made
    }

    fn open(env: &ICoreWebView2Environment, dcomp: &IDCompositionDevice, hwnd: HWND, spot: Spot) -> Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        let env3: ICoreWebView2Environment3 = env.cast()?;
        CreateCoreWebView2CompositionControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe { env3.CreateCoreWebView2CompositionController(hwnd, &handler).map_err(webview2_com::Error::WindowsError) }),
            Box::new(move |result, c| {
                result?;
                let _ = tx.send(c);
                Ok(())
            }),
        )
        .map_err(|e| anyhow!("WebView2 could not open a page: {e:?}"))?;
        let whole = rx.recv()?.context("WebView2 returned nothing")?;
        let control: ICoreWebView2Controller = whole.cast()?;
        unsafe {
            let (target, visual) = (dcomp.CreateTargetForHwnd(hwnd, true)?, dcomp.CreateVisual()?);
            target.SetRoot(&visual)?;
            whole.SetRootVisualTarget(&visual)?;
            let view = control.CoreWebView2()?;
            let page = Self { spot, hwnd, control, view, _target: target, crashed: Rc::default(), on: false, told: HashMap::new() };
            let (c, view) = (&page.control, &page.view);
            c.cast::<ICoreWebView2Controller2>()?.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 0, R: 0, G: 0, B: 0 })?;
            page.place()?;
            web::lock_down(view)?;
            page.fence(env)?;
            let done = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|r, _| r));
            view.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(SCRIPT), &done)?;
            let (crashed, mut token) = (page.crashed.clone(), 0);
            view.add_ProcessFailed(&ProcessFailedEventHandler::create(Box::new(move |_, _| {
                *crashed.borrow_mut() = true;
                poke();
                Ok(())
            })), &mut token)?;
            view.Navigate(&HSTRING::from(format!("{}/{}", host(&page.spot.id), page.spot.about.page.replace('\\', "/"))))?;
            c.SetIsVisible(true)?;
            dcomp.Commit()?;
            Ok(page)
        }
    }

    fn place(&self) -> Result<()> {
        let at = self.spot.at;
        unsafe {
            let c: ICoreWebView2Controller3 = self.control.cast()?;
            c.SetShouldDetectMonitorScaleChanges(false)?;
            c.SetRasterizationScale(self.spot.scale as f64)?;
            c.SetBounds(RECT { left: 0, top: 0, right: at.w(), bottom: at.h() })?;
        }
        Ok(())
    }

    /// Its own files come from here, with rules the browser holds it to. All
    /// other addresses but the agreed ones are answered with nothing.
    fn fence(&self, env: &ICoreWebView2Environment) -> Result<()> {
        let (home, folder, rules) = (host(&self.spot.id), dir().join(&self.spot.id), rules(&self.spot.about));
        let (view, env, mut token) = (&self.view, env.clone(), 0);
        let sites: Vec<String> = self.spot.about.sites.iter().map(|s| format!("{s}/")).collect();
        unsafe {
            view.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
            let here = home.clone();
            view.add_WebResourceRequested(&WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut url = PWSTR::null();
                args.Request()?.Uri(&mut url)?;
                let url = take_pwstr(url);
                if sites.iter().any(|s| url.starts_with(s)) || url.starts_with("data:") || url.starts_with("blob:") {
                    return Ok(());
                }
                let file = asked(&folder, &here, &url).filter(|f| f.metadata().is_ok_and(|m| m.len() <= LARGEST));
                let body = file.as_ref().and_then(|f| std::fs::read(f).ok());
                let (code, why, kind) = match (&body, &file) {
                    (Some(_), Some(f)) => (200, w!("OK"), kind(f)),
                    _ => (403, w!("Not allowed"), "text/plain"),
                };
                let head = format!("Content-Type: {kind}\r\nContent-Security-Policy: {rules}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff");
                let stream = SHCreateMemStream(Some(&body.unwrap_or_default()));
                args.SetResponse(&env.CreateWebResourceResponse(stream.as_ref(), code, why, &HSTRING::from(head))?)
            })), &mut token)?;
            view.add_NavigationStarting(&NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(a) = args else { return Ok(()) };
                let mut to = PWSTR::null();
                a.Uri(&mut to)?;
                if !take_pwstr(to).starts_with(&format!("{home}/")) {
                    a.SetCancel(true)?;
                }
                Ok(())
            })), &mut token)?;
            if let Ok(v) = view.cast::<ICoreWebView2_4>() {
                v.add_DownloadStarting(&DownloadStartingEventHandler::create(Box::new(|_, args| args.map_or(Ok(()), |a| a.SetCancel(true)))), &mut token)?;
            }
            if let Ok(v) = view.cast::<ICoreWebView2_18>() {
                v.add_LaunchingExternalUriScheme(&LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| args.map_or(Ok(()), |a| a.SetCancel(true)))), &mut token)?;
            }
        }
        Ok(())
    }

    /// Nothing is drawn or counted while nobody sees it.
    fn show(&mut self, on: bool) {
        if std::mem::replace(&mut self.on, on) == on {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, if on { SW_SHOWNA } else { SW_HIDE });
            let _ = self.control.SetIsVisible(on);
            if let Ok(v) = self.view.cast::<ICoreWebView2_3>() {
                let _ = if on { v.Resume() } else { v.TrySuspend(&TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())))) };
            }
        }
    }

    fn tell(&mut self, what: &'static str, v: &Value) {
        let text = json!({ what: v }).to_string();
        if what == "action" || self.told.get(what) != Some(&text) {
            let _ = unsafe { self.view.PostWebMessageAsJson(&HSTRING::from(&text)) };
            self.told.insert(what, text);
        }
    }
}

fn music() -> Value {
    media::now().map_or(Value::Null, |t| json!({ "title": t.title, "artist": t.artist, "playing": t.playing, "position": t.at().round(), "length": t.length.round() }))
}

fn pc() -> Option<Value> {
    let r = sensors::now()?;
    Some(json!({ "cpu": r.cpu.round(), "gpu": r.gpu.map(f32::round), "heat": r.heat.map(f32::round), "memory": r.memory, "video": r.video, "down": r.down.round(), "up": r.up.round() }))
}

fn run() -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    THREAD.store(unsafe { GetCurrentThreadId() }, SeqCst);
    let mut tools: Option<(ICoreWebView2Environment, IDCompositionDevice)> = None;
    let mut all: Vec<Page> = Vec::new();
    // One that breaks is tried again later, not at once.
    let mut broken: HashMap<String, Instant> = HashMap::new();
    loop {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let plan = PLAN.lock().unwrap().clone();
        let desktop = plan.desktop.filter(Desktop::alive);
        all.retain(|p| {
            let dead = *p.crashed.borrow();
            if dead {
                broken.insert(p.spot.id.clone(), Instant::now());
            }
            // Another version of it starts anew.
            !dead && desktop.is_some() && unsafe { IsWindow(Some(p.hwnd)) }.as_bool() && plan.spots.iter().any(|s| s.id == p.spot.id && s.about == p.spot.about)
        });
        for spot in &plan.spots {
            let Some(desktop) = &desktop else { break };
            if !all.iter().any(|p| p.spot.id == spot.id) {
                if !spot.seen || broken.get(&spot.id).is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
                    continue;
                }
                if tools.is_none() {
                    let dcomp = unsafe { DCompositionCreateDevice(&paint::device()?.cast::<IDXGIDevice>()?)? };
                    tools = Some((web::environment("plugins")?, dcomp));
                }
                let Some((env, dcomp)) = &tools else { continue };
                match Page::new(env, dcomp, desktop, spot.clone()) {
                    Ok(p) => all.push(p),
                    Err(e) => {
                        log::warn!("plugin {}: {e:#}", spot.id);
                        broken.insert(spot.id.clone(), Instant::now());
                        // The browser may have ended.
                        if all.is_empty() {
                            tools = None;
                        }
                        continue;
                    }
                }
            }
            let Some(p) = all.iter_mut().find(|p| p.spot.id == spot.id) else { continue };
            if (p.spot.at, p.spot.scale) != (spot.at, spot.scale) {
                p.spot = spot.clone();
                desktop.move_widget(p.hwnd, spot.at)?;
                p.place()?;
            }
            if !desktop.holds(p.hwnd) {
                desktop.raise_widget(p.hwnd)?;
            }
            p.show(spot.seen);
        }
        if plan.spots.is_empty() {
            all.clear();
            tools = None;
        }
        let wants = |what: &str| all.iter().any(|p| p.on && p.spot.about.wants.iter().any(|w| w == what));
        let (hears, reads) = (wants("music"), wants("pc"));
        media::watch(media::PLUGINS, hears);
        let (song, load) = (hears.then(music), if reads { pc() } else { None });
        for p in all.iter_mut().filter(|p| p.on) {
            let has = |p: &Page, w: &str| p.spot.about.wants.iter().any(|x| x == w);
            if let Some(v) = song.as_ref().filter(|_| has(p, "music")) {
                p.tell("music", v);
            }
            if let Some(v) = load.as_ref().filter(|_| has(p, "pc")) {
                p.tell("pc", v);
            }
        }
        for (id, action) in std::mem::take(&mut *ASKED.lock().unwrap()) {
            if let Some(p) = all.iter_mut().find(|p| p.spot.id == id) {
                p.tell("action", &action.into());
            }
        }
        platform::rest(if hears || reads { 1000 } else { u32::MAX });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_agreed_to() {
        let d = std::env::temp_dir().join(format!("rp-plugins-{}", std::process::id()));
        let put = |id: &str, text: &str| {
            std::fs::create_dir_all(d.join(id)).unwrap();
            std::fs::write(d.join(id).join(FILE), text).unwrap();
            std::fs::write(d.join(id).join("a b.html"), "x").unwrap();
        };
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("secret.txt"), "x").unwrap();
        put("good", r#"{"name":"Good","page":"a b.html","wants":["pc"],"sites":["https://api.example.com"],"actions":[{"id":"a","name":"A"},{"id":"b","name":"B","open":"file:///c:/x"}],"width":9999}"#);
        put("Bad Name", r#"{"name":"x","page":"a b.html"}"#);
        put("out", r#"{"name":"x","page":"../secret.txt"}"#);
        put("site", r#"{"name":"x","page":"a b.html","sites":["https://a.com; script-src *"]}"#);
        put("wants", r#"{"name":"x","page":"a b.html","wants":["files"]}"#);
        put("none", r#"{"name":"x"}"#);
        let all = scan(&d);
        assert_eq!(all.iter().filter(|a| a.1.is_ok()).map(|a| a.0.as_str()).collect::<Vec<_>>(), ["good"], "{all:?}");
        let good = all.into_iter().find(|a| a.0 == "good").unwrap().1.unwrap();
        assert_eq!((good.width, good.actions.len()), (1600, 1), "an action cannot open a file");
        let mut p = Plugin { on: true, ..Default::default() };
        assert!(!allowed(&p, &good));
        p.allows = asks(&good);
        assert!(allowed(&p, &good));
        assert!(!allowed(&p, &About { sites: vec!["https://api.example.com".into(), "https://more.example.com".into()], ..good.clone() }), "a new one that wants more waits");
        let r = rules(&good);
        assert!(r.contains("connect-src 'self' https://api.example.com;") && r.contains("frame-src 'none'"));

        let (dir, h) = (d.join("good"), host("good"));
        let get = |u: &str| asked(&dir, &h, &format!("{h}{u}")).is_some();
        assert!(get("/a%20b.html?x=1") && get("/plugin.json"));
        for bad in ["/../secret.txt", "/%2e%2e/secret.txt", "/..%5csecret.txt", "/c:/windows/win.ini", "/%5c%5cserver%5cx", "/", "/%zz", ".evil.com/plugin.json"] {
            assert!(!get(bad), "{bad}");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_example_is_sound() {
        let a: About = serde_json::from_str(include_str!("../assets/plugin/plugin.json")).unwrap();
        assert!(a.wants.iter().all(|w| FACTS.contains(&w.as_str())) && a.actions.iter().all(|x| plain(&x.id)));
    }

    /// Two real pages in a window far outside of all screens: the example, and
    /// one that tries what it may not. A picture goes into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn pages_stay_inside() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        assert!(std::env::var_os("RUSTPAPER_HOME").is_some());
        let _ = std::fs::remove_dir_all(dir());
        example().unwrap();
        let bad = dir().join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(dir().join("secret.txt"), "x").unwrap();
        std::fs::write(bad.join(FILE), r#"{"name":"Bad","page":"index.html","wants":["pc"]}"#).unwrap();
        std::fs::write(bad.join("own.txt"), "own").unwrap();
        std::fs::write(bad.join("index.html"), r#"<title>?</title><script>
            const no = p => Promise.race([p, new Promise((_, n) => setTimeout(n, 3000))]).then(r => r.ok === false ? 'no' : 'YES', () => 'no');
            const ws = new Promise((y, n) => { try { const w = new WebSocket('wss://example.com'); w.onopen = y; w.onerror = n; } catch { n(); } });
            const img = new Promise((y, n) => { const i = new Image(); i.onload = y; i.onerror = n; i.src = 'https://www.google.com/favicon.ico'; });
            let pc = 'no'; rustpaper.on('pc', v => pc = v.cpu);
            (async () => {
              const own = await (await fetch('own.txt')).text();
              const all = [own, await no(fetch('https://example.com/', { mode: 'no-cors' })), await no(ws), await no(img), await no(fetch('../secret.txt')), await no(fetch('%2e%2e/secret.txt')), typeof RTCPeerConnection, typeof rustpaper.on, window.open('https://example.com') ? 'YES' : 'no'];
              document.title = 'done ' + all.join(' ') + ' ' + pc;
              location.href = 'https://example.com/';
            })();
        </script>"#).unwrap();
        let env = web::environment("plugins").unwrap();
        let dcomp: IDCompositionDevice = unsafe { DCompositionCreateDevice(&paint::device().unwrap().cast::<IDXGIDevice>().unwrap()).unwrap() };
        let open = |id: &str| {
            let about = read(&dir().join(id)).unwrap();
            let at = Rect::new(-9000, -9000, -9000 + about.width as i32 * 2, -9000 + about.height as i32 * 2);
            let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, at.l, at.t, at.w(), at.h(), None, None, None, None).unwrap() };
            let mut p = Page::open(&env, &dcomp, hwnd, Spot { id: id.into(), about, at, scale: 2.0, seen: true }).unwrap();
            p.show(true);
            p
        };
        let (mut good, mut bad) = (open("my-widget"), open("bad"));
        let title = |p: &Page| {
            let mut t = PWSTR::null();
            unsafe { p.view.DocumentTitle(&mut t).unwrap() };
            take_pwstr(t)
        };
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(12) && !(title(&bad).starts_with("done") && began.elapsed() > Duration::from_secs(4)) {
            good.tell("music", &json!({ "title": "Weightless", "artist": "Marconi Union" }));
            bad.tell("pc", &json!({ "cpu": 7 }));
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(300));
        println!("{}", title(&bad));
        assert_eq!(title(&bad), "done own no no no no no undefined function no 7", "and it is still the same page");
        let stream = unsafe { SHCreateMemStream(None) }.unwrap();
        let to = stream.clone();
        let view = good.view.clone();
        CapturePreviewCompletedHandler::wait_for_async_operation(
            Box::new(move |h| unsafe { view.CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &to, &h).map_err(webview2_com::Error::WindowsError) }),
            Box::new(|r| r),
        )
        .unwrap();
        let mut png = vec![0u8; 4 << 20];
        let mut n = 0;
        unsafe {
            stream.Seek(0, STREAM_SEEK_SET, None).unwrap();
            let _ = stream.Read(png.as_mut_ptr() as _, png.len() as u32, Some(&mut n));
        }
        let shot = image::load_from_memory(&png[..n as usize]).unwrap().into_rgba8();
        assert_eq!(shot.get_pixel(2, 2)[3], 0, "the wallpaper shows through");
        let mut over = image::RgbaImage::from_pixel(shot.width(), shot.height(), image::Rgba([60, 90, 120, 255]));
        image::imageops::overlay(&mut over, &shot, 0, 0);
        over.save(PathBuf::from(std::env::var("RP_SHOTS").unwrap()).join("plugin.png")).unwrap();
        drop((good, bad));
        let _ = std::fs::remove_dir_all(dir());
    }
}
