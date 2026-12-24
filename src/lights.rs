//! Keyboard, fans and other lights in the color of the wallpaper, through
//! OpenRGB's server on this PC.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    sync::{Condvar, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};

use crate::colors::Rgb;

static WANTED: Mutex<Option<Rgb>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();
static STATUS: Mutex<String> = Mutex::new(String::new());

/// How long to wait for OpenRGB before asking again, at first and at most.
const PATIENCE: (Duration, Duration) = (Duration::from_secs(15), Duration::from_secs(600));

pub fn show(color: Option<Rgb>) {
    static START: std::sync::Once = std::sync::Once::new();
    let mut now = WANTED.lock().unwrap();
    if *now == color {
        return;
    }
    *now = color;
    drop(now);
    CHANGED.notify_all();
    START.call_once(|| {
        std::thread::spawn(run);
    });
}

pub fn status() -> String {
    STATUS.lock().unwrap().clone()
}

fn run() {
    let mut shown = None;
    let mut wait = PATIENCE.0;
    loop {
        let wanted = {
            let mut now = WANTED.lock().unwrap();
            while *now == shown || now.is_none() {
                now = CHANGED.wait(now).unwrap();
                if now.is_none() {
                    shown = None;
                }
            }
            *now
        };
        let result = send(SocketAddr::from(([127, 0, 0, 1], 6742)), wanted.unwrap_or_default());
        *STATUS.lock().unwrap() = match &result {
            Ok(0) => "OpenRGB runs, but found no lights".into(),
            Ok(1) => "1 device follows the wallpaper".into(),
            Ok(n) => format!("{n} devices follow the wallpaper"),
            Err(e) => {
                log::debug!("lights: {e:#}");
                "Waiting for OpenRGB with its server turned on".into()
            }
        };
        if result.is_ok() {
            (shown, wait) = (wanted, PATIENCE.0);
        } else {
            // It may be started later, but most people do not have it.
            let now = WANTED.lock().unwrap();
            let woken = !CHANGED.wait_timeout(now, wait).unwrap().1.timed_out();
            wait = if woken { PATIENCE.0 } else { (wait * 2).min(PATIENCE.1) };
        }
    }
}

const COUNT: u32 = 0;
const DATA: u32 = 1;
const NAME: u32 = 50;
const LEDS: u32 = 1050;
const CUSTOM: u32 = 1100;

fn packet(to: &mut TcpStream, device: u32, id: u32, body: &[u8]) -> Result<()> {
    let mut p = b"ORGB".to_vec();
    for n in [device, id, body.len() as u32] {
        p.extend(n.to_le_bytes());
    }
    p.extend(body);
    Ok(to.write_all(&p)?)
}

fn answer(from: &mut TcpStream, id: u32) -> Result<Vec<u8>> {
    // Servers may send notices in between.
    for _ in 0..20 {
        let mut head = [0; 16];
        from.read_exact(&mut head)?;
        let n = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
        ensure!(&head[..4] == b"ORGB" && n(12) < 4 << 20, "that is not OpenRGB");
        let mut body = vec![0; n(12) as usize];
        from.read_exact(&mut body)?;
        if n(8) == id {
            return Ok(body);
        }
    }
    anyhow::bail!("no answer")
}

/// Give every light this color. Returns the number of devices.
fn send(server: SocketAddr, [r, g, b]: Rgb) -> Result<u32> {
    let mut s = TcpStream::connect_timeout(&server, Duration::from_millis(500))?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    s.set_write_timeout(Some(Duration::from_secs(3)))?;
    packet(&mut s, 0, NAME, b"RustPaper\0")?;
    packet(&mut s, 0, COUNT, &[])?;
    let count = answer(&mut s, COUNT)?;
    let count = u32::from_le_bytes(count.get(..4).context("a short answer")?.try_into()?).min(200);
    for d in 0..count {
        packet(&mut s, d, DATA, &[])?;
        let lights = lights(&answer(&mut s, DATA)?).context("a device OpenRGB describes in an unknown way")?;
        let mut body = (6 + 4 * lights as u32).to_le_bytes().to_vec();
        body.extend(lights.to_le_bytes());
        for _ in 0..lights {
            body.extend([r, g, b, 0]);
        }
        packet(&mut s, d, CUSTOM, &[])?;
        packet(&mut s, d, LEDS, &body)?;
    }
    // Closing right away could cut off what was just sent.
    s.shutdown(std::net::Shutdown::Write)?;
    let _ = s.read(&mut [0; 64]);
    Ok(count)
}

/// The number of lights in a device's description, first version of the protocol.
fn lights(data: &[u8]) -> Option<u16> {
    struct Reader<'a>(&'a [u8]);
    impl Reader<'_> {
        fn skip(&mut self, n: usize) -> Option<()> {
            self.0 = self.0.get(n..)?;
            Some(())
        }
        fn short(&mut self) -> Option<u16> {
            let n = u16::from_le_bytes(self.0.get(..2)?.try_into().ok()?);
            self.skip(2)?;
            Some(n)
        }
        fn text(&mut self) -> Option<()> {
            let n = self.short()?;
            self.skip(n as usize)
        }
    }
    let mut d = Reader(data);
    d.skip(8)?;
    // Name, description, version, serial number, location.
    for _ in 0..5 {
        d.text()?;
    }
    let modes = d.short()?;
    d.skip(4)?;
    for _ in 0..modes {
        d.text()?;
        d.skip(9 * 4)?;
        let colors = d.short()?;
        d.skip(colors as usize * 4)?;
    }
    for _ in 0..d.short()? {
        d.text()?;
        d.skip(4 * 4)?;
        let map = d.short()?;
        d.skip(map as usize)?;
    }
    d.short()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(leds: u16) -> Vec<u8> {
        let mut d = vec![0; 8];
        let text = |d: &mut Vec<u8>, t: &str| {
            d.extend((t.len() as u16 + 1).to_le_bytes());
            d.extend(t.as_bytes());
            d.push(0);
        };
        for t in ["Keyboard", "", "1", "", "HID"] {
            text(&mut d, t);
        }
        d.extend(1u16.to_le_bytes());
        d.extend([0; 4]);
        text(&mut d, "Direct");
        d.extend([0; 36]);
        d.extend(1u16.to_le_bytes());
        d.extend([0; 4]);
        d.extend(1u16.to_le_bytes());
        text(&mut d, "Keys");
        d.extend([0; 16]);
        d.extend(8u16.to_le_bytes());
        d.extend([0; 8]);
        d.extend(leds.to_le_bytes());
        d
    }

    #[test]
    fn colors_every_light_of_a_pretend_server() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = server.local_addr().unwrap();
        let seen = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut seen = Vec::new();
            let mut head = [0; 16];
            while s.read_exact(&mut head).is_ok() {
                let n = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
                let (dev, id) = (n(4), n(8));
                let mut body = vec![0; n(12) as usize];
                s.read_exact(&mut body).unwrap();
                match id {
                    COUNT => packet(&mut s, 0, COUNT, &2u32.to_le_bytes()).unwrap(),
                    DATA => {
                        packet(&mut s, 0, 100, &[]).unwrap();
                        packet(&mut s, dev, DATA, &device(3 + dev as u16)).unwrap();
                    }
                    LEDS => seen.push((dev, body)),
                    _ => {}
                }
            }
            seen
        });
        assert_eq!(send(at, [1, 2, 3]).unwrap(), 2);
        let seen = seen.join().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].1, [&22u32.to_le_bytes()[..], &4u16.to_le_bytes(), &[1, 2, 3, 0].repeat(4)].concat());
        assert_eq!(lights(&[0; 9]), None);
    }
}
