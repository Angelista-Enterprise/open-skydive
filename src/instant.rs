//! Instant commands: a short list of exact phrasings ("scroll down",
//! "next tab", "zoom in", "go back", "again") run at once, without a model
//! call. Anything longer or looser ("scroll down to the comments", "go back
//! to the inbox") is a task and goes to the model as before.
//!
//! Only used while the agent is idle and not in a live call: during a task
//! or a call the model is already acting, and doing it here too would do
//! it twice.

use std::time::{Duration, Instant};

/// How long "again" / "a little more" refer to the last instant command.
pub const REPEAT_WINDOW: Duration = Duration::from_secs(15);

/// Scroll steps (lines). A page is most of a window, so a little context stays.
const STEP: i32 = 8;
const LITTLE: i32 = 3;
const LOT: i32 = 25;
const PAGE: i32 = 18;
const MAX_LINES: i32 = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// Scroll by `lines`: positive = down.
    Scroll(i32),
    /// One key chord, as `control::key_combo` takes it.
    Key(&'static str),
    /// A chord the user named ("press cmd shift t").
    Press(String),
    /// Open an app by the name the user said (the agent checks that it's
    /// installed; if not, the phrase goes to the model).
    Open(String),
    /// Open a web address the user said ("open github.com"), already an https link.
    Link(String),
    /// A web address in the browser the user named ("open github.com in Google Chrome").
    LinkIn(String, String),
    /// Click where the pointer is: "left" or "right", once or twice.
    Click { button: &'static str, count: u32 },
    /// Type this text where the focus is.
    Type(String),
}

impl Cmd {
    /// What the feed says it did.
    pub fn describe(&self) -> String {
        match self {
            Cmd::Scroll(l) if *l > 0 => format!("scrolled down {l} lines"),
            Cmd::Scroll(l) => format!("scrolled up {} lines", -l),
            Cmd::Key(k) => format!("pressed {k}"),
            Cmd::Press(k) => format!("pressed {k}"),
            Cmd::Open(a) => format!("opened {a}"),
            Cmd::Link(u) => format!("opened {}", u.trim_start_matches("https://")),
            Cmd::LinkIn(u, b) => format!("opened {} in {b}", u.trim_start_matches("https://")),
            Cmd::Click { button: "right", .. } => "right-clicked at the pointer".into(),
            Cmd::Click { count: 2, .. } => "double-clicked at the pointer".into(),
            Cmd::Click { .. } => "clicked at the pointer".into(),
            Cmd::Type(t) => format!("typed \u{201c}{t}\u{201d}"),
        }
    }
}

/// The instant command `text` asks for, or None (send it to the model).
/// `front` is the app in front: page shortcuts (back, reload, find…) mean
/// something else outside a browser, so they only run in one. `last` is the
/// last instant command and when it ran, for "again" and "a little more".
pub fn parse(text: &str, front: Option<&str>, last: Option<(Instant, &Cmd)>) -> Option<Cmd> {
    let t = clean(text);
    if t.is_empty() {
        return None;
    }
    let recent = last.filter(|(at, _)| at.elapsed() <= REPEAT_WINDOW).map(|(_, c)| c);
    match t.as_str() {
        "again" | "do that again" | "do it again" | "once more" | "one more time" | "same again" => {
            return recent.cloned();
        }
        "a little more" | "a bit more" | "a little bit more" | "little more" | "bit more" => {
            return match recent {
                Some(Cmd::Scroll(l)) => Some(Cmd::Scroll(l.signum() * (l.abs() / 2).max(1))),
                _ => None,
            };
        }
        "more" | "keep going" | "keep scrolling" | "further" => {
            return match recent {
                Some(c @ Cmd::Scroll(_)) => Some(c.clone()),
                _ => None,
            };
        }
        _ => {}
    }
    if let Some(c) = scroll(&t).or_else(|| link(text)) {
        return Some(c);
    }
    if let Some(c) = press(&t).or_else(|| open(&t)).or_else(|| click(&t)).or_else(|| typed(text)) {
        return Some(c);
    }
    let key = match t.as_str() {
        "next tab" | "go to the next tab" | "switch to the next tab" => "ctrl+tab",
        "previous tab" | "prev tab" | "go to the previous tab" | "switch to the previous tab" => "ctrl+shift+tab",
        "zoom in" => os("cmd+=", "ctrl+="),
        "zoom out" => os("cmd+-", "ctrl+-"),
        "reset zoom" | "actual size" => os("cmd+0", "ctrl+0"),
        "undo" | "undo that" | "undo it" => os("cmd+z", "ctrl+z"),
        _ => return browser_key(&t, front).map(Cmd::Key),
    };
    Some(Cmd::Key(key))
}

/// The chord for this OS: macOS uses cmd, Linux and Windows ctrl (alt+arrows
/// for back and forward).
const fn os(mac: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") { mac } else { other }
}

/// Page shortcuts, only when a browser is in front.
fn browser_key(t: &str, front: Option<&str>) -> Option<&'static str> {
    let key = match t {
        "back" | "go back" | "go back a page" | "previous page" => os("cmd+[", "alt+left"),
        "go forward" | "forward a page" => os("cmd+]", "alt+right"),
        "reload" | "refresh" | "reload the page" | "refresh the page" | "reload this page" | "refresh this page" => {
            os("cmd+r", "ctrl+r")
        }
        "new tab" | "open a new tab" | "open new tab" => os("cmd+t", "ctrl+t"),
        "close tab" | "close this tab" | "close the tab" => os("cmd+w", "ctrl+w"),
        "reopen tab" | "reopen closed tab" | "reopen the closed tab" | "reopen the last tab" | "bring back the tab" => {
            os("cmd+shift+t", "ctrl+shift+t")
        }
        "address bar" | "go to the address bar" | "focus the address bar" | "select the address bar" => os("cmd+l", "ctrl+l"),
        "find" | "find on page" | "find on this page" | "open find" | "search this page" | "search the page" => {
            os("cmd+f", "ctrl+f")
        }
        "scroll to the top" | "go to the top" | "top of the page" | "back to the top" => os("cmd+up", "ctrl+home"),
        "scroll to the bottom" | "go to the bottom" | "bottom of the page" => os("cmd+down", "ctrl+end"),
        _ => return None,
    };
    front.is_some_and(crate::apps::is_browser).then_some(key)
}

fn scroll(t: &str) -> Option<Cmd> {
    let words: Vec<&str> = t.split(' ').collect();
    let (dir, rest) = match words.as_slice() {
        ["page", "down"] => return Some(Cmd::Scroll(PAGE)),
        ["page", "up"] => return Some(Cmd::Scroll(-PAGE)),
        ["scroll" | "go" | "move", d, rest @ ..] if matches!(*d, "up" | "down") => (*d, rest),
        _ => return None,
    };
    let sign = if dir == "down" { 1 } else { -1 };
    // "go up" alone is not a scroll ("go up a level" in a folder…).
    if words[0] != "scroll" && !rest.iter().any(|w| is_page(w)) {
        return None;
    }
    let lines = match rest {
        [] | ["more"] => STEP,
        ["a", "little"] | ["a", "bit"] | ["a", "little", "bit"] | ["slightly"] => LITTLE,
        ["a", "lot"] => LOT,
        ["by", rest @ ..] => return scroll(&format!("scroll {dir} {}", rest.join(" "))),
        [n] | [n, "times" | "notches" | "steps"] => count(n)? * 3,
        [n, "lines" | "line"] => count(n)?,
        ["half", "a", unit] | ["half", unit] if is_page(unit) => PAGE / 2,
        [n, unit] | [n, "full" | "whole", unit] if is_page(unit) => count(n)? * PAGE,
        _ => return None,
    };
    Some(Cmd::Scroll(sign * lines.clamp(1, MAX_LINES)))
}

/// "press cmd shift t", "hit escape", "press enter": a chord the combo
/// parser knows, at most four keys.
fn press(t: &str) -> Option<Cmd> {
    let rest = t.strip_prefix("press ").or_else(|| t.strip_prefix("hit "))?;
    let rest = rest.strip_prefix("the ").unwrap_or(rest);
    let rest = rest.strip_suffix(" key").unwrap_or(rest);
    let keys: Vec<&str> = rest.split([' ', '+']).filter(|k| !k.is_empty() && *k != "plus").collect();
    if keys.is_empty() || keys.len() > 4 {
        return None;
    }
    let combo = keys.join("+");
    crate::control::parse_combo(&combo).ok()?;
    Some(Cmd::Press(combo))
}

/// "open slack", "launch notes": one to three words, nothing that makes
/// it a task ("open the settings and turn on dark mode").
fn open(t: &str) -> Option<Cmd> {
    let name = ["open ", "launch ", "start "].iter().find_map(|p| t.strip_prefix(p))?;
    let words: Vec<&str> = name.split(' ').collect();
    const TASKY: &[&str] = &["and", "then", "to", "in", "on", "for", "with", "from", "a", "an", "new", "it", "that", "this"];
    // An address or path is not an app name (web links are handled by `link`).
    if words.is_empty() || words.len() > 3 || words.iter().any(|w| TASKY.contains(w)) || name.contains([':', '/']) {
        return None;
    }
    Some(Cmd::Open(name.to_string()))
}

/// "open github.com", "go to x.com/home", "visit news.ycombinator.com": a
/// web address said outright, with a real top-level domain. Read from the
/// text as typed, since paths are case-sensitive.
fn link(text: &str) -> Option<Cmd> {
    let t = text.trim().trim_end_matches(['!', '?', ' ']);
    let t = t.strip_suffix('.').unwrap_or(t);
    let lower = t.to_ascii_lowercase();
    let lower = lower.strip_prefix("please ").unwrap_or(&lower);
    let t = &t[t.len() - lower.len()..];
    let found = app_link_task(lower, t).or_else(|| folder_task(lower, t)).or_else(|| settings_pane(lower));
    if let Some(l) = found.or_else(|| site_search(t)) {
        return Some(Cmd::Link(l));
    }
    let n = ["open ", "go to ", "visit ", "navigate to ", "load "].iter().find(|p| lower.starts_with(**p))?.len();
    let name = t[n..].trim();
    // "github.com in Google Chrome": a browser named after the address, and nothing more. "in Chrome and click …" is a
    // task for the model.
    let only_a_name = |app: &str| app.split(' ').count() <= 3 && app.split(' ').all(|w| !matches!(w, "and" | "then") && w.chars().all(char::is_alphanumeric));
    if let Some((url, app)) = name.rsplit_once(" in ")
        && !url.contains(char::is_whitespace)
        && only_a_name(app)
        && crate::apps::is_browser(app)
    {
        return crate::links::web_link(url).map(|u| Cmd::LinkIn(u, app.to_string()));
    }
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    crate::links::web_link(name).map(Cmd::Link)
}

/// "open spotify:track:x in Spotify", "play Corner Piece by Mira Bakker (spotify:track:x)": a task that only opens one
/// app link, the words around it a name for people. A word that asks for more ("and add it to my list") is for the model.
fn app_link_task(lower: &str, t: &str) -> Option<String> {
    const MORE: &[&str] = &["and", "then", "add", "share", "save", "queue", "playlist", "send"];
    if !["open ", "play "].iter().any(|p| lower.starts_with(p)) || lower.split(' ').any(|w| MORE.contains(&w)) {
        return None;
    }
    let mut links = t.split_whitespace().map(|w| w.trim_matches(['(', ')', ',', '[', ']', '"'])).filter(|w| crate::links::app_link(w));
    let first = links.next()?;
    links.next().is_none().then(|| first.to_string())
}

/// "open ~/Downloads", "open Finder and navigate to ~/Downloads": a file or folder that exists, opened by the Mac
/// (a folder in Finder). Words other than these few make it a task for the model.
fn folder_task(lower: &str, t: &str) -> Option<String> {
    const PLAIN: &[&str] = &["open", "show", "finder", "and", "navigate", "go", "to", "the", "folder", "in", "my"];
    if !["open ", "show "].iter().any(|p| lower.starts_with(p)) {
        return None;
    }
    let is_path = |w: &str| w.starts_with("~/") || w.starts_with('/');
    let mut paths = t.split_whitespace().filter(|w| is_path(w));
    let path = paths.next()?;
    if paths.next().is_some() || !lower.split_whitespace().all(|w| is_path(w) || PLAIN.contains(&w)) {
        return None;
    }
    let home = std::env::var("HOME").ok()?;
    let full = path.strip_prefix("~").map_or(path.to_string(), |rest| format!("{home}{rest}"));
    std::path::Path::new(&full).exists().then_some(full)
}

/// "search YouTube for lofi music", "search Google Maps for Amsterdam Centraal": the site's own results page, with
/// no model (a small model dropped the search words from its task, bench 2026-12-19).
fn site_search(t: &str) -> Option<String> {
    const SITES: &[(&str, &str)] = &[
        ("youtube", "https://www.youtube.com/results?search_query="),
        ("google maps", "https://www.google.com/maps/search/"),
        ("maps", "https://www.google.com/maps/search/"),
        ("google", "https://www.google.com/search?q="),
        ("wikipedia", "https://en.wikipedia.org/wiki/Special:Search?search="),
    ];
    let lower = t.to_ascii_lowercase();
    let rest = lower.strip_prefix("search ")?;
    let rest = rest.strip_prefix("on ").unwrap_or(rest);
    let (site, base) = SITES.iter().find(|(s, _)| rest.starts_with(&format!("{s} for ")))?;
    let query = t[t.len() - rest.len() + site.len() + " for ".len()..].trim();
    let words: Vec<&str> = query.split_whitespace().collect();
    (!words.is_empty()).then(|| format!("{base}{}", words.iter().map(|w| percent_encoding::utf8_percent_encode(w, percent_encoding::NON_ALPHANUMERIC).to_string()).collect::<Vec<_>>().join("+")))
}

/// A System Settings pane by its name: "open the Wi-Fi settings", "open Bluetooth settings". Its own link opens it
/// in one step; a small model lost its way clicking through the sidebar (19 turns, bench 2026-12-19).
pub const SETTINGS: &str = "x-apple.systempreferences:";
fn settings_pane(lower: &str) -> Option<String> {
    const PANES: &[(&[&str], &str)] = &[
        (&["wi-fi", "wifi"], "com.apple.wifi-settings-extension"),
        (&["bluetooth"], "com.apple.BluetoothSettings"),
        (&["sound"], "com.apple.Sound-Settings.extension"),
        (&["display", "displays"], "com.apple.Displays-Settings.extension"),
        (&["network"], "com.apple.Network-Settings.extension"),
        (&["battery"], "com.apple.Battery-Settings.extension"),
        (&["notification", "notifications"], "com.apple.Notifications-Settings.extension"),
        (&["keyboard"], "com.apple.Keyboard-Settings.extension"),
        (&["appearance"], "com.apple.Appearance-Settings.extension"),
    ];
    let rest = ["open ", "show ", "go to "].iter().find_map(|p| lower.strip_prefix(p))?;
    let rest = rest.strip_prefix("the ").or_else(|| rest.strip_prefix("my ")).unwrap_or(rest);
    // "System Settings > Network > Wi-Fi" (a 4B model's way, 2026-12-19): the last step is the pane.
    let path = ["system settings >", "system preferences >"].iter().find_map(|p| rest.strip_prefix(p));
    let name = match path {
        Some(p) => p.rsplit('>').next()?,
        None => [" settings", " preferences", " settings pane"].iter().find_map(|s| rest.strip_suffix(s))?,
    };
    let (_, id) = PANES.iter().find(|(names, _)| names.contains(&name.trim()))?;
    Some(format!("{SETTINGS}{id}"))
}

/// "click", "click here", "double click", "right click" at the pointer.
fn click(t: &str) -> Option<Cmd> {
    let t = ["here", "there", "it", "that"].iter().fold(t.to_string(), |t, w| {
        t.strip_suffix(&format!(" {w}")).map(str::to_string).unwrap_or(t)
    });
    match t.replace('-', " ").as_str() {
        "click" | "left click" => Some(Cmd::Click { button: "left", count: 1 }),
        "double click" => Some(Cmd::Click { button: "left", count: 2 }),
        "right click" => Some(Cmd::Click { button: "right", count: 1 }),
        _ => None,
    }
}

/// "type hello world", "type \"Thanks!\"": the text as said (case kept).
/// "type a reply to Anna" asks for writing, not these words: the model.
fn typed(text: &str) -> Option<Cmd> {
    let raw = text.trim();
    let lower = raw.to_lowercase();
    let start = ["please type ", "type "].iter().find_map(|p| lower.starts_with(p).then_some(p.len()))?;
    let rest = raw[start..].trim();
    let quoted = rest.len() >= 2
        && ((rest.starts_with('"') && rest.ends_with('"')) || (rest.starts_with('\u{201c}') && rest.ends_with('\u{201d}')));
    let words = if quoted {
        rest.trim_matches(|c| c == '"' || c == '\u{201c}' || c == '\u{201d}').to_string()
    } else {
        let first = rest.split_whitespace().next().unwrap_or("").to_lowercase();
        if matches!(first.as_str(), "a" | "an" | "the" | "my" | "some" | "out" | "up" | "in" | "into" | "it" | "this" | "that") {
            return None;
        }
        // "type hello and press enter", "type hi in the search box": a task
        // with words to type in it, not the words themselves (quote them to
        // type them as they are).
        let l = format!(" {} ", rest.to_lowercase());
        const TASKY: &[&str] = &[" and ", " then ", " in the ", " into ", " on the ", " to the ", " please ", " for me "];
        if TASKY.iter().any(|t| l.contains(t)) {
            return None;
        }
        rest.to_string()
    };
    (!words.is_empty() && words.chars().count() <= 200 && !words.contains('\n')).then_some(Cmd::Type(words))
}

fn is_page(w: &str) -> bool {
    matches!(w, "page" | "pages" | "screen" | "screens")
}

fn count(w: &str) -> Option<i32> {
    let n = match w {
        "a" | "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        _ => w.parse().ok().filter(|n| (1..=40).contains(n))?,
    };
    Some(n)
}

/// Lowercase, without polite padding or end punctuation.
fn clean(text: &str) -> String {
    let t = text.to_lowercase().replace([',', '\u{2019}'], " ");
    let t = t.trim().trim_end_matches(['.', '!', '?', ' ']);
    let mut t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    loop {
        let before = t.len();
        for pre in ["please ", "can you ", "could you ", "hey skydive ", "skydive ", "okay ", "ok ", "now "] {
            if let Some(rest) = t.strip_prefix(pre) {
                t = rest.to_string();
            }
        }
        for suf in [" please", " now", " for me"] {
            if let Some(rest) = t.strip_suffix(suf) {
                t = rest.to_string();
            }
        }
        if t.len() == before {
            return t;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Option<Cmd> {
        parse(s, Some("Google Chrome"), None)
    }

    #[test]
    fn scrolls() {
        assert_eq!(p("scroll down"), Some(Cmd::Scroll(STEP)));
        assert_eq!(p("Scroll up."), Some(Cmd::Scroll(-STEP)));
        assert_eq!(p("please scroll down a little"), Some(Cmd::Scroll(LITTLE)));
        assert_eq!(p("scroll down a lot"), Some(Cmd::Scroll(LOT)));
        assert_eq!(p("scroll down 5"), Some(Cmd::Scroll(15)));
        assert_eq!(p("scroll down by 2 lines"), Some(Cmd::Scroll(2)));
        assert_eq!(p("scroll down a page"), Some(Cmd::Scroll(PAGE)));
        assert_eq!(p("go down two pages"), Some(Cmd::Scroll(2 * PAGE)));
        assert_eq!(p("scroll up half a page"), Some(Cmd::Scroll(-PAGE / 2)));
        assert_eq!(p("page down"), Some(Cmd::Scroll(PAGE)));
        assert_eq!(p("Can you scroll down, please?"), Some(Cmd::Scroll(STEP)));
    }

    #[test]
    fn app_links_open_with_no_model() {
        let l = "spotify:track:0U9LV40lRIlVi7cr11NKG2";
        assert_eq!(p(&format!("open {l}")), Some(Cmd::Link(l.into())));
        assert_eq!(p(&format!("open {l} in Spotify")), Some(Cmd::Link(l.into())));
        assert_eq!(p(&format!("Play Corner Piece by Mira Bakker ({l}) in Spotify")), Some(Cmd::Link(l.into())));
        assert_eq!(p(&format!("open {l} and share it with Mira")), None);
        assert_eq!(
            p("open https://github.com in Google Chrome"),
            Some(Cmd::LinkIn("https://github.com".into(), "Google Chrome".into()))
        );
        assert_eq!(p("open github.com in my notes"), None);
        for more in ["Chrome and click Next", "Chrome then scroll", "Chrome, click Next", "Chrome click Next page"] {
            assert_eq!(p(&format!("open github.com in {more}")), None, "{more}");
        }
        let home = std::env::var("HOME").unwrap();
        assert_eq!(p("open Finder and navigate to ~/"), Some(Cmd::Link(format!("{home}/"))));
        assert_eq!(p("open ~/ and delete the old files"), None);
        assert_eq!(p("open the Wi-Fi settings"), Some(Cmd::Link(format!("{SETTINGS}com.apple.wifi-settings-extension"))));
        assert_eq!(p("search YouTube for lofi music"), Some(Cmd::Link("https://www.youtube.com/results?search_query=lofi+music".into())));
        assert_eq!(p("search Google Maps for Amsterdam Centraal"), Some(Cmd::Link("https://www.google.com/maps/search/Amsterdam+Centraal".into())));
        assert_eq!(p("search YouTube for"), None);
        assert_eq!(p("open System Settings > Network > Wi-Fi"), Some(Cmd::Link(format!("{SETTINGS}com.apple.wifi-settings-extension"))));
        assert_eq!(p("open the Wi-Fi settings and turn it off"), None);
    }

    #[test]
    fn keys() {
        assert_eq!(p("next tab"), Some(Cmd::Key("ctrl+tab")));
        assert_eq!(p("previous tab"), Some(Cmd::Key("ctrl+shift+tab")));
        assert_eq!(p("Zoom in"), Some(Cmd::Key(os("cmd+=", "ctrl+="))));
        assert_eq!(p("zoom out"), Some(Cmd::Key(os("cmd+-", "ctrl+-"))));
        assert_eq!(p("go back"), Some(Cmd::Key(os("cmd+[", "alt+left"))));
        assert_eq!(p("refresh the page"), Some(Cmd::Key(os("cmd+r", "ctrl+r"))));
        assert_eq!(p("scroll to the top"), Some(Cmd::Key(os("cmd+up", "ctrl+home"))));
        assert_eq!(p("undo"), Some(Cmd::Key(os("cmd+z", "ctrl+z"))));
    }

    #[test]
    fn every_key_can_be_pressed() {
        let all = [
            "next tab", "previous tab", "zoom in", "zoom out", "reset zoom", "undo", "go back", "go forward",
            "reload", "new tab", "find", "scroll to the top", "scroll to the bottom", "close tab", "reopen closed tab",
            "go to the address bar",
        ];
        for s in all {
            let Some(Cmd::Key(k)) = p(s) else { panic!("{s}") };
            assert!(crate::control::parse_combo(k).is_ok(), "{s} → {k}");
        }
    }

    #[test]
    fn page_keys_only_in_a_browser() {
        assert_eq!(parse("go back", Some("Finder"), None), None);
        assert_eq!(parse("reload", Some("Xcode"), None), None);
        assert_eq!(parse("close tab", Some("Finder"), None), None);
        assert_eq!(p("close this tab"), Some(Cmd::Key(os("cmd+w", "ctrl+w"))));
        assert_eq!(parse("find", None, None), None);
        // Global ones work anywhere.
        assert_eq!(parse("undo", Some("Notes"), None), Some(Cmd::Key(os("cmd+z", "ctrl+z"))));
        assert_eq!(parse("scroll down", Some("Notes"), None), Some(Cmd::Scroll(STEP)));
    }

    #[test]
    fn again_repeats_the_last_one_for_a_while() {
        let last = Cmd::Scroll(PAGE);
        let now = Instant::now();
        assert_eq!(parse("again", None, Some((now, &last))), Some(Cmd::Scroll(PAGE)));
        assert_eq!(parse("a little more", None, Some((now, &last))), Some(Cmd::Scroll(PAGE / 2)));
        assert_eq!(parse("more", None, Some((now, &last))), Some(Cmd::Scroll(PAGE)));
        let up = Cmd::Scroll(-LITTLE);
        assert_eq!(parse("a little more", None, Some((now, &up))), Some(Cmd::Scroll(-1)));
        let tab = Cmd::Key("ctrl+tab");
        assert_eq!(parse("again", None, Some((now, &tab))), Some(Cmd::Key("ctrl+tab")));
        assert_eq!(parse("more", None, Some((now, &tab))), None);
        // Nothing recent: "again" is for the model.
        assert_eq!(parse("again", None, None), None);
        if let Some(old) = now.checked_sub(REPEAT_WINDOW + Duration::from_secs(1)) {
            assert_eq!(parse("again", None, Some((old, &last))), None);
        }
    }

    #[test]
    fn presses_and_opens() {
        assert_eq!(p("press cmd shift t"), Some(Cmd::Press("cmd+shift+t".into())));
        assert_eq!(p("press escape"), Some(Cmd::Press("escape".into())));
        assert_eq!(p("hit the enter key"), Some(Cmd::Press("enter".into())));
        assert_eq!(p("press the like button"), None);
        assert_eq!(p("open slack"), Some(Cmd::Open("slack".into())));
        assert_eq!(p("open github.com"), Some(Cmd::Link("https://github.com".into())));
        assert_eq!(p("Please go to YouTube.com/watch?v=dQw4w9WgXcQ."), Some(Cmd::Link("https://YouTube.com/watch?v=dQw4w9WgXcQ".into())));
        assert_eq!(p("visit news.ycombinator.com"), Some(Cmd::Link("https://news.ycombinator.com".into())));
        assert_eq!(p("open notes.app"), Some(Cmd::Open("notes.app".into())));
        assert_eq!(p("open file:///etc/passwd"), None);
        assert_eq!(p("go to github.com and star the repo"), None);
        assert_eq!(p("Launch Visual Studio Code"), Some(Cmd::Open("visual studio code".into())));
        assert_eq!(p("open the settings"), Some(Cmd::Open("the settings".into())));
        assert_eq!(p("open slack and message dana"), None);
        assert_eq!(p("open a new window"), None);
        assert_eq!(p("open it"), None);
    }

    #[test]
    fn clicks_and_typing_at_the_pointer() {
        assert_eq!(p("type hello and press enter"), None);
        assert_eq!(p("type hi in the search box"), None);
        assert_eq!(p("type hello please"), None);
        assert_eq!(p("type \"rock and roll\""), Some(Cmd::Type("rock and roll".into())));
        assert_eq!(p("click"), Some(Cmd::Click { button: "left", count: 1 }));
        assert_eq!(p("Click here."), Some(Cmd::Click { button: "left", count: 1 }));
        assert_eq!(p("double-click it"), Some(Cmd::Click { button: "left", count: 2 }));
        assert_eq!(p("right click"), Some(Cmd::Click { button: "right", count: 1 }));
        assert_eq!(p("click the blue button"), None);
        assert_eq!(p("type Hello World"), Some(Cmd::Type("Hello World".into())));
        assert_eq!(p("type \"Thanks, see you Monday!\""), Some(Cmd::Type("Thanks, see you Monday!".into())));
        assert_eq!(p("type a reply to Anna"), None);
        assert_eq!(p("type out my address"), None);
    }

    #[test]
    fn tasks_go_to_the_model() {
        for s in [
            "scroll down to the comments",
            "scroll down and click the first result",
            "go back to the inbox",
            "go up",
            "go down the list",
            "open a new tab and search for cats",
            "open my email from dana",
            "find Jev on this page",
            "zoom in on the chart",
            "next",
            "scroll down 500",
            "undo the last email",
        ] {
            assert_eq!(p(s), None, "{s}");
        }
    }
}
