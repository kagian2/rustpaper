//! A short to-do list, shown in the open island. Typing `todo` and some words
//! in the Start menu adds to it. It is one small file on this PC.

use std::{path::PathBuf, sync::Mutex};

use crate::{config, island};

/// The id of the entry in the Start menu, before the words.
pub const TODO: &str = "todo:";
const MOST: usize = 50;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Task {
    pub text: String,
    #[serde(default)]
    pub done: bool,
}

static ALL: Mutex<Option<Vec<Task>>> = Mutex::new(None);

fn file() -> PathBuf {
    config::local_dir().join("todo.json")
}

fn change<T>(how: impl FnOnce(&mut Vec<Task>) -> T, save: bool) -> T {
    let mut all = ALL.lock().unwrap();
    let list = all.get_or_insert_with(|| std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default());
    let out = how(list);
    if save && !cfg!(test) {
        // A new file in its place, so a crash leaves one or the other.
        let (to, new) = (file(), file().with_extension("new"));
        let done = serde_json::to_vec(list).map_err(std::io::Error::other).and_then(|b| std::fs::write(&new, b)).and_then(|()| std::fs::rename(&new, to));
        if let Err(e) = done {
            log::warn!("to-do list: {e}");
        }
    }
    out
}

/// What is left to do comes first.
fn sort(all: &mut [Task]) {
    all.sort_by_key(|t| t.done);
}

pub fn list() -> Vec<Task> {
    change(|a| a.clone(), false)
}

pub fn add(text: &str) {
    let text: String = text.trim().chars().take(200).collect();
    if text.is_empty() {
        return;
    }
    change(|a| {
        a.insert(0, Task { text, done: false });
        sort(a);
        a.truncate(MOST);
    }, true);
    island::poke();
}

/// Done, or not after all.
pub fn tick(i: usize) {
    change(|a| {
        if let Some(t) = a.get_mut(i) {
            t.done = !t.done;
        }
        sort(a);
    }, true);
}

pub fn clear_done() {
    change(|a| a.retain(|t| !t.done), true);
}

/// The words after `todo`, if that is what was typed.
fn read(typed: &str) -> Option<&str> {
    let t = typed.trim();
    let (word, rest) = t.split_once(' ')?;
    ["todo", "to-do", "todo:"].iter().any(|w| word.eq_ignore_ascii_case(w)).then_some(rest.trim()).filter(|r| !r.is_empty())
}

pub fn offers(typed: &str) -> Option<(String, String)> {
    read(typed).map(|t| (format!("Add to your list: {t}"), format!("{TODO}{t}")))
}

/// Chosen in the Start menu. False if it is something else.
pub fn choose(id: &str) -> bool {
    id.strip_prefix(TODO).inspect(|t| add(t)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_list() {
        assert_eq!((read("todo buy milk"), read("ToDo: x"), read("todo"), read("today is")), (Some("buy milk"), Some("x"), None, None));
        *ALL.lock().unwrap() = Some(Vec::new());
        add("one");
        assert!(choose("todo:two") && !choose("timer:60"));
        tick(0);
        let all: Vec<_> = list().into_iter().map(|t| (t.text, t.done)).collect();
        assert_eq!(all, [("one".to_string(), false), ("two".to_string(), true)]);
        clear_done();
        tick(9);
        assert_eq!(list().len(), 1);
    }
}
