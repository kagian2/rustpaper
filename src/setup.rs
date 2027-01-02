//! A whole look as one file for somebody else: the settings that belong to it,
//! the colors and the wallpaper. Such a file comes from anywhere, so it can
//! only hold pictures and videos, never anything that runs, and its settings
//! go through the same sieve as a saved setup.
//!
//! The file: `RPSETUP1`, the length of the head as four bytes, the head as
//! JSON, then the wallpaper.

use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    config::{self, Config},
    profiles, source, theme,
};

const MARK: &[u8; 8] = b"RPSETUP1";
const HEAD: u32 = 256 << 10;
const LARGEST: u64 = 1 << 30;
const KINDS: [&str; 13] = ["png", "jpg", "jpeg", "bmp", "webp", "gif", "mp4", "m4v", "mov", "mkv", "webm", "wmv", "avi"];

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Head {
    name: String,
    look: Value,
    /// A theme, as the text of its file.
    theme: Option<String>,
    /// Name and size of the wallpaper.
    wallpaper: Option<(String, u64)>,
}

/// What a file brought.
pub struct Found {
    pub name: String,
    pub look: Value,
    pub wallpaper: Option<String>,
}

fn kind(path: &Path) -> Option<String> {
    let e = path.extension()?.to_str()?.to_lowercase();
    KINDS.contains(&e.as_str()).then_some(e)
}

/// Without what only makes sense on this PC.
fn general(look: &mut Value) {
    if let Some(w) = look.get_mut("wallpaper").and_then(Value::as_object_mut) {
        w.insert("monitors".into(), serde_json::json!({}));
        w.insert("playing".into(), "".into());
        w.remove("default");
    }
    if let Some(w) = look.get_mut("widgets").and_then(Value::as_object_mut) {
        // Those belong to monitors that only this PC has.
        w.insert("more".into(), serde_json::json!([]));
    }
    for w in look.get_mut("widgets").and_then(Value::as_object_mut).into_iter().flat_map(|w| w.values_mut()) {
        if let Some(w) = w.as_object_mut() {
            w.insert("monitor".into(), "".into());
        }
    }
}

/// Save a look there. Says what could not come along.
pub fn export(c: &Config, name: &str, look: &Value, shown: &str, to: &Path) -> Result<&'static str> {
    let own = |s: &&str| !s.is_empty();
    let first = look["wallpaper"]["default"].as_str().filter(own);
    // The one on the main monitor says more than one nobody sees.
    let source = if *look == profiles::take(c) { Some(shown).filter(own).or(first) } else { first };
    let wall = source.map(PathBuf::from).filter(|p| p.is_file() && kind(p).is_some());
    let size = wall.as_ref().and_then(|w| w.metadata().ok()).map_or(0, |m| m.len());
    let wall = wall.filter(|_| size <= LARGEST);
    let mut head = Head { name: name.into(), look: look.clone(), ..Default::default() };
    general(&mut head.look);
    if look["look"]["colors"].as_str().is_some_and(|c| c.starts_with("file:")) {
        head.theme = theme::text(look["look"]["colors"].as_str().unwrap_or_default());
    }
    if let Some(w) = &wall {
        head.wallpaper = Some((w.file_name().unwrap_or_default().to_string_lossy().into_owned(), size));
    }
    let text = serde_json::to_vec(&head)?;
    ensure!(text.len() < HEAD as usize, "this setup is too large");
    let part = to.with_extension("part");
    let done = (|| -> Result<()> {
        let mut f = File::create(&part)?;
        f.write_all(MARK)?;
        f.write_all(&(text.len() as u32).to_le_bytes())?;
        f.write_all(&text)?;
        if let Some(w) = &wall {
            ensure!(std::io::copy(&mut File::open(w)?.take(size), &mut f)? == size, "the wallpaper changed meanwhile");
        }
        drop(f);
        Ok(std::fs::rename(&part, to)?)
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done.context("the setup could not be saved")?;
    Ok(if source.is_some() && wall.is_none() { "without the wallpaper, as only pictures and videos can come along" } else { "" })
}

fn tidy(name: &str) -> String {
    let stem = Path::new(name).file_stem().unwrap_or_default().to_string_lossy();
    let good: String = stem.chars().map(|c| if c.is_alphanumeric() || " -_()".contains(c) { c } else { ' ' }).take(60).collect();
    // Windows keeps names like con for itself.
    format!("{} setup", good.trim()).trim().to_string()
}

fn dir() -> PathBuf {
    config::local_dir().join("setups")
}

pub fn import(from: &Path) -> Result<Found> {
    import_to(from, &dir(), |t| {
        let file = std::env::temp_dir().join(format!("rustpaper-{}.toml", std::process::id()));
        std::fs::write(&file, t)?;
        let done = theme::import(&file);
        let _ = std::fs::remove_file(file);
        Ok(done?.0)
    })
}

fn import_to(from: &Path, dir: &Path, take_theme: impl FnOnce(&str) -> Result<String>) -> Result<Found> {
    let mut f = File::open(from).context("it cannot be opened")?;
    let (mut mark, mut long) = ([0; 8], [0; 4]);
    if f.read_exact(&mut mark).and_then(|()| f.read_exact(&mut long)).is_err() || mark != *MARK {
        bail!("it is not a setup of RustPaper");
    }
    let long = u32::from_le_bytes(long);
    ensure!(long < HEAD, "it is damaged");
    let mut text = vec![0; long as usize];
    f.read_exact(&mut text).context("it is damaged")?;
    let mut head: Head = serde_json::from_slice(&text).context("it is damaged")?;
    ensure!(head.look.is_object(), "it is damaged");
    let name = profiles::name(&head.name).unwrap_or("Setup".into());
    general(&mut head.look);
    let colors = head.look["look"]["colors"].as_str().unwrap_or_default().to_string();
    if colors.starts_with("file:") {
        let id = head.theme.as_deref().and_then(|t| take_theme(t).map_err(|e| log::warn!("setup: {e:#}")).ok());
        head.look["look"]["colors"] = id.unwrap_or_default().into();
    }
    let mut wallpaper = None;
    if let Some((file, size)) = &head.wallpaper {
        let kind = kind(Path::new(file)).context("its wallpaper is of an unknown kind")?;
        ensure!(*size > 0 && *size <= LARGEST, "its wallpaper is too large");
        std::fs::create_dir_all(dir)?;
        let stem = tidy(file);
        let (to, mut out) = (1..1000)
            .find_map(|n| {
                let p = dir.join(if n == 1 { format!("{stem}.{kind}") } else { format!("{stem} {n}.{kind}") });
                File::create_new(&p).ok().map(|f| (p, f))
            })
            .context("its wallpaper cannot be saved")?;
        let done = std::io::copy(&mut f.take(*size), &mut out).map_err(anyhow::Error::from).and_then(|n| {
            ensure!(n == *size, "it is damaged");
            source::resolve(&to.to_string_lossy())
        });
        drop(out);
        if let Err(e) = done {
            let _ = std::fs::remove_file(&to);
            return Err(e);
        }
        let to = to.to_string_lossy().into_owned();
        head.look["wallpaper"]["default"] = to.clone().into();
        wallpaper = Some(to);
    }
    Ok(Found { name, look: head.look, wallpaper })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(head: &str, rest: &[u8]) -> Vec<u8> {
        [&MARK[..], &(head.len() as u32).to_le_bytes(), head.as_bytes(), rest].concat()
    }

    #[test]
    fn there_and_back() {
        let d = std::env::temp_dir().join(format!("rp-setup-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let wall = d.join("My wall!.png");
        image::RgbaImage::new(20, 20).save(&wall).unwrap();
        let mut c = Config::default();
        c.dock.size = 71;
        c.dock.pins = vec![r"C:\Users\me\secret.exe".into()];
        c.wallpaper.monitors.insert("SERIAL123".into(), "C:/Users/me/x.mp4".into());
        c.widgets.clock.monitor = "SERIAL123".into();
        c.widgets.more = vec![crate::config::More { what: "song".into(), at: crate::config::Widget { monitor: "SERIAL123".into(), ..Default::default() } }];
        c.look.colors = "file:mine".into();
        let (look, to) = (profiles::take(&c), d.join("a.rustpaper"));
        assert_eq!(export(&c, "Mine", &look, &wall.to_string_lossy(), &to).unwrap(), "");
        let all = String::from_utf8_lossy(&std::fs::read(&to).unwrap()).into_owned();
        assert!(!all.contains("SERIAL123") && !all.contains("secret") && !all.contains("Users"), "nothing about this PC goes along");
        let found = import_to(&to, &d.join("in"), |_| unreachable!("there is no such theme")).unwrap();
        let new = profiles::put(&Config::default(), &found.look);
        assert_eq!((found.name.as_str(), new.dock.size, new.look.colors.as_str()), ("Mine", 71, ""));
        assert_eq!(new.wallpaper.default, found.wallpaper.clone().unwrap());
        assert_eq!(std::fs::read(found.wallpaper.unwrap()).unwrap(), std::fs::read(&wall).unwrap());
        // A second time beside the first.
        assert!(import_to(&to, &d.join("in"), |_| unreachable!()).unwrap().wallpaper.unwrap().ends_with(" 2.png"));

        let bad = d.join("bad.rustpaper");
        let sizes = [
            file(r#"{"name":"x","look":{},"wallpaper":["a.html",3]}"#, b"abc"),
            file(r#"{"name":"x","look":{},"wallpaper":["a.png",9]}"#, b"abc"),
            file(r#"{"name":"x","look":3}"#, b""),
            file("{", b""),
            b"RPSETUP1\xff\xff\xff\xff".to_vec(),
            b"PK".to_vec(),
        ];
        for s in sizes {
            std::fs::write(&bad, s).unwrap();
            assert!(import_to(&bad, &d.join("no"), |_| unreachable!()).is_err());
        }
        assert_eq!(std::fs::read_dir(d.join("no")).map_or(0, |d| d.count()), 0, "nothing stays behind");
        // A path cannot lead out of the folder, and settings that are no look are left out.
        std::fs::write(&bad, file(r#"{"name":"x","look":{"general":{"update":false},"lyrics":{"on":true}},"wallpaper":["..\\..\\con.gif",3]}"#, b"abc")).unwrap();
        let f = import_to(&bad, &d.join("in"), |_| unreachable!()).unwrap();
        assert!(f.wallpaper.unwrap().starts_with(&*d.join("in").to_string_lossy()));
        let new = profiles::put(&Config::default(), &f.look);
        assert!(new.general.update && !new.lyrics.on);
        std::fs::remove_dir_all(d).unwrap();
    }
}
