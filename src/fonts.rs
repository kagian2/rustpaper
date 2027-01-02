//! Another font: for everything RustPaper draws, and for Windows itself.
//!
//! Windows has no setting for its own font. It looks for "Segoe UI" in a list
//! of fonts, so with that name out of the list and another one put in its
//! place, most of Windows and its older programs use that. It is written for
//! all users, needs an administrator, and shows after the next sign-in.

use std::sync::{
    Mutex, RwLock,
    atomic::{AtomicU32, Ordering::SeqCst},
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use windows::Win32::{
    Foundation::ERROR_FILE_NOT_FOUND,
    Graphics::DirectWrite::*,
    System::Registry::*,
};
use windows_core::{HSTRING, PCWSTR, w};

use crate::config;

static OURS: RwLock<Option<HSTRING>> = RwLock::new(None);
static TURN: AtomicU32 = AtomicU32::new(0);

/// For everything of ours. Empty is the usual one. True if that is new.
pub fn configure(name: &str) -> bool {
    let new = Some(name.trim()).filter(|n| !n.is_empty()).map(HSTRING::from);
    let mut now = OURS.write().unwrap();
    let changed = *now != new;
    if changed {
        *now = new;
        TURN.fetch_add(1, SeqCst);
    }
    changed
}

/// The font to draw with instead of `usual`.
pub fn ours(usual: PCWSTR) -> HSTRING {
    OURS.read().unwrap().clone().unwrap_or_else(|| HSTRING::from_wide(unsafe { usual.as_wide() }))
}

/// All families, once the settings page wants them.
static ALL: Mutex<Option<Vec<String>>> = Mutex::new(None);

pub fn read_all() {
    crate::load::spawn(|| match families() {
        Ok(all) => {
            *ALL.lock().unwrap() = Some(all);
            crate::cmd::send(crate::cmd::Cmd::Report);
        }
        Err(e) => log::warn!("fonts: {e:#}"),
    });
}

fn families() -> Result<Vec<String>> {
    unsafe {
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut all = None;
        write.GetSystemFontCollection(&mut all, false)?;
        let all = all.context("no fonts")?;
        let mut out = Vec::new();
        for i in 0..all.GetFontFamilyCount() {
            let family = all.GetFontFamily(i)?;
            // Signs only, like Wingdings, cannot be read.
            let font = family.GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)?;
            if font.IsSymbolFont().as_bool() || !font.HasCharacter('a' as u32)?.as_bool() {
                continue;
            }
            let names = family.GetFamilyNames()?;
            let mut at = 0;
            let mut there = false.into();
            names.FindLocaleName(w!("en-us"), &mut at, &mut there)?;
            let at = if there.as_bool() { at } else { 0 };
            let mut text = vec![0u16; names.GetStringLength(at)? as usize + 1];
            names.GetString(at, &mut text)?;
            text.pop();
            out.push(String::from_utf16_lossy(&text));
        }
        out.sort_by_key(|n| n.to_lowercase());
        out.dedup();
        Ok(out)
    }
}

const FONTS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts";
const INSTEAD: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\FontSubstitutes";
/// The cuts of the font of Windows, as they come with every Windows 11. The
/// ones with signs and emoji stay, or buttons would be empty.
const CUTS: [(&str, &str); 13] = [
    ("Segoe UI (TrueType)", "segoeui.ttf"),
    ("Segoe UI Bold (TrueType)", "segoeuib.ttf"),
    ("Segoe UI Bold Italic (TrueType)", "segoeuiz.ttf"),
    ("Segoe UI Italic (TrueType)", "segoeuii.ttf"),
    ("Segoe UI Light (TrueType)", "segoeuil.ttf"),
    ("Segoe UI Light Italic (TrueType)", "seguili.ttf"),
    ("Segoe UI Semibold (TrueType)", "seguisb.ttf"),
    ("Segoe UI Semibold Italic (TrueType)", "seguisbi.ttf"),
    ("Segoe UI Semilight (TrueType)", "segoeuisl.ttf"),
    ("Segoe UI Semilight Italic (TrueType)", "seguisli.ttf"),
    ("Segoe UI Black (TrueType)", "seguibl.ttf"),
    ("Segoe UI Black Italic (TrueType)", "seguibli.ttf"),
    ("Segoe UI Variable (TrueType)", "SegUIVar.ttf"),
];
const NAME: &str = "Segoe UI";

/// Where the lists are. Tests have their own.
pub struct Place(pub HKEY, pub String);

impl Place {
    fn windows() -> Self {
        Self(HKEY_LOCAL_MACHINE, String::new())
    }

    pub fn get(&self, key: &str, name: &str) -> Result<Option<String>> {
        let mut text = [0u16; 512];
        let mut size = size_of_val(&text) as u32;
        let key = HSTRING::from(format!("{}{key}", self.1));
        let e = unsafe { RegGetValueW(self.0, &key, &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(text.as_mut_ptr() as _), Some(&mut size)) };
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        e.ok()?;
        Ok(Some(String::from_utf16_lossy(&text[..(size as usize / 2).saturating_sub(1)])))
    }

    pub fn put(&self, key: &str, name: &str, value: &str) -> Result<()> {
        let text: Vec<u16> = value.encode_utf16().chain([0]).collect();
        let key = HSTRING::from(format!("{}{key}", self.1));
        unsafe { RegSetKeyValueW(self.0, &key, &HSTRING::from(name), REG_SZ.0, Some(text.as_ptr() as _), text.len() as u32 * 2) }.ok()?;
        Ok(())
    }

    pub fn drop(&self, key: &str, name: &str) -> Result<()> {
        let key = HSTRING::from(format!("{}{key}", self.1));
        let e = unsafe { RegDeleteKeyValueW(self.0, &key, &HSTRING::from(name)) };
        if e != ERROR_FILE_NOT_FOUND {
            e.ok()?;
        }
        Ok(())
    }

    /// The font of Windows, if it is another one than usual.
    fn now(&self) -> Option<String> {
        self.get(INSTEAD, NAME).ok().flatten().filter(|n| !n.is_empty())
    }

    fn set(&self, font: &str) -> Result<()> {
        // First the other name: there is never a moment without any font.
        self.put(INSTEAD, NAME, font)?;
        for (cut, _) in CUTS {
            // One that is not there has nothing to give up.
            if self.get(FONTS, cut)?.is_some() {
                self.put(FONTS, cut, "")?;
            }
        }
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        for (cut, file) in CUTS {
            if self.get(FONTS, cut)?.is_some_and(|f| f.is_empty()) {
                self.put(FONTS, cut, file)?;
            }
        }
        self.drop(INSTEAD, NAME)
    }
}

/// Use this font in Windows, or its own again if there is none.
pub fn set_system(font: &str) -> Result<()> {
    let p = Place::windows();
    if font.is_empty() {
        return if p.now().is_some() { p.restore().context("Windows did not allow it. RustPaper has to run as administrator for this") } else { Ok(()) };
    }
    ensure!(families()?.iter().any(|f| f == font), "{font} is not installed");
    ensure!(font != NAME && !font.starts_with("Segoe UI"), "that is the usual one");
    p.set(font).context("Windows did not allow it. RustPaper has to run as administrator for this")
}

pub fn report(c: &config::Look) -> Value {
    json!({ "all": *ALL.lock().unwrap(), "system": Place::windows().now(), "ours": c.font })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_gets_its_font_back() {
        let p = Place(HKEY_CURRENT_USER, r"Software\RustPaperTest\".into());
        let all = || CUTS.map(|c| p.get(FONTS, c.0).unwrap());
        // Without the last one, as on Windows 10.
        for (cut, file) in &CUTS[..12] {
            p.put(FONTS, cut, file).unwrap();
        }
        p.put(FONTS, "Segoe UI Emoji (TrueType)", "seguiemj.ttf").unwrap();
        let before = all();
        assert_eq!(p.now(), None);
        p.set("Inter").unwrap();
        assert_eq!((p.now().as_deref(), all()[0].as_deref(), all()[12].clone()), (Some("Inter"), Some(""), None));
        // Another one on top, and back to the first of all.
        p.set("Verdana").unwrap();
        p.restore().unwrap();
        assert_eq!((p.now(), all()), (None, before));
        assert_eq!(p.get(FONTS, "Segoe UI Emoji (TrueType)").unwrap().as_deref(), Some("seguiemj.ttf"));
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, w!(r"Software\RustPaperTest")) }.ok().unwrap();
    }

    /// Only looks: our list is what this Windows has.
    #[test]
    fn the_list_is_that_of_windows() {
        let p = Place::windows();
        if p.now().is_none() {
            for (cut, file) in CUTS {
                if let Some(f) = p.get(FONTS, cut).unwrap() {
                    assert!(f.eq_ignore_ascii_case(file), "{cut}: {f}");
                }
            }
        }
        let all = families().unwrap();
        assert!(all.contains(&"Arial".to_string()) && !all.contains(&"Wingdings".to_string()));
    }
}
