//! Files to a phone and back: a small page that only this home network can
//! reach, for a few minutes, under an address nobody can guess. The phone
//! finds it with its camera, so it needs no app.

use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use qrcodegen::{QrCode, QrCodeEcc};
use windows::Win32::{
    Foundation::{HWND, VARIANT_TRUE},
    Graphics::Direct2D::{Common::D2D1_COLOR_F, ID2D1Bitmap},
    NetworkManagement::WindowsFirewall::*,
    Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    System::Com::*,
};
use windows_core::BSTR;

use crate::{
    here, index, live, net,
    paint::{Align, Canvas, rect},
    panel::{self, In, Page, Turn},
    platform, toast,
};

/// How long it can be reached after it was last used.
const OPEN: Duration = Duration::from_secs(600);
const RULE: &str = "RustPaper send to phone";

struct Share {
    files: Mutex<Vec<PathBuf>>,
    to: PathBuf,
    address: String,
    token: String,
    used: Mutex<Instant>,
    busy: AtomicU32,
    /// A phone has been there.
    seen: AtomicBool,
}

static NOW: Mutex<Option<Arc<Share>>> = Mutex::new(None);

/// Send what is chosen in the folder in use, or only receive.
pub fn ask() {
    let front = platform::front().0 as isize;
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let front = HWND(front as _);
        send(if here::is_folder(front) { here::at(front).and_then(|v| v.chosen()).unwrap_or_default() } else { Vec::new() });
    });
}

pub fn send(files: Vec<PathBuf>) {
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        match share(files) {
            Ok(s) => panel::open(Code { share: s, picture: None, was: 0 }),
            Err(e) => toast::say(format!("Could not open the way to your phone: {e:#}")),
        }
    });
}

/// Those in folders too.
fn flat(all: Vec<PathBuf>) -> Vec<PathBuf> {
    let (mut out, mut left) = (Vec::new(), all);
    left.reverse();
    while let Some(f) = left.pop() {
        if f.is_dir() {
            let mut inner: Vec<_> = std::fs::read_dir(&f).into_iter().flatten().flatten().map(|e| e.path()).collect();
            inner.sort_by(|a, b| b.cmp(a));
            left.extend(inner);
        } else if f.is_file() {
            out.push(f);
        }
        if out.len() >= 500 {
            break;
        }
    }
    out
}

fn share(files: Vec<PathBuf>) -> Result<Arc<Share>> {
    let files = flat(files);
    let way = net::way().context("this PC is in no network")?;
    let mut now = NOW.lock().unwrap();
    // One that is open goes on, with the new files.
    if let Some(s) = now.as_ref().filter(|s| s.address.contains(&format!("//{}:", way.ip))) {
        *s.files.lock().unwrap() = files;
        *s.used.lock().unwrap() = Instant::now();
        s.seen.store(false, SeqCst);
        return Ok(s.clone());
    }
    let s = serve(files, way.ip, live::downloads()?)?;
    *now = Some(s.clone());
    Ok(s)
}

fn serve(files: Vec<PathBuf>, ip: Ipv4Addr, to: PathBuf) -> Result<Arc<Share>> {
    let mut dice = [0u8; 12];
    unsafe { BCryptGenRandom(None, &mut dice, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
    let token: String = dice.iter().map(|b| format!("{b:02x}")).collect();
    let door = TcpListener::bind((ip, 0))?;
    let port = door.local_addr()?.port();
    door.set_nonblocking(true)?;
    let share = Arc::new(Share {
        files: Mutex::new(files),
        to,
        address: format!("http://{ip}:{port}/{token}/"),
        token,
        used: Mutex::new(Instant::now()),
        busy: AtomicU32::new(0),
        seen: AtomicBool::new(false),
    });
    let s = share.clone();
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if !ip.is_loopback() && crate::admin::on()
            && let Err(e) = gate(Some(port))
        {
            log::warn!("phone: firewall: {e:#}");
        }
        loop {
            match door.accept() {
                Ok((c, from)) if s.busy.load(SeqCst) < 16 && near(from.ip()) => {
                    let s = s.clone();
                    s.busy.fetch_add(1, SeqCst);
                    std::thread::spawn(move || {
                        if let Err(e) = answer(c, &s) {
                            log::debug!("phone: {e:#}");
                        }
                        *s.used.lock().unwrap() = Instant::now();
                        s.busy.fetch_sub(1, SeqCst);
                    });
                }
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(60)),
            }
            let mut now = NOW.lock().unwrap();
            let old = s.busy.load(SeqCst) == 0 && s.used.lock().unwrap().elapsed() > OPEN;
            let other = !now.as_ref().is_some_and(|n| Arc::ptr_eq(n, &s)) && Arc::strong_count(&s) == 1;
            if old || other {
                if old {
                    *now = None;
                }
                break;
            }
        }
        if !ip.is_loopback() && crate::admin::on() {
            let _ = gate(None);
        }
    });
    Ok(share)
}

/// Only people at home.
fn near(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v) if v.is_private() || v.is_loopback() || v.is_link_local())
}

/// Let the home network in through the firewall, at this one place and only
/// while it is needed.
fn gate(port: Option<u16>) -> Result<()> {
    unsafe {
        let all: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        let rules = all.Rules()?;
        let name = BSTR::from(RULE);
        let _ = rules.Remove(&name);
        let Some(port) = port else { return Ok(()) };
        let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        r.SetName(&name)?;
        r.SetDescription(&BSTR::from("Open for a few minutes while files go to or come from a phone"))?;
        r.SetApplicationName(&BSTR::from(std::env::current_exe()?.to_string_lossy().as_ref()))?;
        r.SetProtocol(NET_FW_IP_PROTOCOL_TCP.0)?;
        r.SetLocalPorts(&BSTR::from(port.to_string()))?;
        r.SetRemoteAddresses(&BSTR::from("LocalSubnet"))?;
        r.SetDirection(NET_FW_RULE_DIR_IN)?;
        r.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
        r.SetAction(NET_FW_ACTION_ALLOW)?;
        r.SetEnabled(VARIANT_TRUE)?;
        rules.Add(&r)?;
        Ok(())
    }
}

/// Nothing of it stays after one that crashed.
pub fn tidy() {
    if crate::admin::on() {
        crate::load::spawn(|| {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let _ = gate(None);
        });
    }
}

// ---- What the phone sees

fn plain(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        match (b[i], s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A name that is only a name, whatever was sent.
fn safe(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).take(150).collect();
    let name = name.trim_matches([' ', '.']).to_string();
    let stem = name.split('.').next().unwrap_or_default().trim().to_uppercase();
    let device = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) || stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"));
    if name.is_empty() { "file".into() } else if device { format!("_{name}") } else { name }
}

fn free(dir: &Path, name: &str) -> PathBuf {
    let (stem, end) = name.rsplit_once('.').map_or((name, String::new()), |(a, b)| (a, format!(".{b}")));
    let mut to = dir.join(name);
    let mut n = 2;
    while to.exists() {
        to = dir.join(format!("{stem} ({n}){end}"));
        n += 1;
    }
    to
}

/// From where to where of a file, as the phone asked: `bytes=5-9`.
fn range(asked: &str, len: u64) -> Option<(u64, u64)> {
    let (a, b) = asked.trim().strip_prefix("bytes=")?.split_once('-')?;
    let (from, to) = match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(a), Ok(b)) => (a, b.min(len.checked_sub(1)?)),
        (Ok(a), _) => (a, len.checked_sub(1)?),
        (_, Ok(b)) => (len.saturating_sub(b), len.checked_sub(1)?),
        _ => return None,
    };
    (from <= to && from < len).then_some((from, to))
}

fn say(c: &mut TcpStream, what: &str, more: &str, body: &[u8]) -> Result<()> {
    write!(c, "HTTP/1.1 {what}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n{more}\r\n", body.len())?;
    Ok(c.write_all(body)?)
}

fn answer(c: TcpStream, s: &Share) -> Result<()> {
    c.set_nonblocking(false)?;
    c.set_read_timeout(Some(Duration::from_secs(20)))?;
    c.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut out = c.try_clone()?;
    let mut all = BufReader::with_capacity(256 << 10, c);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        let n = (&mut all).take(16 << 10).read_line(&mut head)?;
        ensure!(n > 0 && head.len() < 32 << 10, "an odd question");
    }
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (how, path) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let of = |name: &str| head.lines().skip(1).find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()));
    let Some(path) = path.strip_prefix('/').and_then(|p| p.strip_prefix(s.token.as_str())).and_then(|p| p.strip_prefix('/')) else {
        return say(&mut out, "404 Not Found", "", b"");
    };
    *s.used.lock().unwrap() = Instant::now();
    if !s.seen.swap(true, SeqCst) {
        panel::wake();
    }
    match (how, path) {
        ("GET", "") => {
            let files: Vec<(String, u64)> = s.files.lock().unwrap().iter().map(|f| (f.file_name().unwrap_or_default().to_string_lossy().into_owned(), f.metadata().map_or(0, |m| m.len()))).collect();
            // A name could end the script it is put in.
            let list = serde_json::to_string(&files)?.replace('<', "\\u003c");
            let page = include_str!("phone.html").replace("/*FILES*/[]", &list);
            say(&mut out, "200 OK", "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'\r\n", page.as_bytes())
        }
        ("GET" | "HEAD", p) if p.starts_with("f/") => {
            let file = p[2..].parse::<usize>().ok().and_then(|i| s.files.lock().unwrap().get(i).cloned());
            let Some(mut f) = file.as_ref().and_then(|f| File::open(f).ok()) else { return say(&mut out, "404 Not Found", "", b"") };
            let name = file.as_ref().and_then(|f| f.file_name()).unwrap_or_default().to_string_lossy().into_owned();
            let len = f.metadata()?.len();
            let part = of("Range").and_then(|r| range(&r, len));
            let (from, to) = part.unwrap_or((0, len.saturating_sub(1)));
            let count = if len == 0 { 0 } else { to - from + 1 };
            let code: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
            let (what, about) = if part.is_some() { ("206 Partial Content", format!("Content-Range: bytes {from}-{to}/{len}\r\n")) } else { ("200 OK", String::new()) };
            write!(out, "HTTP/1.1 {what}\r\nContent-Length: {count}\r\n{about}Accept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename*=UTF-8''{code}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n")?;
            if how == "HEAD" {
                return Ok(());
            }
            f.seek(SeekFrom::Start(from))?;
            carry(&mut f, &mut out, count, "To your phone", &name)
        }
        ("PUT", p) if p.starts_with("up?") => {
            let name = safe(&plain(&p[3..]));
            let len: u64 = of("Content-Length").and_then(|l| l.parse().ok()).context("how long is it?")?;
            if of("Expect").is_some() {
                out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            }
            // Downloads that are not finished have names like this.
            let half = free(&s.to, &format!("{name}.rustpaper"));
            let got = (|| {
                let mut f = File::create(&half)?;
                carry(&mut all, &mut f, len, "From your phone", &name)
            })();
            let done = got.and_then(|_| {
                let to = free(&s.to, &name);
                std::fs::rename(&half, &to)?;
                Ok(to)
            });
            match done {
                Ok(to) => {
                    live::tell(live::Kind::Download, to.file_name().unwrap_or_default().to_string_lossy(), "From your phone, in Downloads", Some(1.0));
                    say(&mut out, "200 OK", "", b"ok")
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&half);
                    let _ = say(&mut out, "500 Internal Server Error", "", b"");
                    Err(e)
                }
            }
        }
        _ => say(&mut out, "404 Not Found", "", b""),
    }
}

fn carry(from: &mut impl Read, to: &mut impl Write, count: u64, what: &str, name: &str) -> Result<()> {
    let work = (count > 8 << 20).then(|| live::Work::new(what, name));
    let (mut buffer, mut done, mut told) = (vec![0; 256 << 10], 0, Instant::now());
    while done < count {
        let most = (count - done).min(buffer.len() as u64) as usize;
        let n = from.read(&mut buffer[..most])?;
        if n == 0 {
            bail!("it was broken off");
        }
        to.write_all(&buffer[..n])?;
        done += n as u64;
        if told.elapsed() > Duration::from_millis(250)
            && let Some(w) = &work
        {
            told = Instant::now();
            w.at(format!("{name}, {}", index::say(count)), Some(done as f32 / count as f32));
        }
    }
    Ok(to.flush()?)
}

// ---- The code

struct Code {
    share: Arc<Share>,
    picture: Option<ID2D1Bitmap>,
    was: u32,
}

// The picture is made and shown on the thread of the panel only.
unsafe impl Send for Code {}

/// The code in black on white, with what it needs around it.
fn code(text: &str) -> Result<(Vec<u8>, u32)> {
    let q = QrCode::encode_text(text, QrCodeEcc::Medium).ok().context("the address is too long")?;
    const DOT: i32 = 10;
    let side = (q.size() + 4) * DOT;
    let px = (0..side * side).flat_map(|i| {
        let dark = q.get_module(i % side / DOT - 2, i / side / DOT - 2);
        [if dark { 16 } else { 255 }, if dark { 16 } else { 255 }, if dark { 16 } else { 255 }, 255]
    });
    Ok((px.collect(), side as u32))
}

impl Page for Code {
    fn size(&self) -> (f32, f32) {
        (340.0, 438.0)
    }

    fn input(&mut self, i: In) -> Turn {
        match i {
            In::Key(windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN, ..) => Turn::Close,
            In::Key(windows::Win32::UI::Input::KeyboardAndMouse::VK_C, true, _) => {
                crate::clips::put_text(&self.share.address);
                toast::say("The address is copied");
                Turn::Nothing
            }
            _ => Turn::Nothing,
        }
    }

    fn tick(&mut self) -> Turn {
        let now = self.share.seen.load(SeqCst) as u32 + self.share.busy.load(SeqCst) * 2;
        if std::mem::replace(&mut self.was, now) != now { Turn::Draw } else { Turn::Nothing }
    }

    fn draw(&mut self, c: &Canvas, skin: &crate::theme::Skin) -> Result<()> {
        let (w, _) = self.size();
        if self.picture.is_none() {
            let (px, side) = code(&self.share.address)?;
            self.picture = Some(c.bitmap(&px, side, side)?);
        }
        let files = self.share.files.lock().unwrap();
        let what = match &files[..] {
            [] => "Get files from your phone".into(),
            [one] => format!("Send {}", one.file_name().unwrap_or_default().to_string_lossy()),
            all => format!("Send {} files", all.len()),
        };
        c.line(&what, 15.0, 600, Align::Center, rect(20.0, 16.0, w - 40.0, 24.0), skin.ink(1.0))?;
        let size: u64 = files.iter().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
        let about = if files.is_empty() { "They land in Downloads".into() } else { format!("{}, and your phone can send back", index::say(size)) };
        c.line(&about, 12.0, 400, Align::Center, rect(20.0, 40.0, w - 40.0, 18.0), skin.ink(0.6))?;
        c.pill(rect(46.0, 72.0, 248.0, 248.0), 12.0, D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 })?;
        if let Some(p) = &self.picture {
            c.show(p, rect(50.0, 76.0, 240.0, 240.0), 1.0);
        }
        let (a, b) = if self.share.seen.load(SeqCst) { ("Your phone is connected", "You can close this") } else { ("Scan this with your phone's camera", "It has to be in the same Wi-Fi") };
        c.line(a, 13.0, 600, Align::Center, rect(20.0, 336.0, w - 40.0, 20.0), skin.ink(0.95))?;
        c.line(b, 12.0, 400, Align::Center, rect(20.0, 357.0, w - 40.0, 18.0), skin.ink(0.6))?;
        c.line("Closes by itself 10 minutes after the last use", 11.5, 400, Align::Center, rect(20.0, 400.0, w - 40.0, 18.0), skin.ink(0.45))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn talk(s: &Share, ask: &[u8]) -> Vec<u8> {
        let at = s.address.trim_start_matches("http://").split('/').next().unwrap();
        let mut c = TcpStream::connect(at).unwrap();
        c.write_all(ask).unwrap();
        let mut all = Vec::new();
        let _ = c.read_to_end(&mut all);
        all
    }

    #[test]
    fn a_phone_gets_and_sends() {
        let d = std::env::temp_dir().join("rustpaper-phone");
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("in/deep")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::write(d.join("in/a </script> ü.txt".replace(['<', '>', '/'], "_").replace("in_", "in/")), b"0123456789").unwrap();
        std::fs::write(d.join("in/deep/b.bin"), vec![7; 300_000]).unwrap();
        let s = serve(flat(vec![d.join("in")]), Ipv4Addr::LOCALHOST, d.join("out")).unwrap();
        let t = &s.token;
        let text = |v: Vec<u8>| String::from_utf8_lossy(&v).into_owned();
        // Nothing without the address.
        for p in ["/", "/wrong/", "/wrong/f/0", &format!("/{}/f/0", &t[1..])] {
            assert!(text(talk(&s, format!("GET {p} HTTP/1.1\r\n\r\n").as_bytes())).starts_with("HTTP/1.1 404"), "{p}");
        }
        assert!(!s.seen.load(SeqCst));
        let page = text(talk(&s, format!("GET /{t}/ HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()));
        assert!(page.contains("b.bin\",300000") && page.contains("ü.txt"), "{page}");
        assert!(text(talk(&s, format!("GET /{t}/f/0 HTTP/1.1\r\n\r\n").as_bytes())).ends_with("\r\n\r\n0123456789"));
        let part = text(talk(&s, format!("GET /{t}/f/0 HTTP/1.1\r\nrange: bytes=3-5\r\n\r\n").as_bytes()));
        assert!(part.starts_with("HTTP/1.1 206") && part.contains("bytes 3-5/10") && part.ends_with("\r\n\r\n345"), "{part}");
        assert!(talk(&s, format!("GET /{t}/f/1 HTTP/1.1\r\n\r\n").as_bytes()).len() > 300_000);
        for bad in ["f/2", "f/-1", "f/..%2f..%2fx", "x"] {
            assert!(text(talk(&s, format!("GET /{t}/{bad} HTTP/1.1\r\n\r\n").as_bytes())).starts_with("HTTP/1.1 404"), "{bad}");
        }
        // Sent back, also with a name that wants to go elsewhere.
        for name in ["pic%20%C3%BC.jpg", "..%5C..%5Cevil.exe", "pic%20%C3%BC.jpg"] {
            let r = text(talk(&s, format!("PUT /{t}/up?{name} HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello").as_bytes()));
            assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        }
        let mut names: Vec<_> = std::fs::read_dir(d.join("out")).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["evil.exe", "pic ü (2).jpg", "pic ü.jpg"]);
        assert_eq!(std::fs::read(d.join("out/pic ü.jpg")).unwrap(), b"hello");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn names_and_parts() {
        assert_eq!([safe("../a:b.txt"), safe("nul.txt"), safe(" .. "), safe("C:\\x\\y.png")], ["a_b.txt", "_nul.txt", "file", "y.png"]);
        assert_eq!([range("bytes=0-", 10), range("bytes=-3", 10), range("bytes=9-99", 10), range("bytes=10-", 10), range("bytes=0-", 0)], [Some((0, 9)), Some((7, 9)), Some((9, 9)), None, None]);
        assert!(near("192.168.1.4".parse().unwrap()) && !near("8.8.8.8".parse().unwrap()));
    }

    /// `RP_SHOTS`: how it looks. Only this PC can reach it.
    #[test]
    #[ignore]
    fn looks_right() {
        let s = serve(vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("README.md")], Ipv4Addr::LOCALHOST, std::env::temp_dir()).unwrap();
        *NOW.lock().unwrap() = Some(s.clone());
        println!("{}", s.address);
        let keep: u64 = std::env::var("RP_KEEP").ok().and_then(|k| k.parse().ok()).unwrap_or(0);
        panel::shot(&mut Code { share: s, picture: None, was: 0 }, "phone");
        std::thread::sleep(Duration::from_secs(keep));
    }
}
