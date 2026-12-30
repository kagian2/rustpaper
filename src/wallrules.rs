//! Wallpapers that belong to a program: while it runs, its wallpaper is shown
//! or all of them pause. What the user chose is never changed for that, so
//! everything is as before once the program is gone.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use windows::Win32::{Foundation::CloseHandle, System::Diagnostics::ToolHelp::*};

use crate::config::Rule;

/// How often to look for programs. Windows does not tell without an
/// administrator's rights.
const EVERY: Duration = Duration::from_secs(5);

/// What a rule asks for while its program runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Wish {
    Show(String),
    Pause,
}

/// The file name alone, in lower case.
fn plain(app: &str) -> String {
    app.rsplit(['\\', '/']).next().unwrap_or(app).trim().to_lowercase()
}

/// The first rule whose program runs wins. One with a wallpaper that is gone
/// is passed over.
fn decide(rules: &[Rule], running: &HashSet<String>, usable: impl Fn(&str) -> bool) -> Option<(String, Wish)> {
    rules.iter().find_map(|r| {
        let app = plain(&r.app);
        let wish = match r.wallpaper.trim() {
            "" => return None,
            _ if !running.contains(&app) => return None,
            "pause" => Wish::Pause,
            w if usable(w) => Wish::Show(w.into()),
            _ => return None,
        };
        Some((app, wish))
    })
}

#[derive(Default)]
pub struct Watch {
    /// The rules as of the last look, and when that was.
    rules: Vec<Rule>,
    looked: Option<Instant>,
    now: Option<(String, Wish)>,
    /// The user picked something else meanwhile. That holds until the
    /// programs change.
    waived: bool,
}

impl Watch {
    /// Look at what runs if it is time to. True if something else holds now.
    pub fn look(&mut self, all: &[Rule], now: Instant, running: impl FnOnce() -> Option<HashSet<String>>, usable: impl Fn(&str) -> bool) -> bool {
        if !all.iter().any(|r| !r.wallpaper.is_empty()) && self.rules.is_empty() {
            return false;
        }
        let ours = all.iter().filter(|r| !r.wallpaper.is_empty());
        let same = ours.clone().eq(&self.rules);
        if same && self.looked.is_some_and(|t| now.duration_since(t) < EVERY) {
            return false;
        }
        if !same {
            self.rules = ours.cloned().collect();
        }
        self.looked = Some(now);
        let new = if self.rules.is_empty() {
            None
        } else {
            // Without an answer everything stays the way it is.
            let Some(running) = running() else { return false };
            decide(&self.rules, &running, usable)
        };
        if new == self.now {
            return false;
        }
        self.now = new;
        self.waived = false;
        true
    }

    fn wish(&self) -> Option<&Wish> {
        self.now.as_ref().filter(|_| !self.waived).map(|n| &n.1)
    }

    /// The wallpaper to show instead of the user's.
    pub fn shows(&self) -> Option<&str> {
        match self.wish()? {
            Wish::Show(w) => Some(w),
            Wish::Pause => None,
        }
    }

    pub fn pauses(&self) -> bool {
        self.wish() == Some(&Wish::Pause)
    }

    /// The program that something is different for.
    pub fn app(&self) -> Option<&str> {
        self.wish()?;
        self.now.as_ref().map(|n| n.0.as_str())
    }

    /// The user picked a wallpaper by hand, and wants to see it.
    pub fn waive(&mut self) {
        self.waived = self.shows().is_some() || self.waived;
    }
}

/// The file names of everything that runs, in lower case. No program is
/// opened for that.
pub fn running() -> Option<HashSet<String>> {
    let mut all = HashSet::new();
    unsafe {
        let shot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut p = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(shot, &mut p).is_ok();
        while more {
            let n = p.szExeFile.iter().position(|&c| c == 0).unwrap_or(p.szExeFile.len());
            all.insert(String::from_utf16_lossy(&p.szExeFile[..n]).to_lowercase());
            more = Process32NextW(shot, &mut p).is_ok();
        }
        let _ = CloseHandle(shot);
    }
    (!all.is_empty()).then_some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(app: &str, wallpaper: &str) -> Rule {
        Rule { app: app.into(), wallpaper: wallpaper.into(), ..Default::default() }
    }

    fn set(names: &[&str]) -> Option<HashSet<String>> {
        Some(names.iter().map(|n| n.to_string()).collect())
    }

    #[test]
    fn the_first_rule_that_fits_wins() {
        let all = [rule("a.exe", ""), rule("Game.EXE", "gone.mp4"), rule(r"C:\x\game.exe", "sea.mp4"), rule("b.exe", "pause")];
        let ask = |names: &[&str]| decide(&all, &set(names).unwrap(), |w| w != "gone.mp4").map(|d| d.1);
        assert_eq!(ask(&["a.exe"]), None);
        assert_eq!(ask(&["b.exe", "game.exe"]), Some(Wish::Show("sea.mp4".into())));
        assert_eq!(ask(&["b.exe"]), Some(Wish::Pause));
        assert_eq!(ask(&["notgame.exe"]), None);
    }

    #[test]
    fn comes_and_goes_with_the_program() {
        let (mut w, t) = (Watch::default(), Instant::now());
        let all = [rule("game.exe", "sea.mp4")];
        let at = |s| t + Duration::from_secs(s);
        assert!(!w.look(&all, at(0), || set(&["x.exe"]), |_| true));
        // Not asked again before it is time.
        assert!(!w.look(&all, at(4), || panic!(), |_| true));
        assert!(w.look(&all, at(5), || set(&["game.exe"]), |_| true));
        assert_eq!((w.shows(), w.app(), w.pauses()), (Some("sea.mp4"), Some("game.exe"), false));
        // Windows did not answer.
        assert!(!w.look(&all, at(10), || None, |_| true));
        assert_eq!(w.shows(), Some("sea.mp4"));
        assert!(w.look(&all, at(15), || set(&["x.exe"]), |_| true));
        assert_eq!(w.shows(), None);
    }

    #[test]
    fn nothing_is_asked_without_a_rule() {
        let (mut w, t) = (Watch::default(), Instant::now());
        let float = Rule { float: true, ..rule("a.exe", "") };
        assert!(!w.look(&[float.clone()], t, || panic!(), |_| true));
        // The last rule goes while it holds, at once.
        assert!(w.look(&[rule("a.exe", "pause")], t, || set(&["a.exe"]), |_| true));
        assert!(w.pauses());
        assert!(w.look(&[float], t, || panic!(), |_| true));
        assert!(!w.pauses() && w.app().is_none());
        assert!(!w.look(&[], t, || panic!(), |_| true));
    }

    #[test]
    fn a_pick_by_hand_holds_until_the_programs_change() {
        let (mut w, t) = (Watch::default(), Instant::now());
        let all = [rule("a.exe", "a.mp4"), rule("b.exe", "b.mp4")];
        let at = |s| t + Duration::from_secs(s);
        w.look(&all, at(0), || set(&["a.exe", "b.exe"]), |_| true);
        w.waive();
        assert_eq!(w.shows(), None);
        assert!(!w.look(&all, at(5), || set(&["a.exe", "b.exe"]), |_| true));
        assert_eq!(w.shows(), None);
        assert!(w.look(&all, at(10), || set(&["b.exe"]), |_| true));
        assert_eq!(w.shows(), Some("b.mp4"));
        // With nothing to waive, the next one still counts.
        assert!(w.look(&all, at(15), || set(&[]), |_| true));
        w.waive();
        assert!(w.look(&all, at(20), || set(&["a.exe"]), |_| true));
        assert_eq!(w.shows(), Some("a.mp4"));
    }

    #[test]
    fn finds_this_program() {
        let me = std::env::current_exe().unwrap();
        assert!(running().unwrap().contains(&me.file_name().unwrap().to_string_lossy().to_lowercase()));
    }

    #[test]
    #[ignore]
    fn cost_of_a_look() {
        let began = Instant::now();
        let n = (0..100).map(|_| running().unwrap().len()).max().unwrap();
        println!("{n} names, {:.0} us each", began.elapsed().as_secs_f64() * 1e4);
    }
}
