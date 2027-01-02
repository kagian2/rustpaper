//! Looks for the whole desktop that one click brings. Some come with
//! RustPaper; the same list on GitHub may have more, also from others.

use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows_core::w;

use crate::{
    cmd::{self, Cmd},
    config::Config,
    library, profiles,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub name: String,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub about: String,
    pub look: Value,
}

/// What a look may change. Others wrote it, so nothing else is taken over.
const PARTS: [&str; 12] = ["look", "taskbar", "dock", "island", "switcher", "start", "overview", "tiling", "windows", "glass", "falling", "widgets"];
/// Kept per section for the same reason, and because it says something about
/// the PC it comes from.
const PRIVATE: [(&str, &str); 8] =
    [("dock", "pins"), ("dock", "quiet"), ("start", "pins"), ("tiling", "skip"), ("widgets", "more"), ("look", "font"), ("look", "tile"), ("look", "names")];

static ONLINE: Mutex<(Vec<Entry>, Option<Instant>)> = Mutex::new((Vec::new(), None));
static BUSY: AtomicBool = AtomicBool::new(false);

fn clean(text: &str, most: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(most).collect::<String>().trim().to_string()
}

fn read(text: &[u8]) -> Result<Vec<Entry>> {
    // One that is wrong does not take the others with it.
    let all: Vec<Value> = serde_json::from_slice(text)?;
    Ok(all.into_iter().take(300).filter_map(|v| serde_json::from_value::<Entry>(v).ok()).filter_map(safe).collect())
}

fn safe(mut e: Entry) -> Option<Entry> {
    e.name = profiles::name(&e.name)?;
    (e.by, e.about) = (clean(&e.by, 40), clean(&e.about, 120));
    let look = e.look.as_object_mut()?;
    look.retain(|k, v| PARTS.contains(&k.as_str()) && v.is_object());
    for (section, key) in PRIVATE {
        // To take the further widgets away is fine.
        if let Some(s) = look.get_mut(section).and_then(Value::as_object_mut)
            && s.get(key).is_some_and(|v| *v != json!([]))
        {
            s.remove(key);
        }
    }
    if look.get("look").and_then(|l| l["colors"].as_str()).is_some_and(|c| c.contains([':', '/', '\\'])) {
        look.get_mut("look").and_then(Value::as_object_mut)?.remove("colors");
    }
    (!look.is_empty()).then_some(e)
}

fn built() -> &'static [Entry] {
    static ALL: OnceLock<Vec<Entry>> = OnceLock::new();
    ALL.get_or_init(|| read(include_bytes!("../looks/index.json")).unwrap_or_default())
}

/// Those on GitHub replace ours of the same name.
pub fn all() -> Vec<Entry> {
    let online = ONLINE.lock().unwrap().0.clone();
    let mut all = built().to_vec();
    for e in online {
        match all.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&e.name)) {
            Some(a) => *a = e,
            None => all.push(e),
        }
    }
    all
}

pub fn find(name: &str) -> Option<Value> {
    all().into_iter().find(|e| e.name.to_lowercase() == name.to_lowercase()).map(|e| e.look)
}

/// Somebody looks at them: see whether there are more by now.
pub fn refresh() {
    let fresh = ONLINE.lock().unwrap().1.is_some_and(|t| t.elapsed() < Duration::from_secs(3600));
    if fresh || BUSY.swap(true, SeqCst) {
        return;
    }
    crate::load::spawn(|| {
        let got = (|| -> Result<Vec<Entry>> {
            let mut text = Vec::new();
            library::get(w!("raw.githubusercontent.com"), "/kagian2/rustpaper/master/looks/index.json", |part| {
                text.extend_from_slice(part);
                ensure!(text.len() < 1 << 20, "the list is too long");
                Ok(())
            })?;
            read(&text)
        })();
        let mut online = ONLINE.lock().unwrap();
        online.1 = Some(Instant::now());
        match got {
            Ok(all) => online.0 = all,
            Err(e) => log::debug!("no further looks: {e:#}"),
        }
        drop(online);
        BUSY.store(false, SeqCst);
        cmd::send(Cmd::Report);
    });
}

/// A bar on the main monitor is written down without its name.
pub fn here(config: &mut Config, main: Option<&str>) {
    if let Some(edge) = config.dock.edges.remove("")
        && let Some(main) = main
    {
        config.dock.edges.insert(main.into(), edge);
    }
}

/// How this desktop looks, to be sent to others: nothing about the PC or
/// whoever uses it.
pub fn mine(config: &Config, main: Option<&str>) -> String {
    let mut look = profiles::take(config);
    let edge = main.and_then(|m| look["dock"]["edges"].get(m).cloned());
    look["dock"]["edges"] = edge.map_or(json!({}), |e| json!({ "": e }));
    for w in look["widgets"].as_object_mut().into_iter().flat_map(|w| w.values_mut()).filter_map(Value::as_object_mut) {
        w.remove("monitor");
    }
    if let Some(w) = look["widgets"].as_object_mut() {
        w.remove("more");
    }
    let e = safe(Entry { name: "My look".into(), by: String::new(), about: String::new(), look });
    e.and_then(|e| serde_json::to_string(&e).ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Edge;

    #[test]
    fn ours_are_sound() {
        let raw: Vec<Value> = serde_json::from_slice(include_bytes!("../looks/index.json")).unwrap();
        assert_eq!(raw.len(), built().len());
        for (e, raw) in built().iter().zip(raw) {
            assert_eq!(e.look, raw["look"], "{}: nothing is left out", e.name);
            let new = profiles::take(&profiles::put(&Config::default(), &e.look));
            for (section, keys) in e.look.as_object().unwrap() {
                for (key, value) in keys.as_object().unwrap() {
                    match value.as_object() {
                        Some(o) => o.iter().for_each(|(k, v)| assert_eq!(new[section][key][k], *v, "{}: {section}.{key}.{k}", e.name)),
                        None => assert_eq!(new[section][key], *value, "{}: {section}.{key}", e.name),
                    }
                }
            }
        }
    }

    #[test]
    fn others_can_only_change_the_look() {
        let text = json!([
            { "name": "x", "look": { "keys": { "next": "A" }, "wallpaper": { "default": "C:/a.exe" }, "icons": { "pack": "C:/x" },
              "dock": { "size": 60, "pins": ["evil.exe"] }, "look": { "colors": "file:../a", "theme": "glass" }, "start": 5 } },
            { "name": "", "look": { "dock": { "size": 1 } } }, { "name": "only\nbad", "look": {} }, 7,
            { "name": "nothing", "look": { "keys": {} } },
        ]);
        let all = read(text.to_string().as_bytes()).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].look, json!({ "dock": { "size": 60 }, "look": { "theme": "glass" } }));
        assert!(read(b"{}").is_err() && read(b"<html>").is_err());
    }

    #[test]
    fn what_is_sent_names_nobody() {
        let mut c = Config::default();
        c.dock.pins = vec![r"C:\Users\somebody\x.exe".into()];
        c.dock.edges.insert("SERIAL1".into(), Edge::Top);
        c.dock.edges.insert("SERIAL2".into(), Edge::Left);
        c.dock.quiet = vec!["somebody.exe".into()];
        c.widgets.clock.monitor = "SERIAL2".into();
        c.look.colors = "file:somebody".into();
        c.wallpaper.default = r"C:\Users\somebody\a.mp4".into();
        let text = mine(&c, Some("SERIAL1"));
        assert!(!text.contains("somebody") && !text.contains("SERIAL"), "{text}");
        let back = read(format!("[{text}]").as_bytes()).unwrap();
        let mut new = profiles::put(&Config::default(), &back[0].look);
        here(&mut new, Some("OTHER"));
        assert_eq!(new.dock.edges.iter().map(|(k, v)| (k.as_str(), *v)).collect::<Vec<_>>(), [("OTHER", Edge::Top)]);
    }
}
