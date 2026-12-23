//! Videos, with a second player for the ones Windows cannot decode.
//!
//! Windows goes first: it is lighter and already there. When it gives up on a
//! file, mpv takes over as a separate program drawing into the same desktop
//! window. It is fetched once, from mpv's own releases, the first time it is
//! needed.

use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU32, Ordering::Relaxed},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use image::DynamicImage;
use serde_json::{Value, json};
use windows::Win32::{
    Foundation::{HANDLE, HWND},
    System::{JobObjects::*, Threading::*},
};
use windows_core::w;

use super::{Frame, Wallpaper, video::Video};
use crate::{
    cmd::{self, Cmd},
    config::{Config, Fit, local_dir},
    gpu::Gpu,
    library,
};

const VERSION: &str = "0.42.0";
const ZIP: &str = "/mpv-player/mpv/releases/download/v0.42.0/mpv-v0.42.0-x86_64-w64-mingw32-full.zip";
const ZIP_SHA256: &str = "c7d4ff6a67dd33659f71d81efa56335fea2213c7522fd67235f3abf0d9ea1dbd";

fn exe() -> PathBuf {
    local_dir().join(format!("mpv-{VERSION}")).join("mpv.exe")
}

/// The path of mpv, downloading it first if need be.
pub fn get() -> Result<PathBuf> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap();
    let exe = exe();
    if exe.exists() {
        return Ok(exe);
    }
    log::info!("fetching mpv {VERSION}");
    let home = exe.parent().unwrap();
    let new = home.with_extension("new");
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new)?;
    let result = unpack(&new).and_then(|()| Ok(std::fs::rename(&new, home)?));
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&new);
    }
    result.context("the extra video player could not be installed")?;
    Ok(exe)
}

fn unpack(to: &Path) -> Result<()> {
    let zip = to.join("mpv.zip");
    let mut f = File::create(&zip)?;
    let hash = library::get(library::GITHUB, ZIP, |chunk| Ok(f.write_all(chunk)?))?;
    drop(f);
    ensure!(hash == ZIP_SHA256, "the download was damaged");
    // Part of Windows since 10; by full path, so nothing else can pose as it.
    let tar = PathBuf::from(std::env::var_os("SystemRoot").context("no SystemRoot")?).join(r"System32\tar.exe");
    let done = quiet(&tar).arg("-xf").arg(&zip).arg("-C").arg(to).status()?;
    ensure!(done.success() && to.join("mpv.exe").exists(), "the archive could not be unpacked");
    Ok(std::fs::remove_file(zip)?)
}

fn quiet(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c
}

/// A picture from the video, for the library.
pub fn still(video: &Path) -> Result<DynamicImage> {
    let out = local_dir().join("thumbs").join(format!("still-{}", std::process::id()));
    let mut made = quiet(&get()?)
        .args(["--no-config", "--no-audio", "--load-scripts=no", "--ytdl=no", "--hwdec=no"])
        .args(["--start=10%", "--frames=1", "--vf=scale=960:-2", "--vo=image", "--vo-image-format=jpg"])
        .arg(format!("--vo-image-outdir={}", out.display()))
        .arg("--")
        .arg(video)
        .spawn()?;
    let mut waited = 0;
    while made.try_wait()?.is_none() {
        if waited == 200 {
            let _ = made.kill();
        }
        waited += 1;
        std::thread::sleep(Duration::from_millis(100));
    }
    let picture = image::open(out.join("00000001.jpg")).context("mpv made no picture");
    let _ = std::fs::remove_dir_all(&out);
    picture
}

/// Programs in this job end when RustPaper does, however it ends.
fn tie(child: &Child) -> Result<()> {
    static JOB: OnceLock<usize> = OnceLock::new();
    unsafe {
        let job = match JOB.get() {
            Some(j) => *j,
            None => {
                let job = CreateJobObjectW(None, w!(""))?;
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let size = size_of_val(&info) as u32;
                SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as _, size)?;
                *JOB.get_or_init(|| job.0 as usize)
            }
        };
        Ok(AssignProcessToJobObject(HANDLE(job as _), HANDLE(child.as_raw_handle()))?)
    }
}

struct Mpv {
    child: Child,
    orders: Sender<Value>,
    fps: u32,
}

impl Mpv {
    fn start(exe: &Path, hwnd: HWND, path: &Path, fit: Fit, paused: bool, volume: u32) -> Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let pipe = format!(r"\\.\pipe\rustpaper-{}-{}", std::process::id(), COUNT.fetch_add(1, Relaxed));
        let yes = |b| if b { "yes" } else { "no" };
        let mut child = quiet(exe)
            .args(["--no-config", "--load-scripts=no", "--ytdl=no", "--autoload-files=no", "--no-osc", "--osd-level=0"])
            .args(["--input-default-bindings=no", "--input-vo-keyboard=no", "--input-cursor=no"])
            // Neither keep the PC awake nor show up in the media controls.
            .args(["--stop-screensaver=no", "--media-controls=no"])
            .args(["--profile=fast", "--vo=gpu-next", "--gpu-api=d3d11", "--hwdec=d3d11va", "--loop-file=inf"])
            // The file is on this disk; reading far ahead only costs memory.
            .args(["--cache=no", "--demuxer-max-bytes=16MiB", "--demuxer-max-back-bytes=0"])
            .arg(format!("--wid={}", hwnd.0 as usize))
            .arg(format!("--input-ipc-server={pipe}"))
            .arg(format!("--panscan={}", if fit == Fit::Cover { 1 } else { 0 }))
            .arg(format!("--keepaspect={}", yes(fit != Fit::Stretch)))
            .arg(format!("--pause={}", yes(paused)))
            .arg(format!("--volume={volume}"))
            .arg(format!("--aid={}", if volume > 0 { "auto" } else { "no" }))
            .arg("--")
            .arg(path)
            .spawn()
            .context("mpv did not start")?;
        if let Err(e) = tie(&child) {
            let _ = child.kill();
            return Err(e);
        }
        let (orders, inbox) = channel();
        std::thread::spawn(move || deliver(&pipe, inbox));
        Ok(Self { child, orders, fps: 0 })
    }

    fn set(&self, property: &str, value: impl Into<Value>) {
        let _ = self.orders.send(json!({ "command": ["set_property", property, value.into()] }));
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Pass orders to mpv in turn. Its pipe takes a moment to appear.
fn deliver(pipe: &str, inbox: Receiver<Value>) {
    for order in inbox {
        let sent = (0..100).find_map(|_| {
            let open = File::options().read(true).write(true).open(pipe).ok();
            if open.is_none() {
                std::thread::sleep(Duration::from_millis(100));
            }
            open
        });
        let Some(mut f) = sent else { return };
        if writeln!(f, "{order}").is_err() {
            continue;
        }
        // Wait for the answer; events may come first.
        for line in BufReader::new(f).lines().map_while(Result::ok) {
            if let Some(e) = serde_json::from_str::<Value>(&line).ok().and_then(|v| v.get("error").cloned()) {
                if e != "success" {
                    log::warn!("mpv: {order}: {e}");
                }
                break;
            }
        }
    }
}

enum Player {
    Windows(Video),
    Fetching(Receiver<Result<PathBuf>>),
    Mpv(Mpv),
}

pub struct Clip {
    player: Player,
    hwnd: HWND,
    path: PathBuf,
    fit: Fit,
    paused: bool,
    volume: u32,
}

impl Clip {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), path: &Path, fit: Fit) -> Result<Self> {
        let forced = std::env::var_os("RUSTPAPER_MPV").is_some();
        let player = if forced { fetch() } else { Player::Windows(Video::new(gpu, hwnd, size, path, fit)?) };
        Ok(Self { player, hwnd, path: path.into(), fit, paused: false, volume: 0 })
    }
}

fn fetch() -> Player {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(get());
        cmd::send(Cmd::Report);
    });
    Player::Fetching(rx)
}

impl Wallpaper for Clip {
    fn frame(&mut self, gpu: &Gpu, frame: &Frame) -> Result<()> {
        match &mut self.player {
            Player::Windows(v) => {
                if let Err(e) = v.frame(gpu, frame) {
                    if gpu.lost() {
                        return Err(e);
                    }
                    log::info!("{}: {e:#}; trying mpv", self.path.display());
                    self.player = fetch();
                }
            }
            Player::Fetching(rx) => match rx.try_recv() {
                Ok(exe) => {
                    let m = Mpv::start(&exe?, self.hwnd, &self.path, self.fit, self.paused, self.volume)?;
                    self.player = Player::Mpv(m);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => bail!("the extra video player could not be installed"),
            },
            Player::Mpv(m) => {
                if m.child.try_wait()?.is_some() {
                    bail!("the video is damaged or of an unknown kind");
                }
                if m.fps != frame.fps {
                    m.fps = frame.fps;
                    m.set("vf", format!("fps={}", frame.fps));
                }
            }
        }
        Ok(())
    }

    fn set_paused(&mut self, paused: bool, hidden: bool) {
        self.paused = paused;
        match &mut self.player {
            Player::Windows(v) => v.set_paused(paused, hidden),
            Player::Mpv(m) => m.set("pause", paused),
            Player::Fetching(_) => {}
        }
    }

    fn configure(&mut self, config: &Config) {
        let volume = config.wallpaper.volume.min(100);
        match &mut self.player {
            Player::Windows(v) => v.configure(config),
            Player::Mpv(m) if volume != self.volume => {
                m.set("volume", volume);
                m.set("aid", if volume > 0 { "auto" } else { "no" });
            }
            _ => {}
        }
        self.volume = volume;
    }

    fn rest(&mut self) {
        match &mut self.player {
            Player::Windows(v) => v.rest(),
            // Closed for good; the next frame starts it again.
            Player::Mpv(_) => self.player = fetch(),
            Player::Fetching(_) => {}
        }
    }

    fn note(&self) -> Option<&'static str> {
        (matches!(self.player, Player::Fetching(_)) && !exe().exists()).then_some("Getting the mpv player for this video")
    }
}
