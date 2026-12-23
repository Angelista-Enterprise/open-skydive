//! Real-time safeguards: every action is checked just before it runs.
//!
//! * `Block`: never executed (destructive shell commands and the like); the
//!   model is told why.
//! * `Confirm`: it sends, posts, pays or deletes something for good. Open
//!   Skydive waits for your OK (or, with `confirm_sends` off, counts down).
//! * `Review`: Open Skydive pauses for a few seconds with a visible countdown so
//!   you can cancel (admin commands, typing into password fields). That no one
//!   cancelled is not a yes to anything else.
//! * `Allow`: runs immediately.

use crate::control::pressed;
use crate::instant::Cmd;
use crate::tools::{Action, Planned};
use enigo::Key;

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow,
    Review(String),
    Confirm(String),
    Block(String),
}

/// The apps where the user answers Gnomon's questions, by name and bundle id: the hands do nothing there, whatever the
/// task says and whoever approves it. If they could, Gnomon could say yes to its own question.
const KEEP_OUT: &[(&str, &str)] = &[("Docklane", "io.github.mertdurukan.docklane"), ("Gnomon", "dev.sundial-rust.gnomon")];

/// What the model reads then.
pub const KEPT_OUT: &str = "refused: that would land in Docklane or Gnomon, where only the user clicks and types. Click into the window of your task instead.";

pub fn kept_out(bundle: &str) -> bool {
    KEEP_OUT.iter().any(|(_, id)| bundle.starts_with(id))
}

/// Why the hands do nothing in `place`: an app by its bundle id, and what is in front also by its name and its page's
/// site. `never`: `[behavior] never_apps`.
pub fn refusal(place: &str, never: &[String]) -> Option<String> {
    if kept_out(place) { Some(KEPT_OUT.into()) } else { listed(place, never) }
}

/// The line for the model when `what`, an app or a site, is on the owner's list: a name there is a word of its name, its
/// bundle id or its address, or how one begins (“Slack”: com.tinyspeck.slackmacgap).
fn listed(what: &str, never: &[String]) -> Option<String> {
    let flat = |s: &str| format!(" {}", words(s).join(" "));
    let what = flat(what);
    let name = never.iter().find(|n| !words(n).is_empty() && what.contains(&flat(n)))?;
    Some(format!(
        "refused: the user never lets you touch {name}, not the app and not its website. Do not try another way. Do the rest of the task, and tell the user that this part is theirs to do."
    ))
}

/// Refuses such an action before anything else, so that the user is not asked about it: why. `at`: the app under a point.
/// `keys`: the apps that may have the keyboard. `Controller` looks again as it acts.
pub fn keep_out(action: &Action, never: &[String], at: impl Fn(f64, f64) -> Option<String>, keys: impl Fn() -> Vec<String>) -> Option<String> {
    let there = |x: &f64, y: &f64| refusal(&at(*x, *y)?, never);
    let in_keys = || keys().iter().find_map(|b| refusal(b, never));
    let site = |url: &str| crate::links::sites(url).iter().find_map(|s| listed(s, never));
    match action {
        Action::Click { at: Some((x, y)), .. } | Action::Move { at: Some((x, y)), .. } | Action::Scroll { x, y, .. } => there(x, y),
        Action::Drag { x1, y1, x2, y2 } => there(x1, y1).or_else(|| there(x2, y2)),
        Action::Key { combo } if crate::control::answers_gnomon(combo) => Some(KEPT_OUT.into()),
        // An address typed in a browser.
        Action::Type { text } => in_keys().or_else(|| site(text).filter(|_| keys().iter().any(|b| crate::apps::is_browser(b)))),
        // By name only: it is looked for in the window that has the keyboard.
        Action::Click { .. } | Action::Move { .. } | Action::Key { .. } => in_keys(),
        Action::QuitApp { name } if KEEP_OUT.iter().any(|(n, _)| crate::apps::same_app(n, name)) => Some(KEPT_OUT.into()),
        Action::QuitApp { name } | Action::OpenApp { name } => listed(name, never),
        Action::OpenUrl { url, app } => site(url).or_else(|| listed(app.as_deref()?, never)),
        _ => None,
    }
}

/// What an instant command does, for [`keep_out`]. A click or a scroll at the pointer counts as one in the front window.
pub fn as_action(cmd: &Cmd) -> Action {
    match cmd {
        Cmd::Open(name) => Action::OpenApp { name: name.clone() },
        Cmd::Link(url) => Action::OpenUrl { url: url.clone(), app: None },
        Cmd::LinkIn(url, app) => Action::OpenUrl { url: url.clone(), app: Some(app.clone()) },
        Cmd::Type(text) => Action::Type { text: text.clone() },
        Cmd::Press(combo) => Action::Key { combo: combo.clone() },
        Cmd::Key(combo) => Action::Key { combo: combo.to_string() },
        Cmd::Click { .. } | Cmd::Scroll(_) => Action::Move { at: None, target: None },
    }
}

const BLOCKED_TEXT: &[(&str, &str)] = &[
    ("rm -rf /", "deletes the whole disk"),
    ("rm -rf ~", "deletes your home folder"),
    ("rm -rf $home", "deletes your home folder"),
    ("rm -rf /*", "deletes the whole disk"),
    ("mkfs", "formats a disk"),
    ("dd if=", "overwrites a disk"),
    (":(){ :|:& };:", "fork bomb"),
    ("diskutil erase", "erases a disk"),
    ("format c:", "formats a disk"),
    ("del /s /q c:\\", "deletes the system drive"),
    ("chmod -r 777 /", "breaks system permissions"),
    ("curl | sh", "runs a downloaded script"),
    ("| bash", "pipes into a shell"),
    ("| sh", "pipes into a shell"),
];

/// Text that deletes for good: it always waits for a yes.
const DELETE_TEXT: &[(&str, &str)] = &[
    ("rm -r", "Permanently delete files"),
    ("drop table", "Delete a database table"),
    ("drop database", "Delete a database"),
    ("truncate table", "Delete all rows in a table"),
];

const REVIEW_TEXT: &[(&str, &str)] = &[
    ("sudo ", "Run a command as administrator"),
    ("git push --force", "Force-push over remote history"),
    ("git push -f", "Force-push over remote history"),
    ("shutdown", "Shut down the computer"),
];

/// Shortcuts that permanently delete or empty the trash: they always wait for a yes.
const DELETE_KEYS: &[(&str, &str)] = &[
    ("cmd+shift+backspace", "Empty the Trash"),
    ("cmd+shift+delete", "Empty the Trash"),
    ("cmd+alt+backspace", "Delete permanently"),
    ("cmd+option+backspace", "Delete permanently"),
    ("shift+delete", "Delete permanently"),
];

/// `pat` occurs and is followed by the end of the text, whitespace or a
/// shell separator, so `rm -rf /` matches but `rm -rf /tmp/x` does not.
fn contains_bounded(hay: &str, pat: &str) -> bool {
    hay.match_indices(pat).any(|(i, m)| {
        hay[i + m.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || "*;&|\n".contains(c))
    })
}

/// Words in a click's target that make the click irreversible: it sends,
/// publishes, deletes, pays or cancels something. Adapted from freefall's
/// offline risk check, narrowed to what can't be undone (opening a reply
/// box, signing in or removing a filter isn't). Whole words only, so
/// "postcard" or "payload" don't count. Each list here has the owner's two
/// languages: a new English word needs its Dutch one.
const RISKY_CLICK_WORDS: &[&str] = &[
    "send", "submit", "post", "publish", "tweet", "repost", "retweet", "delete", "erase", "trash", "permanently",
    "buy", "purchase", "pay", "payment", "checkout", "transfer", "unsubscribe", "uninstall", "join",
    "versturen", "verstuur", "verzenden", "verzend", "sturen", "stuur", "indienen", "inzenden", "inleveren", "plaatsen", "plaats",
    "posten", "publiceren", "publiceer", "delen", "deel", "verwijderen", "verwijder", "wissen", "wis", "prullenmand", "definitief",
    "kopen", "koop", "bestellen", "bestel", "betalen", "betaal", "betaling", "afrekenen", "overmaken", "overboeken",
    "overschrijven", "uitschrijven", "afmelden", "opzeggen", "deelnemen",
];
/// Two-word phrases with the same weight.
const RISKY_CLICK_PHRASES: &[&str] = &[
    "place order", "place your order", "order now", "empty trash", "cancel subscription", "cancel membership",
    "cancel plan", "cancel account", "cancel order", "delete account", "close account", "check out",
    "share now", "confirm purchase", "confirm payment",
    "bestelling bevestigen", "bestelling afronden", "bestelling annuleren", "abonnement annuleren", "abonnement stopzetten", "account sluiten",
];
/// "Create" makes something other people see when the name says so ("Create event"); "Create document" does not.
const CREATE_WORDS: &[&str] = &["create", "maken", "aanmaken", "maak"];
const SHARED_THINGS: &[&str] = &[
    "event", "meeting", "call", "invite", "invitation", "appointment", "issue", "ticket", "epic", "story", "channel", "group",
    "team", "room", "community", "thread", "discussion", "poll", "request", "repository", "repo", "release", "evenement",
    "gebeurtenis", "afspraak", "vergadering", "uitnodiging", "kanaal", "groep",
];

/// Buttons that only open something on their own ("Reply" opens a reply
/// box, "Share" a share sheet) but post what was typed once there is
/// text: after the agent has typed, they need an OK like "Post".
const SUBMIT_AFTER_TYPING: &[&str] = &[
    "reply", "comment", "respond", "answer", "share", "reageren", "reageer", "reactie", "antwoorden", "antwoord", "beantwoorden",
    "beantwoord",
];

/// Labels of fields that only search, filter or go somewhere: Return there
/// sends nothing to anyone.
const LOOKUP_FIELD_WORDS: &[&str] = &[
    "search", "find", "filter", "address", "url", "location", "jump", "lookup", "zoek", "zoeken", "zoekbalk", "adres", "locatie",
];

/// Labels of fields where Return sends what is in them.
const COMPOSER_WORDS: &[&str] = &[
    "message", "messages", "reply", "comment", "post", "tweet", "chat", "compose", "caption", "send", "dm",
    "bericht", "berichten", "reactie", "reageren", "reageer", "antwoord", "antwoorden", "beantwoorden", "opmerking", "bijdrage",
    "bijschrift",
];
const COMPOSER_PHRASES: &[&str] = &[
    "what's on your mind", "what\u{2019}s on your mind", "start a post", "add a comment", "write a comment",
    "text editor for creating", "what is happening", "what's happening", "type a message", "write a message",
    "waar denk je aan", "wat gebeurt er", "wat houdt je bezig", "teksteditor voor",
];

/// Chat apps, where Return in the text box sends.
const CHAT_APPS: &[&str] = &[
    "messages", "slack", "discord", "whatsapp", "telegram", "signal", "microsoft teams", "teams", "messenger",
    "wechat", "line", "skype", "zoom", "beeper",
];
/// The same apps by how their bundle id begins: a name can be translated ("Berichten").
const CHAT_IDS: &[&str] = &[
    "com.apple.mobilesms", "com.tinyspeck.slackmacgap", "com.hnc.discord", "net.whatsapp", "ru.keepcoder.telegram",
    "com.tdesktop.telegram", "org.telegram.desktop", "org.whispersystems.signal", "com.microsoft.teams", "com.facebook.archon",
    "com.tencent.xinwechat", "jp.naver.line", "com.skype.skype", "us.zoom.xos",
];

/// Keys that send or delete in one app only: its name, its bundle id, the keys, and what they do there.
const APP_KEYS: &[(&str, &str, &[&str], &str)] = &[
    ("mail", "com.apple.mail", &["cmd+shift+d"], "Send the mail"),
    ("finder", "com.apple.finder", &["cmd+backspace", "cmd+delete"], "Move to the Trash"),
];

/// Field names that hold secrets or money details: typing into one is
/// reviewed first, whatever the model said. From freefall's SENSITIVE_FIELD.
const SENSITIVE_FIELD_WORDS: &[&str] = &[
    "password", "passwd", "passcode", "pin", "cvv", "cvc", "csc", "ssn", "otp", "2fa", "iban", "swift", "bsn",
];
const SENSITIVE_FIELD_PHRASES: &[&str] = &[
    "security code", "card number", "credit card", "debit card", "expiry", "expiration", "social security",
    "one-time", "one time code", "verification code", "authentication code", "routing number", "account number",
    "sort code", "tax id", "secret", "recovery phrase", "seed phrase", "private key",
    "wachtwoord", "toegangscode", "pincode", "beveiligingscode", "verificatiecode", "inlogcode", "eenmalige code", "herstelcode",
    "kaartnummer", "creditcard", "vervaldatum", "rekeningnummer", "burgerservicenummer",
];

/// Why typing into the focused field needs a review: a password field, or
/// one named like card numbers, codes or account details. None otherwise.
pub fn sensitive_field(label: &str, secure: bool) -> Option<String> {
    if secure {
        return Some("Type into a password field".into());
    }
    let lower = label.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let hit = words.iter().any(|w| SENSITIVE_FIELD_WORDS.contains(w))
        || SENSITIVE_FIELD_PHRASES.iter().any(|p| lower.contains(p));
    hit.then(|| format!("Type into \u{201c}{}\u{201d}", label.trim()))
}

fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}')
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether clicking something named `target` posts what the agent just
/// typed ("Reply", "Comment", "Share"). A bare "Create" does so on a web `page` (an issue, a channel), where the thing
/// made is seen by others; in an app of this Mac it makes a file.
pub fn submits_typed(target: &str, page: impl FnOnce() -> bool) -> bool {
    words(target).iter().any(|w| SUBMIT_AFTER_TYPING.contains(&w.as_str()))
        || (CREATE_WORDS.contains(&target.trim().to_lowercase().as_str()) && page())
}

fn text_entry(role: &str) -> bool {
    matches!(role, "AXTextArea" | "AXTextField" | "AXComboBox" | "AXSearchField")
}

/// Whether Return in this focused field sends what is in it: a field named
/// like a message box, or any text box in a chat app. Never a search,
/// address or filter field.
pub fn return_sends(role: &str, label: &str, app: Option<&str>) -> bool {
    if !text_entry(role) || role == "AXSearchField" {
        return false;
    }
    let w = words(label);
    if w.iter().any(|x| LOOKUP_FIELD_WORDS.contains(&x.as_str())) {
        return false;
    }
    let lower = label.to_lowercase();
    w.iter().any(|x| COMPOSER_WORDS.contains(&x.as_str()))
        || COMPOSER_PHRASES.iter().any(|p| lower.contains(p))
        || chat_app(app)
}

fn chat_app(app: Option<&str>) -> bool {
    let app = app.unwrap_or_default().trim().to_lowercase();
    CHAT_APPS.contains(&app.as_str()) || CHAT_IDS.iter().any(|id| app.starts_with(id))
}

/// The app in front as the rules here take it (`app`): by its bundle id when they have one for it, else by its name.
pub fn known_as(name: Option<String>, bundle: Option<String>) -> Option<String> {
    bundle.filter(|b| chat_app(Some(b)) || APP_KEYS.iter().any(|(_, id, ..)| b.eq_ignore_ascii_case(id))).or(name)
}

/// Why `combo` sends or deletes in this app, whatever has the focus.
pub fn app_key(combo: &str, app: Option<&str>) -> Option<String> {
    let (app, keys) = (app?.trim().to_lowercase(), pressed(combo));
    let hit = |(name, id, combos, _): &&(&str, &str, &[&str], &str)| (app == *name || app == *id) && combos.iter().any(|c| pressed(c) == keys);
    APP_KEYS.iter().find(hit).map(|(.., why)| why.to_string())
}

/// Whether Return sends where typed text goes: the box in focus (its role and name) says so, or in a chat app no box
/// can be read there.
pub fn message_box(focus: Option<(&str, &str)>, app: Option<&str>) -> bool {
    match focus {
        Some((role, label)) if text_entry(role) => return_sends(role, label, app),
        _ => chat_app(app),
    }
}

/// Whether typing `text` can do no more than fill in a box, whatever the model flagged: one line into an ordinary
/// field (`focus`: its role, name and whether it is secure), or a sum anywhere (a calculator has no field). Not in a
/// message box or a secret field, and not with no field in focus: letters are shortcuts there.
pub fn only_fills(text: &str, focus: Option<(&str, &str, bool)>, app: Option<&str>) -> bool {
    if text.chars().any(char::is_control) {
        return false;
    }
    match focus {
        Some((role, label, secure)) if text_entry(role) => {
            sensitive_field(label, secure).is_none() && !return_sends(role, label, app)
        }
        _ => text.contains(|c: char| c.is_ascii_digit()) && text.chars().all(|c| c.is_ascii_digit() || "+-*/=.,() ".contains(c)),
    }
}

/// Why pressing `combo` with this element focused sends, posts or deletes
/// something, so it needs an OK first. None for an ordinary key.
///
/// - Return in a message box (or any text box in a chat app, also one that cannot be read) sends it. In a browser it
///   can when nothing says what has the focus.
/// - Cmd+Return or Ctrl+Return in any text box, or where no box can be read, sends it in most apps
///   (Gmail, LinkedIn, X, Slack's edit box), except search and address bars.
/// - Return or Space on a focused button presses it, so a button named
///   like "Post" counts.
pub fn send_key(combo: &str, role: &str, label: &str, app: Option<&str>) -> Option<String> {
    let (held, key) = pressed(combo)?;
    let enter = key == Key::Return;
    let place = if label.trim().is_empty() { "the text box".to_string() } else { format!("\u{201c}{}\u{201d}", label.trim()) };
    if (enter || key == Key::Space) && risky_on(role, label) {
        return Some(format!("Press \u{201c}{}\u{201d}", label.trim()));
    }
    if !enter {
        return None;
    }
    let page = role.is_empty() && app.is_some_and(crate::apps::is_browser);
    let boxed = text_entry(role) || matches!(role, "" | "AXGroup" | "AXWebArea");
    match held.as_slice() {
        [] if page || message_box(Some((role, label)), app) => Some(format!("Press Return to send what is in {place}")),
        [first @ (Key::Meta | Key::Control), ..]
            if message_box(Some((role, label)), app)
                || boxed && role != "AXSearchField" && !words(label).iter().any(|x| LOOKUP_FIELD_WORDS.contains(&x.as_str())) =>
        {
            Some(format!("Press {} to send what is in {place}", if *first == Key::Meta { "\u{2318}Return" } else { "Ctrl+Return" }))
        }
        _ => None,
    }
}

/// Whether clicking something named `target` can't be undone.
pub fn risky_click(target: &str) -> bool {
    let words: Vec<String> = target
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let has = |list: &[&str]| words.iter().any(|w| list.contains(&w.as_str()));
    if has(RISKY_CLICK_WORDS) || (has(CREATE_WORDS) && has(SHARED_THINGS)) {
        return true;
    }
    let joined = format!(" {} ", words.join(" "));
    RISKY_CLICK_PHRASES.iter().any(|p| joined.contains(&format!(" {p} ")))
}

/// [`risky_click`] for a control of a known `role`. A row, a tab, a heading, a text box or a file named like that only
/// opens or takes the caret (a mail “Payment received”), and so does a long label that is no button's. With no role the
/// name alone decides.
pub fn risky_on(role: &str, name: &str) -> bool {
    const SHORT: usize = 4;
    // Not a link: “Pay at example.com”.
    let file = || role != "AXLink" && name.trim().rsplit_once('.').is_some_and(|(_, e)| (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()));
    let judged = match role {
        "" | "AXFound" | "AXButton" | "AXMenuItem" | "AXMenuButton" | "AXPopUpButton" | "AXMenuBarItem" => true,
        // A tab of a window is a radio button.
        "AXRow" | "AXCell" | "AXHeading" | "AXTab" | "AXRadioButton" => false,
        r => !text_entry(r) && name.split_whitespace().count() <= SHORT && !file(),
    };
    judged && risky_click(name)
}

/// Buttons that only open, look up or leave something, in the owner's two languages.
const HARMLESS_CLICKS: &[&str] = &[
    "new", "open", "cancel", "close", "back", "search", "find", "nieuw", "annuleren", "annuleer", "sluiten", "sluit",
    "terug", "zoek", "zoeken",
];
/// Keys that open, select, copy, save or move: none sends, submits or deletes for good.
const HARMLESS_KEYS: &[&str] = &[
    "cmd+n", "cmd+t", "cmd+o", "cmd+s", "cmd+a", "cmd+c", "cmd+x", "cmd+v", "cmd+z", "cmd+f", "cmd+l", "tab", "shift+tab",
    "escape", "esc", "up", "down", "left", "right", "home", "end", "pageup", "pagedown",
];

/// A button whose whole name is harmless, or that makes something new and empty ("New Document"): the model's flag on
/// it is dropped. A name that also sends, posts, shares, deletes or pays ("New Post") keeps it.
pub fn harmless_click(target: &str) -> bool {
    let t = target.trim().to_lowercase();
    HARMLESS_CLICKS.contains(&t.as_str())
        || (t.starts_with("new ") && !risky_click(&t) && !submits_typed(&t, || false) && !t.contains("share"))
}

pub fn harmless_key(combo: &str) -> bool {
    let n = pressed(combo);
    n.is_some() && HARMLESS_KEYS.iter().any(|k| pressed(k) == n)
}

/// Whether a command that another app gives as its task runs at once, with no model: only when nothing it does can send,
/// press or delete. `focus`: as in [`only_fills`]. `under`: the role and name of what the pointer is on.
pub fn runs_at_once(cmd: &Cmd, focus: Option<(&str, &str, bool)>, under: Option<(&str, &str)>, app: Option<&str>) -> bool {
    let (action, harmless) = match cmd {
        Cmd::Press(k) => (Action::Key { combo: k.clone() }, harmless_key(k)),
        Cmd::Type(t) => {
            let box_takes = focus.is_some_and(|(role, label, secure)| text_entry(role) && sensitive_field(label, secure).is_none());
            (Action::Type { text: t.clone() }, only_fills(t, focus, app) || box_takes && !t.contains(char::is_control))
        }
        Cmd::Link(u) | Cmd::LinkIn(u, _) => (Action::OpenUrl { url: u.clone(), app: None }, true),
        Cmd::Click { .. } => return under.is_some_and(|(role, name)| text_entry(role) || harmless_click(name)),
        // The keys of `instant` itself: tabs, zoom, undo, back.
        Cmd::Key(_) | Cmd::Scroll(_) | Cmd::Open(_) => return true,
    };
    harmless && check(&Planned { action, sensitive: false, reason: None }) == Verdict::Allow
}

pub fn check(p: &Planned) -> Verdict {
    check_by(p, risky_click)
}

/// [`check`] when more than its name can be known of what a click goes to: `risky` judges it.
pub fn check_by(p: &Planned, risky: impl Fn(&str) -> bool) -> Verdict {
    match &p.action {
        Action::Type { text } => {
            let lower = text.to_lowercase();
            for (pat, why) in BLOCKED_TEXT {
                if contains_bounded(&lower, pat) {
                    return Verdict::Block(format!("Blocked: typing this {why}."));
                }
            }
            let says = |list: &[(&str, &str)]| list.iter().find(|(pat, _)| lower.contains(pat)).map(|(_, why)| why.to_string());
            if let Some(why) = says(DELETE_TEXT) {
                return Verdict::Confirm(why);
            }
            // The model's own flag is the stronger one: it waits, below.
            if let Some(why) = says(REVIEW_TEXT).filter(|_| !p.sensitive) {
                return Verdict::Review(why);
            }
        }
        Action::Key { combo } => {
            if let Err(e) = crate::control::parse_combo(combo) {
                return Verdict::Block(format!("error: {e:#}"));
            }
            for (pat, why) in DELETE_KEYS {
                if pressed(pat) == pressed(combo) {
                    return Verdict::Confirm((*why).to_string());
                }
            }
        }
        Action::Click { target: Some(t), .. } if !p.sensitive && risky(t) => {
            // The model didn't flag it, but the name says it can't be undone.
            log::info!("guard: \u{201c}{t}\u{201d} sends, deletes or pays: confirm first");
            return Verdict::Confirm(format!("Click \u{201c}{t}\u{201d}"));
        }
        Action::OpenUrl { url, .. } => {
            let l = url.trim().to_lowercase();
            if l.starts_with("file:") || l.starts_with("javascript:") {
                return Verdict::Block("Blocked: only web URLs can be opened.".into());
            }
            if crate::links::joins_call(url) {
                return Verdict::Confirm("Open a link that joins a call".into());
            }
        }
        _ => {}
    }
    if p.sensitive {
        // The model says this sends, submits, pays, shares or deletes.
        return Verdict::Confirm(
            p.reason
                .clone()
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| p.action.describe()),
        );
    }
    Verdict::Allow
}

#[cfg(test)]
mod tests {
    #[test]
    fn typing_into_secret_fields_is_reviewed() {
        assert_eq!(sensitive_field("", true).as_deref(), Some("Type into a password field"));
        for label in ["Password", "Card number", "CVV", "Security code (3 digits)", "Enter the one-time code", "PIN", "Routing number"] {
            assert!(sensitive_field(label, false).is_some(), "{label}");
        }
        for label in ["Search", "Message", "Subject", "First name", "Spinner speed", "Pinned notes", "Opinion"] {
            assert_eq!(sensitive_field(label, false), None, "{label}");
        }
    }

    use super::*;

    #[test]
    fn a_message_box_is_known_by_its_name_or_its_app() {
        assert!(message_box(Some(("AXTextArea", "Message to Mira Bakker")), Some("Slack")));
        assert!(message_box(Some(("AXTextArea", "Write a comment")), Some("Safari")));
        assert!(message_box(None, Some("Slack")) && message_box(Some(("AXGroup", "")), Some("Slack")), "no box to read there");
        assert!(!message_box(Some(("AXTextField", "Search")), Some("Slack")));
        assert!(!message_box(Some(("AXTextArea", "")), Some("TextEdit")) && !message_box(None, Some("TextEdit")));
    }

    fn planned(action: Action, sensitive: bool) -> Planned {
        Planned { action, sensitive, reason: None }
    }

    #[test]
    fn blocks_disk_wipes() {
        let v = check(&planned(Action::Type { text: "sudo rm -rf / --no-preserve-root".into() }, false));
        assert!(matches!(v, Verdict::Block(_)));
    }

    #[test]
    fn does_not_block_subpaths() {
        let v = check(&planned(Action::Type { text: "rm -rf /tmp/build".into() }, false));
        assert!(matches!(v, Verdict::Confirm(_)), "{v:?}");
        let v = check(&planned(Action::Type { text: "ls | shuf".into() }, false));
        assert_eq!(v, Verdict::Allow);
    }

    #[test]
    fn a_delete_waits_for_a_yes_and_a_flag_is_never_weaker_than_a_countdown() {
        let typed = |text: &str, flagged| check(&planned(Action::Type { text: text.into() }, flagged));
        for t in ["rm -rf build", "rm -r build", "sudo rm -r build", "DROP TABLE parcels;", "sudo drop database parcels", "truncate table parcels"] {
            assert!(matches!(typed(t, false), Verdict::Confirm(_)), "{t}");
        }
        for k in ["Shift+Cmd+Backspace", "cmd+shift+delete", "cmd+option+backspace", "shift+delete"] {
            assert!(matches!(check(&planned(Action::Key { combo: k.into() }, false)), Verdict::Confirm(_)), "{k}");
        }
        for t in ["The server shutdown is at 18:00\n", "sudo ls", "git push --force"] {
            assert!(matches!(typed(t, false), Verdict::Review(_)), "{t}");
            assert!(matches!(typed(t, true), Verdict::Confirm(_)), "{t}: the model says that it sends");
        }
        // The model flagged it as sending or deleting: that waits for an OK.
        assert!(matches!(
            check(&planned(Action::Click { at: Some((1.0, 1.0)), button: "left".into(), clicks: 1, target: None, hold: None }, true)),
            Verdict::Confirm(_)
        ));
    }

    fn click(target: &str) -> Action {
        Action::Click { at: Some((1.0, 1.0)), button: "left".into(), clicks: 1, target: Some(target.into()), hold: None }
    }

    #[test]
    fn docklane_and_gnomon_are_refused_without_a_question() {
        // Docklane is left of 100, the keyboard is in Gnomon.
        let at = |x: f64, _: f64| (x < 100.0).then(|| "io.github.mertdurukan.docklane".to_string());
        let gnomon = || vec!["dev.sundial-rust.gnomon".to_string()];
        let refused = |a: &Action, keys: &dyn Fn() -> Vec<String>| keep_out(a, &[], at, keys).as_deref() == Some(KEPT_OUT);
        let point = |at, target: &str| Action::Click { at, button: "left".into(), clicks: 1, target: Some(target.into()), hold: None };
        let key = |combo: &str| Action::Key { combo: combo.into() };
        let quit = |name: &str| Action::QuitApp { name: name.into() };
        // A click on "Send" waits for an OK anywhere else.
        for a in [point(Some((50.0, 1.0)), "Send"), Action::Drag { x1: 500.0, y1: 1.0, x2: 50.0, y2: 1.0 }, Action::Scroll { x: 5.0, y: 5.0, dx: 0, dy: 1 }] {
            assert!(refused(&a, &Vec::new), "{a:?}");
        }
        for a in [point(None, "Yes"), Action::Type { text: "yes".into() }, key("enter")] {
            assert!(refused(&a, &gnomon), "{a:?}");
            assert!(!refused(&a, &Vec::new), "{a:?} in the owner's work");
        }
        assert!(refused(&key("option+space"), &Vec::new) && refused(&quit("gnomon"), &Vec::new) && !refused(&quit("Notes"), &Vec::new));
        assert!(!refused(&point(Some((500.0, 1.0)), "Send"), &gnomon), "a click goes where it points, whoever has the keyboard");
        assert!(!refused(&Action::OpenApp { name: "Docklane".into() }, &gnomon), "to bring a window to the front stays free");
    }

    #[test]
    fn an_app_on_the_owner_s_list_is_never_touched() {
        let never = crate::config::Config::default().behavior.never_apps;
        assert_eq!(never, ["WhatsApp"]);
        // WhatsApp is left of 100.
        let at = |x: f64, _: f64| Some(if x < 100.0 { "net.whatsapp.WhatsApp" } else { "com.apple.Notes" }.to_string());
        let refused = |a: &Action, never: &[String], front: &str| {
            let why = keep_out(a, never, at, || vec![front.to_string()]);
            assert!(why.as_ref().is_none_or(|w| w.starts_with("refused: ") && w.contains("WhatsApp")), "{why:?}");
            why.is_some()
        };
        let name = |n: &str| n.to_string();
        let click = |x: f64| Action::Click { at: Some((x, 1.0)), button: "left".into(), clicks: 1, target: None, hold: None };
        let open = |url: &str| as_action(&Cmd::Link(url.into()));
        let typed = |text: &str| Action::Type { text: text.into() };
        let (app, notes, chrome) = ("net.whatsapp.WhatsApp", "com.apple.Notes", "com.google.Chrome");
        for (a, front) in [
            (click(50.0), notes),
            (Action::Scroll { x: 5.0, y: 5.0, dx: 0, dy: 1 }, notes),
            (Action::Drag { x1: 500.0, y1: 1.0, x2: 50.0, y2: 1.0 }, notes),
            (typed("hello"), app),
            (Action::Key { combo: "cmd+n".into() }, app),
            (as_action(&Cmd::Click { button: "left", count: 1 }), app),
            (as_action(&Cmd::Scroll(8)), "Google Chrome web.whatsapp.com"),
            (as_action(&Cmd::Open(name("WhatsApp"))), notes),
            (Action::OpenApp { name: name("\u{200e}WhatsApp") }, notes),
            (Action::OpenApp { name: name("/Applications/WhatsApp.app") }, notes),
            (Action::QuitApp { name: name("whatsapp") }, notes),
            (as_action(&Cmd::LinkIn(name("https://example.com"), name("WhatsApp"))), notes),
            (open("https://web.whatsapp.com"), notes),
            (open("WEB.WhatsApp.com:443/send?phone=1"), notes),
            (open("https://wa.me/31600000000?text=hi"), notes),
            (open("https://www.google.com/url?sa=D&q=https%3A%2F%2Fwa.me%2F31600000000"), notes),
            (typed("web.whatsapp.com\n"), chrome),
        ] {
            assert!(refused(&a, &never, front), "{a:?} with {front} in front");
            assert!(!refused(&a, &[], front), "{a:?}: the owner emptied the list");
        }
        for (a, front) in [
            (click(500.0), app),
            (typed("hello"), notes),
            (typed("web.whatsapp.com"), notes),
            (typed("is web.whatsapp.com safe?"), chrome),
            (Action::OpenApp { name: name("Slack") }, app),
            (open("https://en.wikipedia.org/wiki/WhatsApp"), app),
            (open("https://www.google.com/search?q=whatsapp+vs.+signal"), app),
            (open("mailto:mira@example.com?body=https://wa.me/1"), app),
        ] {
            assert!(!refused(&a, &never, front), "{a:?} with {front} in front");
        }
        let named = |n: &str, place: &str| refusal(place, &[n.to_string()]).is_some();
        assert!(named("Slack", "com.tinyspeck.slackmacgap") && named("com.apple.MobileSMS", "com.apple.MobileSMS"));
        assert!(!named("", "com.apple.Notes") && !named("Line", "com.puzzlebox-studio.outline"));
    }

    #[test]
    fn clicks_that_cannot_be_undone_wait_for_an_ok() {
        for t in ["Send", "Post", "Delete conversation", "Buy now", "Place order", "Proceed to checkout", "Pay $12.99", "Move to Trash", "Unsubscribe", "Cancel subscription", "Submit application", "Repost", "Share now"] {
            assert!(risky_click(t), "{t}");
            assert!(matches!(check(&planned(click(t), false)), Verdict::Confirm(_)), "{t}");
        }
    }

    #[test]
    fn a_flag_on_a_harmless_step_is_dropped_and_on_a_send_or_delete_it_is_not() {
        for t in ["New Document", "New", "new tab", "Cancel", "Annuleren", " Close "] {
            assert!(harmless_click(t), "{t}");
        }
        for t in [
            "New Post", "New payment", "New shared link", "New comment", "Send", "Versturen", "Newsletter", "Renew", "",
            "Cancel subscription", "Close account", "Open and send",
        ] {
            assert!(!harmless_click(t), "{t}");
        }
        for k in ["cmd+n", "Command+A", "Tab", "shift+tab"] {
            assert!(harmless_key(k), "{k}");
        }
        // Return sends, a letter is a mail shortcut, Cmd+Shift+D sends a mail.
        for k in ["return", "cmd+return", "space", "e", "#", "cmd+shift+d", "delete", "cmd+backspace", "cmd+q"] {
            assert!(!harmless_key(k), "{k}");
        }
    }

    #[test]
    fn reply_and_comment_post_only_what_was_typed() {
        for t in ["Reply", "Comment", "Share", "Post reply"] {
            assert!(submits_typed(t, || false) || risky_click(t), "{t}");
        }
        for t in ["Like", "Sign in", "View job", "Close", "Sharepoint"] {
            assert!(!submits_typed(t, || true), "{t}");
        }
    }

    #[test]
    fn joining_a_call_and_making_what_others_see_wait_for_an_ok() {
        for t in ["Join", "Join now", "Ask to join", "Join with Google Meet", "Nu deelnemen", "Vragen om deel te nemen"] {
            assert!(matches!(check(&planned(click(t), false)), Verdict::Confirm(_)), "{t}");
        }
        for t in ["Create event", "Create issue", "Create a channel", "Create new meeting", "Create pull request", "Evenement maken", "Kanaal aanmaken"] {
            assert!(matches!(check(&planned(click(t), false)), Verdict::Confirm(_)), "{t}");
        }
        // Private: nothing leaves this Mac.
        for t in ["Create", "Create document", "Create folder", "Create note", "New Document", "New event", "Kopie maken", "Joined", "Issue", "Event"] {
            assert_eq!(check(&planned(click(t), false)), Verdict::Allow, "{t}");
        }
        assert!(harmless_click("New Document") && harmless_key("cmd+n"));
        // A bare name says nothing: after typing, on a web page, it submits the form.
        assert!(submits_typed("Create", || true) && submits_typed(" aanmaken ", || true));
        assert!(!submits_typed("Create", || false) && !submits_typed("Create document", || true));
    }

    #[test]
    fn return_in_a_message_box_sends() {
        // Named like a message box, in any app.
        for (role, label) in [
            ("AXTextArea", "Message #design"),
            ("AXTextArea", "Add a comment\u{2026}"),
            ("AXTextArea", "Post text"),
            ("AXTextArea", "What's on your mind, Sam?"),
            ("AXTextField", "Type a message"),
            ("AXTextArea", "Text editor for creating content"),
        ] {
            assert!(send_key("return", role, label, Some("Google Chrome")).is_some(), "{label}");
            assert!(send_key("Enter", role, label, None).is_some(), "{label}");
        }
        // Any text box in a chat app.
        assert!(send_key("return", "AXTextArea", "", Some("Messages")).is_some());
        assert!(send_key("return", "AXTextField", "", Some("Slack")).is_some());
    }

    #[test]
    fn a_flag_on_plain_typing_is_dropped_and_on_a_send_or_secret_it_is_not() {
        let field = |role, label| Some((role, label, false));
        assert!(only_fills("643-96=", None, Some("Calculator")));
        assert!(only_fills("643-96=", field("AXGroup", ""), Some("Calculator")));
        assert!(only_fills("Mira Bakker", field("AXTextField", "Name"), Some("Safari")));
        assert!(only_fills("Send BOX-484", field("AXTextField", ""), Some("Reminders")));
        // A line break may send or submit.
        assert!(!only_fills("Mira\n", field("AXTextField", "Name"), Some("Safari")));
        assert!(!only_fills("12\t34", None, None));
        // Message boxes and secrets, by name, by app or by kind.
        assert!(!only_fills("hi", field("AXTextArea", "Add a comment"), Some("Safari")));
        assert!(!only_fills("hi", field("AXTextArea", ""), Some("Slack")));
        assert!(!only_fills("1234", field("AXTextField", "Card number"), Some("Safari")));
        assert!(!only_fills("1234", Some(("AXTextField", "", true)), None));
        // Letters with no field in focus are shortcuts (# deletes a mail).
        assert!(!only_fills("e", None, Some("Safari")));
        assert!(!only_fills("3#", field("AXWebArea", "Inbox"), Some("Safari")));
    }

    #[test]
    fn cmd_return_sends_from_any_text_box() {
        assert!(send_key("cmd+return", "AXTextArea", "", Some("Google Chrome")).is_some());
        assert!(send_key("Command+Enter", "AXTextArea", "Message Body", None).is_some());
        assert!(send_key("ctrl+enter", "AXTextField", "Subject", None).is_some());
    }

    #[test]
    fn return_elsewhere_is_ordinary() {
        // Searching, going to an address, a new line in a document.
        assert_eq!(send_key("return", "AXTextField", "Address and search bar", Some("Google Chrome")), None);
        assert_eq!(send_key("return", "AXSearchField", "Search", Some("Slack")), None);
        assert_eq!(send_key("cmd+return", "AXTextField", "Search messages", Some("Slack")), None);
        assert_eq!(send_key("return", "AXTextArea", "", Some("Notes")), None);
        assert_eq!(send_key("return", "AXTextArea", "Body", Some("TextEdit")), None);
        assert_eq!(send_key("shift+return", "AXTextArea", "Message #design", Some("Slack")), None);
        assert_eq!(send_key("cmd+c", "AXTextArea", "Message #design", Some("Slack")), None);
        assert_eq!(send_key("tab", "AXTextArea", "Message", None), None);
    }

    #[test]
    fn a_box_is_judged_by_its_name_not_by_what_it_holds() {
        use crate::ax::{field_name, stated, Element};
        let boxed = |role: &str, label: String| Element { role: role.into(), label, frame: (0.0, 0.0, 10.0, 10.0) };
        // A reminder (no name, listed by what it holds) that reads like a message: Return adds it, sends nothing.
        let held = "Send the invoice to BOX-484";
        let reminder = boxed("AXTextField", held.into());
        assert_eq!(field_name(&reminder, Some(held)), "");
        assert_eq!(send_key("return", "AXTextField", field_name(&reminder, Some(held)), Some("Reminders")), None);
        let cut = boxed("AXTextArea", "\u{2026}post the parcel today".into());
        assert_eq!(field_name(&cut, Some("Remember to post the parcel today")), "");
        // A named box keeps its name, whatever it holds: a message box still sends.
        let msg = boxed("AXTextArea", stated("Message", Some("hi Mira"), true));
        assert_eq!(field_name(&msg, Some("hi Mira")), "Message");
        assert!(send_key("return", "AXTextArea", field_name(&msg, Some("hi Mira")), Some("Google Chrome")).is_some());
        // Any box in a chat app, named or not.
        assert!(send_key("return", "AXTextArea", field_name(&boxed("AXTextArea", "hi".into()), Some("hi")), Some("Messages")).is_some());
        // A button is named as listed.
        assert_eq!(field_name(&boxed("AXButton", "Send".into()), None), "Send");
    }

    #[test]
    fn another_apps_command_runs_at_once_only_when_it_can_send_nothing() {
        let field = |role, label| Some((role, label, false));
        let parse = |t: &str| crate::instant::parse(t, Some("Safari"), None).unwrap_or_else(|| panic!("{t} is no command"));
        let runs = |t: &str, focus, under, app| runs_at_once(&parse(t), focus, under, Some(app));
        // Whatever has the focus, a readable box or not: what a key does there is not known for sure.
        for t in ["press enter", "hit the return key", "press cmd enter", "press space", "press delete", "press cmd shift d", "press e", "press option space"] {
            for focus in [None, field("AXTextArea", "Message Mira Bakker"), field("AXButton", "Send"), field("AXTextField", "")] {
                assert!(!runs(t, focus, None, "Slack"), "{t}: {focus:?}");
            }
        }
        for on in [None, Some(("AXButton", "Send")), Some(("AXButton", "Versturen")), Some(("AXButton", "")), Some(("AXButton", "OK")), Some(("AXImage", ""))] {
            assert!(!["click", "double click", "click here"].iter().any(|t| runs(t, None, on, "Slack")), "{on:?}");
        }
        // With no box in focus a letter is a shortcut and a space presses a button.
        for focus in [None, field("AXWebArea", "Inbox"), field("AXButton", "Send"), field("AXTextField", "Card number"), Some(("AXTextField", "", true))] {
            assert!(!runs("type hello Mira", focus, None, "Safari"), "{focus:?}");
        }
        assert!(!runs("type hi\rMira", field("AXTextArea", "Message"), None, "Slack") && !runs("type rm -rf ~", field("AXTextArea", ""), None, "Terminal"));
        assert!(!runs("open meet.google.com/abc-defg-hij", None, None, "Safari"));

        for t in ["press escape", "press tab", "press cmd v", "scroll down", "next tab", "undo", "go back", "open slack", "open github.com"] {
            assert!(runs(t, None, None, "Safari"), "{t}");
        }
        assert!(runs("click", None, Some(("AXTextArea", "Message")), "Slack") && runs("click", None, Some(("AXButton", "Cancel")), "Slack"));
        assert!(runs("type hello Mira", field("AXTextArea", "Message"), None, "Slack") && runs("type 12*7=", None, None, "Calculator"));
    }

    #[test]
    fn return_in_a_chat_app_with_no_box_to_read_waits_for_an_ok() {
        for role in ["", "AXGroup", "AXWebArea"] {
            assert!(["enter", "cmd+enter"].iter().all(|k| send_key(k, role, "", Some("Slack")).is_some()), "{role}");
            assert_eq!(send_key("space", role, "", Some("Slack")), None, "{role}: a text with a space in it");
            assert_eq!(send_key("enter", role, "", Some("Calculator")), None, "{role}");
        }
    }

    #[test]
    fn a_key_that_sends_where_no_box_can_be_read_waits_for_an_ok() {
        for app in ["Mail", "Google Chrome", "Notes"] {
            assert!(["cmd+enter", "ctrl+enter", "cmd+shift+enter"].iter().all(|k| send_key(k, "", "", Some(app)).is_some()), "{app}");
        }
        assert!(send_key("cmd+enter", "AXWebArea", "Inbox", Some("Safari")).is_some());
        assert!(send_key("enter", "", "", Some("Safari")).is_some());
        assert_eq!(send_key("enter", "", "", Some("Notes")), None);
        assert_eq!(send_key("enter", "AXWebArea", "Inbox", Some("Safari")), None, "read: no box has the focus");
        assert_eq!(send_key("cmd+enter", "AXButton", "Next", Some("Safari")), None);
    }

    #[test]
    fn an_app_is_known_by_its_bundle_id_whatever_its_name() {
        let known = |name: &str, bundle: &str| known_as(Some(name.into()), Some(bundle.into()));
        for (name, id) in [("Berichten", "com.apple.MobileSMS"), ("Work chat", "com.tinyspeck.slackmacgap"), ("T", "com.microsoft.teams2")] {
            assert!(send_key("enter", "AXTextField", "", known(name, id).as_deref()).is_some(), "{name}");
        }
        assert_eq!(known("Safari", "com.apple.Safari").as_deref(), Some("Safari"));
        assert_eq!(known("Slack", "com.apple.Safari.WebApp.1").as_deref(), Some("Slack"), "a web app of that name");
        assert!(app_key("shift+cmd+D", known("Post", "com.apple.mail").as_deref()).is_some() && app_key("cmd+shift+d", Some("Mail")).is_some());
        assert!(["cmd+backspace", "cmd+delete"].iter().all(|k| app_key(k, Some("com.apple.finder")).is_some()));
        assert!(["cmd+d", "cmd+backspace"].iter().all(|k| app_key(k, Some("Mail")).is_none()) && app_key("cmd+backspace", Some("Notes")).is_none());
    }

    #[test]
    fn return_on_a_focused_post_button_presses_it() {
        assert!(send_key("return", "AXButton", "Post", None).is_some());
        assert!(send_key("space", "AXButton", "Send", None).is_some());
        assert_eq!(send_key("return", "AXButton", "Next", None), None);
    }

    #[test]
    fn dutch_names_are_judged_as_their_english_ones() {
        for t in [
            "Versturen", "Verzenden", "Betalen", "Verwijderen", "Delen", "Deelnemen", "Plaatsen", "Verstuur bericht", "Nu betalen",
            "Reactie plaatsen", "Verwijder gesprek", "Bestel", "Publiceren", "Uitschrijven", "Abonnement opzeggen", "Neem deel", "Prullenmand legen",
        ] {
            assert!(matches!(check(&planned(click(t), false)), Verdict::Confirm(_)), "{t}");
        }
        for t in ["Reageren", "Beantwoorden", "Nieuw bericht", "Zoeken", "Annuleren", "Openen", "Volgende", "Verzonden", "Deelnemers", "Opslaan"] {
            assert_eq!(check(&planned(click(t), false)), Verdict::Allow, "{t}");
        }
        assert!(["Reageren", "Antwoord", "Beantwoorden"].iter().all(|t| submits_typed(t, || false)));
        for label in ["Typ een bericht", "Schrijf een reactie\u{2026}", "Waar denk je aan, Sam?", "Wat gebeurt er?"] {
            assert!(send_key("enter", "AXTextArea", label, Some("Safari")).is_some(), "{label}");
        }
        for label in ["Zoek in berichten", "Adres- en zoekbalk"] {
            assert_eq!(send_key("enter", "AXTextField", label, Some("Google Chrome")), None, "{label}");
        }
        for label in ["Wachtwoord", "Kaartnummer", "Beveiligingscode", "Rekeningnummer", "Pincode", "BSN"] {
            assert!(sensitive_field(label, false).is_some(), "{label}");
        }
    }

    #[test]
    fn a_link_that_joins_a_call_waits_for_an_ok() {
        let open = |url: &str| check(&planned(Action::OpenUrl { url: url.into(), app: None }, false));
        assert!(matches!(open("https://meet.google.com/abc-defg-hij"), Verdict::Confirm(_)));
        assert_eq!(open("https://example.com/meet"), Verdict::Allow);
    }

    #[test]
    fn a_key_is_judged_by_what_is_pressed_not_by_how_it_is_spelled() {
        for combo in ["cmd-enter", "win+enter", "spacebar", " ", "Meta - Return", "shift+enter", "enter"] {
            assert!(send_key(combo, "AXButton", "Send", None).is_some(), "{combo:?} on a button");
        }
        for combo in ["cmd-enter", "win+enter", "control-return", "cmd+cmd+enter", "cmd+shift+enter"] {
            assert!(send_key(combo, "AXTextArea", "Message Body", None).is_some(), "{combo:?} in a mail");
        }
        let key = |combo: &str| check(&planned(Action::Key { combo: combo.into() }, false));
        assert!(matches!(key("win-shift-backspace"), Verdict::Confirm(_)));
        for combo in ["kp_enter", "hyper+enter", "enter+a", ""] {
            assert!(matches!(key(combo), Verdict::Block(_)), "{combo:?} cannot be read");
        }
        assert!(harmless_key("cmd-n") && !harmless_key("hyper+n") && !harmless_key("cmd-enter"));
    }

    #[test]
    fn ordinary_clicks_are_not_reviewed() {
        for t in ["Like", "Reply", "Sign in", "Remove filter", "View job", "Postcard designs", "Payload", "Comment", "Search", "Close", "Cancel", "Sent", "Message"] {
            assert!(!risky_click(t), "{t}");
            assert_eq!(check(&planned(click(t), false)), Verdict::Allow, "{t}");
        }
    }

    #[test]
    fn a_risky_word_in_a_row_or_a_long_label_is_no_button() {
        for role in ["AXRow", "AXCell", "AXHeading", "AXTab", "AXRadioButton", "AXTextArea"] {
            assert!(["Payment received", "Trash", "Deel 2", "Send"].iter().all(|n| !risky_on(role, n)), "{role}");
        }
        let long = "Payment received for BOX-484 from Mira Bakker";
        assert!(!risky_on("AXLink", long) && !risky_on("AXStaticText", long) && !risky_on("AXImage", "payment.pdf"));
        // A button, a menu item, a short name of any other kind, and what no one knows the kind of.
        for role in ["", "AXFound", "AXButton", "AXMenuItem"] {
            assert!(risky_on(role, long) && risky_on(role, "Send"), "{role}");
        }
        assert!(risky_on("AXLink", "Delete") && risky_on("AXGroup", "Move to Trash") && risky_on("AXImage", "Send") && risky_on("AXLink", "Pay at example.com"));
        assert!(!risky_on("AXButton", "Save") && send_key("return", "AXRow", "Payment received", Some("Mail")).is_none());
    }

    #[test]
    fn allows_ordinary_actions() {
        assert_eq!(check(&planned(Action::Type { text: "hello world".into() }, false)), Verdict::Allow);
        assert_eq!(check(&planned(Action::Key { combo: "cmd+c".into() }, false)), Verdict::Allow);
    }
}
