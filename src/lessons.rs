//! Mistakes the agent made, kept between sessions so it stops repeating them.
//!
//! When something goes wrong in a recognisable way (clicks on a named
//! element that changed nothing, `done` said before the task showed on
//! screen, a click aimed at the wrong element), a short note is recorded
//! against the app it happened in. The same mistake again raises its count.
//! The most frequent and recent notes go into the next session's prompt.
//! The file is `lessons.json` next to the config; delete it to start over.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lesson {
    /// The app in front when it happened ("" when unknown).
    pub app: String,
    /// What to do differently, written to the model.
    pub note: String,
    /// How many times this happened.
    pub count: u32,
    /// Unix seconds of the last time.
    pub last: u64,
}

/// A recognisable mistake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mistake {
    /// Clicks on this element changed nothing, twice.
    DeadClick { target: String },
    /// A click aimed at this element landed on something else.
    Misaimed { target: String },
    /// `done` was said while the last step was doubtful.
    EarlyDone,
}

impl Mistake {
    fn note(&self) -> String {
        match self {
            Mistake::DeadClick { target } => format!(
                "Clicking \u{201c}{target}\u{201d} has done nothing before: check it is enabled and visible, or use \
                 its keyboard shortcut or menu item instead of clicking it again."
            ),
            Mistake::Misaimed { target } => format!(
                "Your point for \u{201c}{target}\u{201d} has been off before: give its exact label in target and aim \
                 at the middle of it."
            ),
            Mistake::EarlyDone => {
                "You have called done too early here: before done, see the result on screen (the sent message, \
                 the open page)."
                    .into()
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct Lessons {
    list: Vec<Lesson>,
    path: Option<PathBuf>,
}

impl Lessons {
    /// Kept at most; the least used and oldest go first.
    const KEEP: usize = 60;
    /// Given to the model at most.
    const SHOW: usize = 8;

    pub fn file() -> PathBuf {
        crate::config::Config::dir().join("lessons.json")
    }

    /// Read from `path` (missing or broken file: start empty).
    pub fn load(path: &Path) -> Self {
        let list = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<Lesson>>(&t).ok())
            .unwrap_or_default();
        Self { list, path: Some(path.to_path_buf()) }
    }

    /// Note a mistake in `app` at `now` (unix seconds) and save.
    pub fn record(&mut self, app: &str, mistake: &Mistake, now: u64) {
        let note = mistake.note();
        match self.list.iter_mut().find(|l| l.app == app && l.note == note) {
            Some(l) => {
                l.count += 1;
                l.last = now;
            }
            None => self.list.push(Lesson { app: app.to_string(), note, count: 1, last: now }),
        }
        if self.list.len() > Self::KEEP {
            self.list.sort_by(|a, b| b.count.cmp(&a.count).then(b.last.cmp(&a.last)));
            self.list.truncate(Self::KEEP);
        }
        log::info!("lessons: {mistake:?} in {app:?}");
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match serde_json::to_string_pretty(&self.list) {
            Ok(t) => {
                if let Err(e) = std::fs::write(path, t) {
                    log::warn!("lessons: can't save {}: {e}", path.display());
                }
            }
            Err(e) => log::warn!("lessons: {e}"),
        }
    }

    /// The prompt section: the most repeated and recent lessons.
    pub fn prompt(&self) -> String {
        if self.list.is_empty() {
            return String::new();
        }
        let mut list: Vec<&Lesson> = self.list.iter().collect();
        list.sort_by(|a, b| b.count.cmp(&a.count).then(b.last.cmp(&a.last)));
        let mut s = String::from("\n\nLessons from earlier sessions (mistakes not to repeat):\n");
        for l in list.into_iter().take(Self::SHOW) {
            let at = if l.app.is_empty() { String::new() } else { format!("In {}: ", l.app) };
            let times = if l.count > 1 { format!(" ({} times)", l.count) } else { String::new() };
            s.push_str(&format!("- {at}{}{times}\n", l.note));
        }
        s
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Record a mistake in the app in front, in the lessons file.
pub fn note(mistake: Mistake) {
    // Tests must never write into the user's real lessons.
    if cfg!(test) {
        return;
    }
    let app = crate::apps::front().unwrap_or_default();
    Lessons::load(&Lessons::file()).record(&app, &mistake, now());
}

/// The lessons section for a system prompt.
pub fn prompt() -> String {
    Lessons::load(&Lessons::file()).prompt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("osd-lessons-{}-{name}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn a_repeated_mistake_counts_up_and_survives_a_restart() {
        let path = temp("repeat");
        let mut l = Lessons::load(&path);
        assert_eq!(l.prompt(), "", "nothing learned yet: nothing in the prompt");
        let dead = Mistake::DeadClick { target: "Polish".into() };
        l.record("Google Chrome", &dead, 100);
        l.record("Google Chrome", &dead, 200);
        l.record("Mail", &Mistake::EarlyDone, 150);
        let again = Lessons::load(&path);
        assert_eq!(again.list.len(), 2);
        let p = again.prompt();
        let chrome = p.find("In Google Chrome: Clicking “Polish”").expect("the dead click is noted");
        assert!(p.contains("(2 times)"));
        assert!(chrome < p.find("In Mail:").unwrap(), "the most repeated first");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_prompt_and_the_file_stay_small() {
        let path = temp("small");
        let mut l = Lessons::load(&path);
        for i in 0..100 {
            l.record("App", &Mistake::Misaimed { target: format!("Button {i}") }, i);
        }
        l.record("App", &Mistake::Misaimed { target: "Button 3".into() }, 500);
        assert!(l.list.len() <= Lessons::KEEP);
        let p = l.prompt();
        assert_eq!(p.matches("\n- ").count(), Lessons::SHOW);
        assert!(p.contains("“Button 3”"), "a repeated one is kept and shown");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_broken_file_starts_empty() {
        let path = temp("broken");
        std::fs::write(&path, "not json").unwrap();
        assert!(Lessons::load(&path).list.is_empty());
        let _ = std::fs::remove_file(&path);
    }
}
