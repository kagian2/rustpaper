//! Saved looks of the whole desktop, under a name. One holds only what is part
//! of the look: never the library, shortcuts, rules, updates, what the user
//! pinned, or anything about how much the PC may do.

use serde_json::{Map, Value, json};

use crate::{config::Config, source};

pub const NAME: usize = 40;
pub const MOST: usize = 30;

/// The parts of the settings that belong to a look. Without names of keys it
/// is the whole part; with `-` in front all but that one.
const PARTS: [(&str, &[&str]); 17] = [
    ("wallpaper", &["default", "monitors", "span", "fit", "playing", "shuffle", "rotate_minutes", "parallax"]),
    // How the library is shown has nothing to do with the desktop.
    ("look", &["-tile", "-names"]),
    ("island", &[]),
    ("picker", &[]),
    ("taskbar", &[]),
    ("dock", &["-pins"]),
    ("switcher", &[]),
    ("windows", &[]),
    ("tiling", &[]),
    ("glass", &[]),
    ("widgets", &[]),
    ("overview", &[]),
    ("spaces", &[]),
    ("notes", &[]),
    ("menu", &["-items"]),
    ("icons", &["-own"]),
    ("curtain", &["-on", "-minutes"]),
];

fn belongs(section: &str, key: &str) -> bool {
    PARTS.iter().find(|p| p.0 == section).is_some_and(|(_, keys)| match keys.first() {
        None => true,
        Some(k) if k.starts_with('-') => !keys.iter().any(|k| k[1..] == *key),
        Some(_) => keys.contains(&key),
    })
}

/// The name without what surrounds it, if it can be one.
pub fn name(text: &str) -> Option<String> {
    let text = text.trim();
    let good = !text.is_empty() && text.chars().count() <= NAME && !text.chars().any(char::is_control);
    good.then(|| text.to_string())
}

/// The look of now.
pub fn take(config: &Config) -> Value {
    let mut all = serde_json::to_value(config).unwrap_or_default();
    let mut out = Map::new();
    for (section, _) in PARTS {
        if let Some(Value::Object(mut keys)) = all.get_mut(section).map(Value::take) {
            keys.retain(|k, v| belongs(section, k) && !v.is_null());
            out.insert(section.into(), keys.into());
        }
    }
    out.into()
}

/// Ready-made ones. They leave the wallpapers and the colors as they are, and
/// name everything they need, as another may have been in use before.
const READY: [&str; 3] = ["Plain Windows", "Dock", "Tiles"];

fn ready(name: &str) -> Option<Value> {
    let off = json!({ "on": false });
    Some(match READY.iter().position(|r| r.eq_ignore_ascii_case(name))? {
        0 => json!({
            "island": off, "switcher": off, "overview": off, "tiling": off,
            "taskbar": { "style": "off", "music": false, "margin": 0, "radius": 0, "height": 48, "icons": 24, "quick": false },
            "windows": {
                "borders": false, "titles": "off", "corners": "default", "fade": 100, "explorer": 100, "animate": false, "dim": 0,
                "accent": false, "lock": false,
            },
            "widgets": { "clock": off, "bars": off, "stats": off, "song": off, "games": off, "lyrics": off, "more": [] },
        }),
        1 => json!({
            "island": { "on": true, "show": "free" }, "switcher": { "on": true }, "overview": { "on": true }, "tiling": off,
            "taskbar": { "style": "dock", "music": false },
            "dock": { "color": "auto", "size": 52, "grow": 145, "hide": "covered", "tray": "corner" },
            "windows": {
                "borders": false, "titles": "off", "corners": "round", "fade": 100, "explorer": 100, "animate": true, "motion": "genie",
                "curve": "smooth", "dim": 0,
            },
        }),
        _ => json!({
            "island": { "on": true, "show": "free" }, "switcher": { "on": true }, "overview": { "on": true },
            "tiling": { "on": true, "gap": 10, "edge": 12, "layout": "halves", "preview": true },
            "taskbar": { "style": "dock", "music": false },
            "dock": { "color": "auto", "size": 44, "grow": 120, "hide": "edge", "tray": "corner" },
            "windows": {
                "borders": true, "titles": "off", "color": "auto", "corners": "round", "fade": 92, "explorer": 100, "animate": true,
                "motion": "smooth", "curve": "smooth", "dim": 0,
            },
        }),
    })
}

/// Those that came with RustPaper and that no own one replaces.
pub fn ready_names(config: &Config) -> Vec<&'static str> {
    READY.into_iter().filter(|r| !config.profiles.contains_key(*r)).collect()
}

pub fn find(config: &Config, name: &str) -> Option<Value> {
    let own = config.profiles.get(name);
    let alike = || config.profiles.iter().find(|p| p.0.to_lowercase() == name.to_lowercase()).map(|p| p.1);
    own.or_else(alike).cloned().or_else(|| ready(name))
}

/// These settings with a profile in them. It may be from another version or
/// written by hand: what is not understood is left out, as when settings are
/// read, and so is a wallpaper that is gone.
pub fn put(config: &Config, profile: &Value) -> Config {
    let Ok(old) = serde_json::to_value(config) else { return config.clone() };
    let changes: Vec<(&str, &String, &Value)> = PARTS
        .iter()
        .filter_map(|(s, _)| Some((*s, profile.get(*s)?.as_object()?)))
        .flat_map(|(s, keys)| keys.iter().map(move |(k, v)| (s, k, v)))
        .filter(|(s, k, _)| belongs(s, k) && old[*s].get(k).is_some())
        .collect();
    let set = |all: &mut Value, (section, key, value): (&str, &String, &Value)| {
        let place = &mut all[section][key.as_str()];
        match (place, value) {
            // A widget says only what is different.
            (Value::Object(old), Value::Object(new)) if section == "widgets" => old.extend(new.clone()),
            (place, value) => *place = value.clone(),
        }
    };
    let mut all = old.clone();
    changes.iter().for_each(|c| set(&mut all, *c));
    let mut new: Config = serde_json::from_value(all).unwrap_or_else(|_| {
        let mut good = old;
        for c in &changes {
            let mut tried = good.clone();
            set(&mut tried, *c);
            if serde_json::from_value::<Config>(tried.clone()).is_ok() {
                good = tried;
            } else {
                log::warn!("profile: {}.{} is not understood", c.0, c.1);
            }
        }
        serde_json::from_value(good).unwrap_or_else(|_| config.clone())
    });
    let w = &mut new.wallpaper;
    if w.default != config.wallpaper.default && source::resolve(&w.default).is_err() {
        w.default.clone_from(&config.wallpaper.default);
    }
    w.monitors.retain(|m, s| config.wallpaper.monitors.get(m) == Some(s) || source::resolve(s).is_ok());
    if !w.playing.is_empty() && w.playing != "*" && !w.playlists.contains_key(&w.playing) {
        w.playing.clone_from(&config.wallpaper.playing);
    }
    new
}

/// A wallpaper has a new place.
pub fn moved(profile: &mut Value, old: &str, new: &str) {
    let Some(w) = profile.get_mut("wallpaper").filter(|w| w.is_object()) else { return };
    let all = w.get("monitors").and_then(Value::as_object).map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
    for m in all {
        if w["monitors"][&m] == old {
            w["monitors"][&m] = new.into();
        }
    }
    if w.get("default").is_some_and(|d| d == old) {
        w["default"] = new.into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Bar, Corners, Hide};

    /// Something is different in every part.
    fn odd() -> Config {
        let mut c = Config::default();
        c.taskbar.style = Bar::Dock;
        c.dock.size = 70;
        c.dock.pins = vec!["mine".into()];
        c.windows.corners = Corners::Square;
        c.tiling.skip = vec![r"\\.\DISPLAY2".into()];
        c.widgets.clock.x = 10;
        c.look.tile = 300;
        c.look.colors = "wallpaper".into();
        c.wallpaper.library = vec!["a.mp4".into()];
        c.wallpaper.volume = 80;
        c.wallpaper.parallax = 40;
        c.keys.next = String::new();
        c.performance.max_fps = 144;
        c
    }

    #[test]
    fn holds_the_look_and_nothing_else() {
        let p = take(&odd());
        let mut parts: Vec<&str> = p.as_object().unwrap().keys().map(String::as_str).collect();
        parts.sort();
        assert_eq!(parts, ["curtain", "dock", "glass", "icons", "island", "look", "menu", "notes", "overview", "picker", "spaces", "switcher", "taskbar", "tiling", "wallpaper", "widgets", "windows"]);
        assert!(p["dock"].get("pins").is_none() && p["menu"].get("items").is_none() && p["look"].get("tile").is_none() && p["dock"]["size"] == 70);
        for key in ["library", "favorites", "playlists", "volume", "schedule", "clicks", "props", "started"] {
            assert!(p["wallpaper"].get(key).is_none(), "{key}");
        }
    }

    #[test]
    fn goes_there_and_back() {
        let (odd, usual) = (odd(), Config::default());
        let new = put(&usual, &take(&odd));
        assert_eq!((new.taskbar.style, new.dock.size, new.windows.corners, new.wallpaper.parallax), (Bar::Dock, 70, Corners::Square, 40));
        assert_eq!((&new.tiling, &new.widgets, new.look.colors.as_str()), (&odd.tiling, &odd.widgets, "wallpaper"));
        assert!(new.dock.pins.is_empty() && new.wallpaper.library.is_empty() && new.performance.max_fps != 144);
        let back = put(&new, &take(&usual));
        assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(&usual).unwrap());
    }

    #[test]
    fn survives_the_settings_file() {
        let mut c = odd();
        c.wallpaper.monitors.insert(r"\\.\DISPLAY1".into(), r"C:\a b\ü.mp4".into());
        let p = take(&c);
        c.profiles.insert("Abends \"spät\" = 1.5 😀".into(), p.clone());
        c.profiles.insert("a.b".into(), ready("Tiles").unwrap());
        let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!(back.profiles, c.profiles);
        assert_eq!(take(&back), p);
    }

    #[test]
    fn what_is_not_understood_is_left_out() {
        let mut c = odd();
        c.wallpaper.default = "now.mp4".into();
        let p = json!({
            "taskbar": { "style": "from-the-future", "opacity": 70, "height": -4 },
            "windows": { "titles": true, "fade": "much", "curve": "bounce", "unheard": 1 },
            "wallpaper": { "default": "Z:/gone.mp4", "monitors": { "x": "Z:/gone.mp4" }, "playing": "gone", "library": [], "volume": 0 },
            "performance": { "max_fps": 1 }, "keys": { "next": "A" }, "updates": 5, "dock": { "pins": [] }, "island": 7,
        });
        let new = put(&c, &p);
        assert_eq!((new.taskbar.style, new.taskbar.opacity, new.taskbar.height), (Bar::Dock, 70, c.taskbar.height));
        assert_eq!((new.windows.fade, new.windows.titles), (100, crate::config::Titles::Color));
        assert_eq!((new.wallpaper.default.as_str(), new.wallpaper.monitors.len(), new.wallpaper.playing.as_str()), ("now.mp4", 0, ""));
        assert_eq!((new.wallpaper.library.len(), new.wallpaper.volume, new.performance.max_fps, new.dock.pins.len()), (1, 80, 144, 1));
        assert_eq!(new.keys, c.keys);
        for junk in [json!(null), json!(3), json!([1]), json!({ "wallpaper": null })] {
            assert_eq!(serde_json::to_value(put(&c, &junk)).unwrap(), serde_json::to_value(&c).unwrap());
        }
    }

    #[test]
    fn the_ready_ones_are_sound() {
        let c = odd();
        for r in READY {
            let p = find(&c, &r.to_lowercase()).unwrap();
            assert!(p.get("wallpaper").is_none() && p.get("look").is_none());
            let new = put(&c, &p);
            assert_eq!(serde_json::to_value(&new.wallpaper).unwrap(), serde_json::to_value(&c.wallpaper).unwrap());
            // Everything it says is there, and was understood.
            let all = take(&new);
            for (section, keys) in p.as_object().unwrap() {
                for (key, value) in keys.as_object().unwrap() {
                    match value.as_object() {
                        Some(o) => o.iter().for_each(|(k, v)| assert_eq!(all[section][key][k], *v)),
                        None => assert_eq!(all[section][key], *value, "{r}: {section}.{key}"),
                    }
                }
            }
        }
        assert_eq!(put(&c, &ready("Dock").unwrap()).dock.hide, Hide::Covered);
        assert_eq!(put(&c, &ready("Plain Windows").unwrap()).widgets.clock.x, 10);
    }

    #[test]
    fn names_and_finds() {
        assert_eq!(name("  Work "), Some("Work".into()));
        assert_eq!(name(&"ü".repeat(40)), Some("ü".repeat(40)));
        for bad in ["", "  ", "a\nb", &"x".repeat(41)] {
            assert_eq!(name(bad), None);
        }
        let mut c = Config::default();
        assert_eq!(ready_names(&c).len(), 3);
        c.profiles.insert("Dock".into(), json!({ "own": true }));
        assert_eq!(find(&c, "dock"), Some(json!({ "own": true })));
        assert_eq!((ready_names(&c).len(), find(&c, "nothing")), (2, None));
    }

    #[test]
    fn follows_a_file_that_moved() {
        let mut p = json!({ "wallpaper": { "default": "a", "monitors": { "x": "a", "y": "b" } } });
        moved(&mut p, "a", "c");
        assert_eq!(p, json!({ "wallpaper": { "default": "c", "monitors": { "x": "c", "y": "b" } } }));
        let mut none = json!({ "dock": { "size": 5 } });
        moved(&mut none, "a", "c");
        assert_eq!(none, json!({ "dock": { "size": 5 } }));
        moved(&mut json!(7), "a", "c");
    }
}
