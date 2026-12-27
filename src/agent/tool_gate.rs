//! The gate for the tools of other programs (MCP). No screen says what such a call does, so it is judged by the tool's
//! name. A press, a text or a key in a browser goes by the rule for the screen (`guard::last_look`), on what the tool
//! itself told of the page, and never on what the model calls it alone.

use crate::control::{pressed, types};
use crate::guard::{self, Input, Target, Verdict};
use crate::mcp::McpTool;
use crate::tools::{Action, Planned};
use serde_json::Value;

/// How a word of a tool's name begins that sends, shares or deletes.
const RISKY: &[&str] = &[
    "delete", "remove", "trash", "erase", "drop", "destroy", "purge", "wipe", "overwrite", "write", "send",
    "post", "publish", "pay", "purchase", "buy", "order", "transfer", "share", "merge", "push", "deploy",
];
/// Whole words that change something: `get_comments` reads, `create_comment` does not.
const CHANGES: &[&str] = &[
    "create", "update", "edit", "add", "insert", "move", "rename", "close", "archive", "submit", "upload", "run", "execute", "exec", "eval",
    "evaluate", "comment", "reply", "invite", "forward", "call", "approve", "book",
];
/// Words of a tool that only looks or goes somewhere. A name with none of all these waits too: no one knows what it does.
const LOOKS: &[&str] = &[
    "get", "list", "read", "search", "find", "fetch", "view", "show", "describe", "look", "snapshot", "screenshot", "wait", "navigate", "goto",
    "go", "back", "tab", "tabs", "hover", "scroll", "wheel", "resize", "console", "network", "resolve", "docs", "tree", "info", "convert",
    "thinking", "sequentialthinking",
];
/// Gnomon's tools that only read, whatever the model flags.
pub(super) const READS: &[&str] = &["now", "recall", "self", "look", "find"];
/// Tools that change only a note, a folder or a window of this Mac.
const OWN: &[&str] = &["create_entities", "create_relations", "add_observations", "open_nodes", "create_directory", "browser_close"];

const READ_AGAIN: &str = "not run: since you read this page it can be another one, and its marks too. Read it again (a snapshot), then use the new mark.";

/// How many answers are kept: a control is looked up in the newest one that lists it.
const ANSWERS: usize = 20;

/// Whether a tool reads what is on the screen, as Gnomon's `look` does.
pub(super) fn sees_the_screen(tool: &str) -> bool {
    words(tool).iter().any(|w| matches!(w.as_str(), "look" | "screen" | "screenshot" | "window" | "windows"))
}

/// What the calls so far said of the pages they work in.
#[derive(Default)]
pub(super) struct Seen {
    /// The server, and what it answered.
    answers: Vec<(String, String)>,
    /// What has the keyboard, on which server and at which address: on another page it is something else.
    focus: Option<(String, Option<String>, Target)>,
    /// A text was put in, which a “Reply” posts, and the last one.
    typed: bool,
    wrote: String,
}

impl Seen {
    /// Whether a call goes, waits for the owner or never goes, and what the question says of it.
    pub fn judge(&self, tool: &McpTool, args: &Value, never: &[String], sends: bool) -> (Verdict, Option<String>) {
        for (key, s) in strings("", args) {
            let app = Action::OpenApp { name: s.into() };
            if let Some(why) = guard::keep_out(&app, never, |_, _| None, Vec::new).filter(|_| key == "app") {
                return (Verdict::Block(why), None);
            }
            if key != "url" && (!s.contains("://") || s.trim().contains(char::is_whitespace)) {
                continue;
            }
            let open = Action::OpenUrl { url: s.into(), app: None };
            if let Some(why) = guard::keep_out(&open, never, |_, _| None, Vec::new) {
                return (Verdict::Block(why), None);
            }
            let v = guard::check(&Planned { action: open, sensitive: false, reason: None });
            // Another argument can name a file so.
            if matches!(v, Verdict::Confirm(_)) || key == "url" && v != Verdict::Allow {
                return (v, None);
            }
        }
        if self.old_mark(&tool.server, args) {
            return (Verdict::Block(READ_AGAIN.into()), None);
        }
        let words = words(&tool.name);
        let risky = |w: &String| RISKY.iter().any(|r| w.starts_with(r) && w.len() <= r.len() + 2);
        let any = |list: &[&str]| words.iter().any(|w| list.contains(&w.as_str()));
        let acts = self.acts(tool, args);
        let own = OWN.contains(&tool.name.as_str()) || READS.contains(&tool.name.as_str());
        if words.iter().any(risky) || !own && (any(CHANGES) || acts.is_empty() && !any(LOOKS)) {
            return (Verdict::Confirm(format!("{} can send, change or delete something", tool.name)), None);
        }
        for (input, to) in acts {
            let v = match input {
                Input::Key(k) if pressed(k).is_none() => Verdict::Confirm("Keys that cannot be read".into()),
                Input::Text(_) => guard::sensitive_field(&to.name, false).map_or_else(|| guard::last_look(input, &to, never, sends), Verdict::Confirm),
                _ => guard::last_look(input, &to, never, sends),
            };
            if v != Verdict::Allow {
                return (v, Some(to.question(input)));
            }
        }
        (Verdict::Allow, None)
    }

    /// [`guard::misplaced`] for a call of another app's task: a text in a page, or an address that brings its own.
    pub fn misplaced(&self, tool: &McpTool, args: &Value, place: Option<&guard::Place>) -> Option<&'static str> {
        let address = strings("", args).into_iter().filter(|(key, _)| *key == "url").find_map(|(_, s)| guard::written_in(s));
        // A page with no address waits for the owner's yes at each step here (`judge`).
        address.or_else(|| self.acts(tool, args).into_iter().find_map(|(input, to)| guard::misplaced(input, &Target { unread: false, ..to }, &[], place)))
    }

    /// After a call: what it answered, and what it left in the page. None: it failed or was stopped, maybe halfway, so
    /// the text can be there and the page can be another one.
    pub fn ran(&mut self, tool: &McpTool, args: &Value, answer: Option<&str>) {
        let at = self.url(&tool.server).map(str::to_string);
        for (input, to) in self.acts(tool, args) {
            self.typed |= types(input) && !to.searches();
            if let Input::Text(t) = input {
                self.wrote = t.into();
            }
            // Only a box keeps the keyboard: a button can open another page, and a key or a drop can go elsewhere.
            let stays = matches!(input, Input::Text(_)) || matches!(input, Input::Press(_)) && guard::text_entry(&to.role);
            self.focus = stays.then(|| (tool.server.clone(), at.clone(), to));
        }
        match answer {
            Some(text) => self.answers.push((tool.server.clone(), text.into())),
            None => {
                self.focus = None;
                self.answers.retain(|(server, _)| *server != tool.server);
            }
        }
        if self.answers.len() > ANSWERS {
            self.answers.remove(0);
        }
    }

    /// What a call does in a page, in its order, each with what it goes to. None: it does nothing there that is known.
    fn acts<'a>(&self, tool: &McpTool, args: &'a Value) -> Vec<(Input<'a>, Target)> {
        let words = words(&tool.name);
        let any = |list: &[&str]| words.iter().any(|w| list.contains(&w.as_str()));
        let said = |v: &'a Value, keys: &[&str]| keys.iter().find_map(|k| v.get(k)?.as_str()).unwrap_or_default();
        let on = |v, keys: &[&str], role| self.controls(&tool.server, said(v, keys), role);
        const AT: &[&str] = &["target", "ref", "selector", "uid"];
        const FORMS: &[&str] = &["fields", "elements", "inputs"];
        // `press_sequentially` and `click_and_type` type; a text of another press is the name of what it presses.
        let types = any(&["sequentially", "type", "fill"]);
        let key = said(args, &["key", "keys", "combo"]);
        if any(&["drag"]) {
            on(args, &["endTarget", "endRef"], "AXButton").into_iter().map(|to| (Input::Drop, to)).collect()
        } else if !key.is_empty() && any(&["key", "keys", "press", "hotkey", "keyboard"]) {
            let focus = self.focus.as_ref().filter(|(server, at, _)| *server == tool.server && at.as_deref() == self.url(server));
            vec![(Input::Key(key), self.in_page(&tool.server, focus.map(|(.., to)| to.clone()).unwrap_or_default()))]
        } else if any(&["click", "tap", "dblclick", "press"]) && !types {
            // The control itself comes last: it has the keyboard after it.
            on(args, AT, "AXButton").into_iter().rev().map(|to| (Input::Press(said(args, &["element", "name", "label"])), to)).collect()
        } else if any(&["type", "fill", "input", "select", "check", "uncheck", "sequentially"]) {
            let mut out = Vec::new();
            for f in FORMS.iter().find_map(|k| args[*k].as_array()).map_or(vec![args], |f| f.iter().collect()) {
                let mut to = on(f, AT, "AXTextField").swap_remove(0);
                if to.role != "AXSearchField" {
                    to.role = "AXTextField".into();
                }
                let text = said(f, &["text", "value", "content"]);
                out.push((Input::Text(text), to.clone()));
                if text.contains('\n') || [f, args].iter().any(|v| ["submit", "submitKey", "submit_key", "press_enter", "pressEnter"].iter().any(|k| v[*k] == true || v[*k].as_str().is_some_and(|k| !k.is_empty()))) {
                    out.push((Input::Key("enter"), Target { typed: true, wrote: text.into(), ..to }));
                }
            }
            out
        } else {
            Vec::new()
        }
    }

    /// The answers since the newest one that says what page it is, that one too: each click gives one, and after it a
    /// mark can be another control, also at the same address.
    fn newest(&self, server: &str) -> &[(String, String)] {
        &self.answers[self.answers.iter().rposition(|(s, t)| s == server && page_url(t).is_some()).unwrap_or(0)..]
    }

    /// Whether a mark in the call is only in an answer from before that.
    fn old_mark(&self, server: &str, args: &Value) -> bool {
        strings("", args).iter().any(|(_, s)| {
            let lists = |(of, t): &(String, String)| of == server && t.contains(&format!("[ref={s}]"));
            self.answers.iter().any(lists) && !self.newest(server).iter().any(lists)
        })
    }

    /// The control that a call names by its mark (`e12`), as the newest answer that lists it writes it, then each button,
    /// link or menu item it is in. When that cannot be known it is one with `role` and no name, and the call waits: no
    /// answer lists it, or its mark is there twice (a page can hold such a line as its text).
    fn controls(&self, server: &str, at: &str, role: &str) -> Vec<Target> {
        let mark = format!("[ref={at}]");
        let page = self.newest(server).iter().rev().find(|(s, t)| s == server && !at.is_empty() && t.contains(&mark));
        let page = page.filter(|(_, t)| t.matches(&mark).count() == 1);
        let lines: Vec<&str> = page.map(|(_, t)| t.lines().collect()).unwrap_or_default();
        let mut found = Vec::new();
        if let Some((i, line)) = lines.iter().enumerate().find(|(_, l)| l.contains(&mark)) {
            let (kind, name) = control(line);
            let inside = || lines[i + 1..].iter().take_while(|l| indent(l) > indent(line)).map(|l| control(l).1).filter(|n| !n.is_empty()).collect::<Vec<_>>();
            found.push((kind, if name.is_empty() { inside().join(" ") } else { name.into() }));
            let mut deep = indent(line);
            for up in lines[..i].iter().rev().filter(|l| !l.trim().is_empty()) {
                if indent(up) < deep {
                    deep = indent(up);
                    let (kind, name) = control(up);
                    found.extend(matches!(kind, "button" | "link" | "menuitem").then(|| (kind, name.to_string())));
                }
            }
        }
        let to = |(kind, name): (&str, String)| {
            let role = match kind {
                "button" | "menuitem" => "AXButton",
                "link" => "AXLink",
                "textbox" | "combobox" | "spinbutton" => "AXTextField",
                "searchbox" => "AXSearchField",
                "row" | "cell" | "gridcell" | "heading" | "tab" | "radio" | "option" => "AXRow",
                _ if name.is_empty() => "AXButton",
                _ => "AXGroup",
            };
            self.in_page(server, Target { role: role.into(), name, ..Target::default() })
        };
        if found.is_empty() {
            return vec![self.in_page(server, Target { role: role.into(), ..Target::default() })];
        }
        found.into_iter().map(to).collect()
    }

    /// The address of the page that this server is on.
    fn url(&self, server: &str) -> Option<&str> {
        self.answers.iter().rev().filter(|(s, _)| s == server).find_map(|(_, t)| page_url(t))
    }

    /// `to` in that page.
    fn in_page(&self, server: &str, to: Target) -> Target {
        let url = self.url(server);
        let site = url.and_then(|u| crate::links::sites(u).into_iter().next());
        Target {
            // For the rules of a browser. The question says `screen`.
            app: "Safari".into(),
            screen: guard::screen(server, site.as_deref().or(url).unwrap_or_default()),
            page: true,
            unread: url.is_none(),
            typed: self.typed,
            wrote: self.wrote.clone(),
            site,
            ..to
        }
    }
}

/// The words of a tool's name, also of `sendMessage`.
fn words(name: &str) -> Vec<String> {
    let mut parted = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() && parted.ends_with(|p: char| p.is_ascii_lowercase()) {
            parted.push('_');
        }
        parted.push(c.to_ascii_lowercase());
    }
    parted.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// Every text in the arguments, with the name it has there. Not the words of the review.
fn strings<'a>(key: &'a str, v: &'a Value) -> Vec<(&'a str, &'a str)> {
    match v {
        Value::String(s) => vec![(key, s)],
        Value::Array(a) => a.iter().flat_map(|v| strings(key, v)).collect(),
        Value::Object(o) => o.iter().flat_map(|(k, v)| strings(k, v)).collect(),
        _ => Vec::new(),
    }
}

fn page_url(answer: &str) -> Option<&str> {
    answer.lines().find_map(|l| l.trim().strip_prefix("- Page URL: "))
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The role and the name on a line of a page as browser tools write it: `- button "Send" [ref=e12]`, `- generic [ref=e3]: Send`.
fn control(line: &str) -> (&str, &str) {
    let l = line.trim_start().trim_start_matches(['-', ' ', '\'']);
    let role = l.split([' ', ':']).next().unwrap_or_default();
    let quoted = l.split("[ref=").next().and_then(|l| l.split_once('"')?.1.rsplit_once('"')).map(|(name, _)| name);
    let after = || l.rsplit_once("]: ").or_else(|| l.split_once("text: ")).map(|(_, text)| text);
    // Where a link goes is not its name.
    (role, quoted.or_else(after).filter(|_| !role.starts_with('/')).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PAGE: &str = r#"### Page
- Page URL: https://puzzlebox-studio.example/box
- Page Title: BOX-484
### Snapshot
- main [ref=e1]:
  - textbox "Write to Mira Bakker" [ref=e2]
  - searchbox "Search" [ref=e3]
  - button "Send" [ref=e4] [cursor=pointer]:
    - img [ref=e5]
  - button "Next" [ref=e6]
  - button [ref=e7]
  - button [ref=e8]:
    - generic [ref=e9]: Verwijderen
  - link "BOX-484" [ref=e10]:
    - /url: https://puzzlebox-studio.example/box/484
  - 'button "Reply: Mira" [ref=e11]'
  - row "Payment received" [ref=e12]
  - generic [ref=e13] [cursor=pointer]:
    - text: The lid
  - textbox "Card number" [ref=e14]
  - generic [ref=e15]: '- button "Next" [ref=e16]'
  - button "Delete" [ref=e16]
"#;

    fn tool(name: &str) -> McpTool {
        McpTool { server: "browser".into(), name: name.into(), exposed: "browser__t", description: String::new(), schema: json!({}) }
    }

    fn on(page: &str) -> Seen {
        let mut seen = Seen::default();
        seen.ran(&tool("browser_snapshot"), &json!({}), Some(page));
        seen
    }

    fn look(seen: &Seen, name: &str, args: Value) -> (Verdict, Option<String>) {
        seen.judge(&tool(name), &args, &["WhatsApp".into()], true)
    }

    fn waits(seen: &Seen, name: &str, args: Value) -> bool {
        matches!(look(seen, name, args).0, Verdict::Confirm(_))
    }

    #[test]
    fn a_click_of_a_browser_tool_is_judged_by_the_page_and_not_by_the_model() {
        let seen = on(PAGE);
        let click = |mark: &str| waits(&seen, "browser_click", json!({"element": "Next", "target": mark}));
        // Send, a picture in it, no name, a name in the text inside, a mark that no answer has or that is there twice.
        assert_eq!(["e4", "e5", "e7", "e8", "e9", "e99", "#next", "", "e16"].map(click), [true; 9]);
        assert_eq!(["e2", "e6", "e10", "e11", "e12", "e13"].map(click), [false; 6]);
        // An older name for the mark, and what the model itself says that it is.
        assert!(waits(&seen, "browser_click", json!({"element": "Next", "ref": "e4"})) && waits(&seen, "browser_click", json!({"element": "Pay", "ref": "e6"})));
        assert!(waits(&seen, "browser_mouse_click_xy", json!({"x": 5, "y": 5})) && waits(&seen, "browser_drag", json!({"startTarget": "e13", "endTarget": "e4"})));
        let (_, what) = look(&seen, "browser_click", json!({"element": "the blue button", "target": "e4"}));
        assert_eq!(what.unwrap(), "Click \u{201c}Send\u{201d} in browser | puzzlebox-studio.example. The text could not be read: look at it first");
        // The next step of a form, at the same address: “Next” can be “Pay” now, and Return goes to what is there.
        let mut seen = seen;
        let next = json!({"element": "Next", "target": "e6"});
        seen.ran(&tool("browser_click"), &next, Some("- Page URL: https://puzzlebox-studio.example/box\n- [Snapshot](page.yml)"));
        assert_eq!(look(&seen, "browser_click", next.clone()).0, Verdict::Block(READ_AGAIN.into()));
        assert!(waits(&seen, "browser_press_key", json!({"key": "Enter"})));
        seen.ran(&tool("browser_snapshot"), &json!({}), Some(PAGE));
        assert!(!waits(&seen, "browser_click", next.clone()));
        // An answer that says nothing of a page leaves the marks as they are.
        seen.ran(&tool("browser_type"), &json!({"target": "e3", "text": "BOX-484"}), Some("ok"));
        assert_eq!(look(&seen, "browser_click", next).0, Verdict::Allow);
    }

    #[test]
    fn what_a_browser_tool_typed_is_sent_only_after_a_yes() {
        let mut seen = on(PAGE);
        let text = |mark: &str, submit: bool| json!({"element": "Search", "target": mark, "text": "BOX-484 is done", "submit": submit});
        assert_eq!([("e2", true), ("e99", true), ("e14", false)].map(|(m, s)| waits(&seen, "browser_type", text(m, s))), [true; 3]);
        assert_eq!([("e2", false), ("e3", true)].map(|(m, s)| waits(&seen, "browser_type", text(m, s))), [false; 2]);
        assert!(waits(&seen, "browser_fill_form", json!({"fields": [{"name": "To", "target": "e2", "value": "Mira"}, {"target": "e14", "value": "1"}]})));
        let key = |seen: &Seen, k: &str| waits(seen, "browser_press_key", json!({"key": k}));
        assert_eq!(["Enter", "Delete", "#", "ControlOrMeta+Enter"].map(|k| key(&seen, k)), [true; 4], "no one knows what has the keyboard");
        assert!(!["Tab", "ArrowDown", "Escape"].iter().any(|k| key(&seen, k)));
        let reply = json!({"target": "e11"});
        seen.ran(&tool("browser_type"), &text("e3", false), Some("ok"));
        assert!(!key(&seen, "Enter") && !waits(&seen, "browser_click", reply.clone()), "a search is no draft");
        seen.ran(&tool("browser_type"), &text("e2", false), Some("ok"));
        assert!(key(&seen, "Enter") && !key(&seen, "Backspace"));
        // Letter by letter it is a draft too.
        let mut slow = on(PAGE);
        slow.ran(&tool("browser_press_key"), &json!({"key": "a"}), Some("ok"));
        assert!(waits(&slow, "browser_click", reply.clone()));
        // A call that failed can have typed it first, and it can have gone to another page.
        let mut failed = on(PAGE);
        failed.ran(&tool("browser_type"), &text("e2", false), None);
        assert!(key(&failed, "Backspace") && waits(&failed, "browser_click", json!({"target": "e6"})));
        failed.ran(&tool("browser_snapshot"), &json!({}), Some(PAGE));
        assert!(!waits(&failed, "browser_click", json!({"target": "e6"})) && waits(&failed, "browser_click", reply.clone()));
        // The search box was on the page before this one.
        let mut gone = on(PAGE);
        gone.ran(&tool("browser_click"), &json!({"target": "e3"}), Some("ok"));
        assert!(!key(&gone, "Enter"));
        gone.ran(&tool("browser_navigate_back"), &json!({}), Some("- Page URL: https://puzzlebox-studio.example/write"));
        assert!(key(&gone, "Enter"));
        let (v, what) = look(&seen, "browser_click", reply);
        assert!(v != Verdict::Allow && what.as_ref().is_some_and(|w| w.ends_with("after typing \u{201c}BOX-484 is done\u{201d}")), "{what:?}");
    }

    #[test]
    fn a_browser_tool_keeps_off_the_owner_s_list() {
        let refused = |seen: &Seen, name: &str, args: Value| matches!(look(seen, name, args).0, Verdict::Block(_));
        let seen = on(PAGE);
        for args in [json!({"url": "web.whatsapp.com"}), json!({"action": "new", "url": "https://wa.me/31600000000"}), json!({"to": ["https://web.whatsapp.com/"]})] {
            assert!(refused(&seen, "browser_tabs", args.clone()), "{args}");
        }
        assert!(!refused(&seen, "browser_navigate", json!({"url": "https://puzzlebox-studio.example"})));
        assert!(waits(&seen, "browser_navigate", json!({"url": "https://meet.google.com/abc-defg-hij"})));
        // A link on a page brought it there.
        let there = on("- Page URL: https://web.whatsapp.com/\n- textbox \"Name\" [ref=e2]\n- link \"Mira\" [ref=e3]");
        assert!(refused(&there, "browser_click", json!({"target": "e3"})) && refused(&there, "browser_type", json!({"target": "e2", "text": "hi"})));
        assert!(refused(&there, "browser_press_key", json!({"key": "Tab"})) && !refused(&there, "browser_navigate_back", json!({})));
        assert!(refused(&seen, "look", json!({"app": "WhatsApp"})) && !refused(&seen, "look", json!({"app": "Notes", "query": "WhatsApp"})));
        assert!(["look", "take_screenshot", "get-window"].iter().all(|t| sees_the_screen(t)) && !sees_the_screen("recall"));
        // A page of which nothing tells the address.
        assert!(waits(&on("- link \"Mira\" [ref=e3]"), "click", json!({"ref": "e3"})));
    }

    #[test]
    fn any_other_tool_is_judged_by_its_name() {
        let seen = on(PAGE);
        for name in [
            "send_message", "sendMessage", "DELETE_FILE", "calendar-deleteEvent", "write_file", "edit_file", "create_event", "create_issue", "add_comment",
            "browser_evaluate", "browser_run_code_unsafe", "browser_file_upload", "browser_handle_dialog", "browser_drop", "execute_command", "query", "do_it",
            "create_check_run", "update_input", "act", "send_now",
        ] {
            assert!(waits(&seen, name, json!({})), "{name}");
        }
        for name in [
            "read_file", "list_directory", "directory_tree", "get_comments", "search_nodes", "create_entities", "get-library-docs", "resolve-library-id",
            "get_current_time", "convert_time", "sequentialthinking", "fetch", "browser_snapshot", "browser_take_screenshot", "browser_wait_for",
            "browser_select_dropdown", "browser_close", "browser_tabs", "now", "recall", "self", "find",
        ] {
            assert!(!waits(&seen, name, json!({})), "{name}");
        }
        assert!(!waits(&seen, "search", json!({"query": "git push rejected"})) && !waits(&seen, "read_file", json!({"uri": "file:///tmp/lid"})));
    }
}
