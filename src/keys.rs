//! Shortcuts written as text, like `Ctrl+Alt+Right`.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// Modifiers and key code, or nothing if it is not a usable shortcut.
pub fn parse(text: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let key = parts.pop()?;
    let mut mods = HOT_KEY_MODIFIERS(0);
    for p in parts {
        mods |= match p {
            "Ctrl" => MOD_CONTROL,
            "Alt" => MOD_ALT,
            "Shift" => MOD_SHIFT,
            "Win" => MOD_WIN,
            _ => return None,
        };
    }
    let number = |n: &str| n.parse::<u32>().ok().filter(|n| (1..=24).contains(n));
    let vk = match key {
        "Left" => VK_LEFT.0 as u32,
        "Right" => VK_RIGHT.0 as u32,
        "Up" => VK_UP.0 as u32,
        "Down" => VK_DOWN.0 as u32,
        "Space" => VK_SPACE.0 as u32,
        "PageUp" => VK_PRIOR.0 as u32,
        "PageDown" => VK_NEXT.0 as u32,
        "Home" => VK_HOME.0 as u32,
        "End" => VK_END.0 as u32,
        "Insert" => VK_INSERT.0 as u32,
        "Delete" => VK_DELETE.0 as u32,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => k.to_ascii_uppercase().as_bytes()[0] as u32,
        k => VK_F1.0 as u32 + number(k.strip_prefix('F')?)? - 1,
    };
    // A bare letter would be lost for typing.
    let alone = (VK_F1.0 as u32..=VK_F24.0 as u32).contains(&vk);
    (alone || mods.0 & (MOD_CONTROL | MOD_ALT | MOD_WIN).0 != 0).then_some((mods, vk))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_shortcuts() {
        assert_eq!(parse("Win+Alt+Right"), Some((MOD_WIN | MOD_ALT, 0x27)));
        assert_eq!(parse("Ctrl+m"), Some((MOD_CONTROL, 0x4D)));
        assert_eq!(parse("F13"), Some((HOT_KEY_MODIFIERS(0), 0x7C)));
        for bad in ["", "A", "Shift+A", "Ctrl+", "Ctrl+F25", "Ctrl+Ω", "Hyper+A"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn ours_do_not_get_in_each_others_way() {
        let all = serde_json::to_value(crate::config::Keys::default()).unwrap();
        let mut seen = std::collections::HashMap::new();
        for (name, keys) in all.as_object().unwrap().iter().filter(|k| k.1 != "") {
            let keys = keys.as_str().unwrap();
            assert!(parse(keys).is_some(), "{name}: {keys}");
            assert_eq!(seen.insert(keys, name), None, "{keys}");
        }
    }
}
