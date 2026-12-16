//! An optional fast decision model (TypeSafe's Jev) for the one choice a
//! click can't make by name alone: when the model's point and the name it
//! gives disagree, which element on screen did it mean, or none of them?
//!
//! Jev answers a typed question with calibrated probabilities in about a
//! tenth of a second, so it can sit in the click path. Its answer is used
//! only when it is sure; otherwise the name rules in `ax::decide` stand.
//! Off unless `[decider]` is in the config with a key.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::ax::Element;
use crate::config::DeciderConfig;

/// The most elements offered in one question.
pub const MAX_OPTIONS: usize = 12;

/// What the decider picked.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    /// Click where the model aimed: none of the elements is the target.
    Aim,
    /// This one of the offered elements.
    Element(usize),
}

/// The elements to offer: named controls near the aim and the ones named
/// like the target, nearest first, without copies, off-display ones, or
/// hidden skip links (unless the target names one).
pub fn options(all: Vec<Element>, aim: (f64, f64), target: &str, display: (f64, f64)) -> Vec<Element> {
    let helpers_ok = crate::ax::hidden_helper(target);
    let d = |e: &Element| if e.contains(aim) { 0.0 } else { (e.center().0 - aim.0).hypot(e.center().1 - aim.1) };
    let mut out: Vec<Element> = Vec::new();
    for e in all {
        if !crate::ax::on_display(&e, display) || (!helpers_ok && crate::ax::hidden_helper(&e.label)) || out.contains(&e) {
            continue;
        }
        out.push(e);
    }
    out.sort_by(|a, b| d(a).total_cmp(&d(b)));
    out.truncate(MAX_OPTIONS);
    out
}

/// Whether a check is one the decider should settle: the click would go
/// somewhere other than the aim, or onto something not named like the
/// target, or nothing there could be read.
pub fn unsure(check: &crate::ax::Check, aim: (f64, f64)) -> bool {
    use crate::ax::Check;
    match check {
        Check::Hit(_) => false,
        Check::Moved { to, .. } => !to.contains(aim),
        Check::Wrong { .. } | Check::Unknown => true,
    }
}

/// The check a pick makes.
pub fn as_check(pick: &Pick, options: &[Element], aim: (f64, f64), under: Option<Element>) -> crate::ax::Check {
    use crate::ax::Check;
    match pick {
        // Click where the model aimed, unconfirmed.
        Pick::Aim => Check::Unknown,
        Pick::Element(i) => {
            let e = options[*i].clone();
            if e.contains(aim) { Check::Hit(e) } else { Check::Moved { to: e, from: under } }
        }
    }
}

/// How an element reads in a question: kind, name, place, distance.
fn describe(e: &Element, aim: (f64, f64)) -> String {
    let (cx, cy) = e.center();
    let d = if e.contains(aim) { 0.0 } else { (cx - aim.0).hypot(cy - aim.1) };
    let kind = e.role.trim_start_matches("AX");
    let name = if e.label.is_empty() { "(no name)".to_string() } else { format!("\u{201c}{}\u{201d}", e.label) };
    if d == 0.0 {
        format!("{kind} {name} at ({cx:.0}, {cy:.0}), right under the aimed point")
    } else {
        format!("{kind} {name} at ({cx:.0}, {cy:.0}), {d:.0} pt from the aimed point")
    }
}

/// The request body: the user's words, the click, and one Choice over the
/// elements (keys `e0`.., plus `aim` for "none of them").
pub fn body(model: &str, request: &str, target: &str, aim: (f64, f64), under: Option<&Element>, options: &[Element]) -> Value {
    let mut criteria = serde_json::Map::new();
    criteria.insert(
        "aim".into(),
        json!("None of the listed elements is what the click is for: click exactly the aimed point."),
    );
    for (i, e) in options.iter().take(MAX_OPTIONS).enumerate() {
        criteria.insert(format!("e{i}"), json!(describe(e, aim)));
    }
    json!({
        "model": model,
        "state": {
            "user_request": request,
            "click_target": target,
            "aimed_point": [aim.0.round(), aim.1.round()],
            "under_aimed_point": under.map(|e| describe(e, aim)).unwrap_or_else(|| "nothing known".into()),
            "note": "Screen points, origin top-left. A computer-use agent aimed a click at the point \
                     and named its target. Skip links and keyboard helpers are not visible on screen. \
                     Close, delete and leave buttons are often many with the same name: only the one \
                     right where the agent aimed is meant.",
        },
        "questions": {
            "target": {
                "type": "choice",
                "instructions": "Which element is the one the agent means to click, given the user's request \
                                 and the name it gave? Prefer the element under or nearest the aimed point \
                                 when it fits the name and the request.",
                "criteria": criteria,
            }
        }
    })
}

/// The pick and its confidence from a response.
pub fn parse(v: &Value, options: usize) -> Option<(Pick, f64)> {
    let a = v.get("answers")?.get("target")?;
    let choice = a.get("choice")?.as_str()?;
    let conf = a.get("confidence")?.as_f64()?;
    let pick = match choice {
        "aim" => Pick::Aim,
        k => {
            let i: usize = k.strip_prefix('e')?.parse().ok()?;
            if i >= options.min(MAX_OPTIONS) {
                return None;
            }
            Pick::Element(i)
        }
    };
    Some((pick, conf))
}

fn client(timeout: Duration) -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .timeout(timeout)
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_default()
    })
}

/// Ask the decider. None when it isn't set up, fails, is slow, or isn't
/// sure enough (below `min_confidence`): the caller keeps its own answer.
pub fn choose(
    cfg: &DeciderConfig,
    request: &str,
    target: &str,
    aim: (f64, f64),
    under: Option<&Element>,
    options: &[Element],
) -> Option<Pick> {
    let key = cfg.api_key()?;
    let t = Instant::now();
    let url = format!("{}{}", cfg.base_url.trim_end_matches('/'), cfg.path);
    let res = client(Duration::from_millis(cfg.timeout_ms))
        .post(url)
        .bearer_auth(key)
        .json(&body(&cfg.model, request, target, aim, under, options))
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Value>());
    let v = match res {
        Ok(v) => v,
        Err(e) => {
            log::warn!("decider: no answer in {:?}: {e}", t.elapsed());
            return None;
        }
    };
    let (pick, conf) = parse(&v, options.len())?;
    let what = match &pick {
        Pick::Aim => "the aimed point".to_string(),
        Pick::Element(i) => describe(&options[*i], aim),
    };
    let used = conf >= cfg.min_confidence;
    log::info!(
        "decider: {target:?} -> {what} (confidence {conf:.2}{}) in {:?}",
        if used { "" } else { ", not sure enough: ignored" },
        t.elapsed()
    );
    used.then_some(pick)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(role: &str, label: &str, x: f64, y: f64, w: f64, h: f64) -> Element {
        Element { role: role.into(), label: label.into(), frame: (x, y, w, h) }
    }

    #[test]
    fn the_question_lists_every_element_and_none() {
        let field = el("AXTextField", "I'm looking for…", 213.0, 128.0, 280.0, 34.0);
        let skip = el("AXButton", "Skip to search", 164.0, 127.0, 140.0, 32.0);
        let b = body("jev-latest", "search for data analyst jobs", "Search", (373.0, 143.0), Some(&field), &[field.clone(), skip]);
        assert_eq!(b["model"], "jev-latest");
        assert_eq!(b["state"]["click_target"], "Search");
        assert_eq!(b["state"]["user_request"], "search for data analyst jobs");
        let c = b["questions"]["target"]["criteria"].as_object().unwrap();
        assert_eq!(c.len(), 3);
        assert!(c["e0"].as_str().unwrap().contains("right under the aimed point"));
        assert!(c["e1"].as_str().unwrap().contains("Skip to search"));
        assert_eq!(b["questions"]["target"]["type"], "choice");
    }

    #[test]
    fn at_most_twelve_elements_are_offered() {
        let many: Vec<_> = (0..20).map(|i| el("AXButton", &format!("b{i}"), i as f64 * 50.0, 0.0, 40.0, 20.0)).collect();
        let b = body("jev", "", "x", (0.0, 0.0), None, &many);
        assert_eq!(b["questions"]["target"]["criteria"].as_object().unwrap().len(), MAX_OPTIONS + 1);
    }

    #[test]
    fn answers_are_read_and_checked() {
        let ok = json!({"answers": {"target": {"type": "choice", "choice": "e1", "confidence": 0.91, "probabilities": {}}}});
        assert_eq!(parse(&ok, 3), Some((Pick::Element(1), 0.91)));
        let aim = json!({"answers": {"target": {"choice": "aim", "confidence": 0.8}}});
        assert_eq!(parse(&aim, 3), Some((Pick::Aim, 0.8)));
        // A key that wasn't offered, or no answer, is no pick.
        let bad = json!({"answers": {"target": {"choice": "e7", "confidence": 0.99}}});
        assert_eq!(parse(&bad, 3), None);
        assert_eq!(parse(&json!({"error": "unauthorized"}), 3), None);
    }

    #[test]
    fn options_are_nearest_first_without_hidden_links() {
        let field = el("AXTextField", "I'm looking for…", 213.0, 128.0, 280.0, 34.0);
        let skip = el("AXButton", "Skip to search", 164.0, 127.0, 140.0, 32.0);
        let far = el("AXLink", "Jobs", 900.0, 130.0, 40.0, 40.0);
        let away = el("AXLink", "Other display", 3000.0, 130.0, 40.0, 40.0);
        let o = options(vec![far.clone(), skip.clone(), field.clone(), field.clone(), away], (373.0, 143.0), "Search", (1470.0, 956.0));
        assert_eq!(o, vec![field, far]);
        let o = options(vec![skip.clone()], (373.0, 143.0), "Skip to search", (1470.0, 956.0));
        assert_eq!(o, vec![skip]);
    }

    #[test]
    fn only_unsure_clicks_are_asked_about() {
        use crate::ax::Check;
        let close = el("AXButton", "Close", 1354.0, 39.0, 26.0, 26.0);
        assert!(!unsure(&Check::Hit(close.clone()), (1360.0, 50.0)));
        assert!(unsure(&Check::Moved { to: close.clone(), from: None }, (1427.0, 72.0)));
        assert!(!unsure(&Check::Moved { to: close.clone(), from: None }, (1360.0, 50.0)));
        assert!(unsure(&Check::Unknown, (0.0, 0.0)));
        assert!(unsure(&Check::Wrong { under: close.clone() }, (1360.0, 50.0)));
        // A pick turns back into a check.
        assert_eq!(as_check(&Pick::Aim, std::slice::from_ref(&close), (1427.0, 72.0), None), Check::Unknown);
        assert_eq!(as_check(&Pick::Element(0), std::slice::from_ref(&close), (1360.0, 50.0), None), Check::Hit(close.clone()));
        assert!(matches!(as_check(&Pick::Element(0), &[close], (1427.0, 72.0), None), Check::Moved { .. }));
    }

    #[test]
    fn without_a_key_nothing_is_asked() {
        let cfg = DeciderConfig { api_key_env: "OPEN_SKYDIVE_TEST_NO_SUCH_KEY".into(), ..Default::default() };
        assert_eq!(choose(&cfg, "", "Close", (0.0, 0.0), None, &[]), None);
    }

    /// Real calls against Jev with the clicks that went wrong in real
    /// sessions. Needs TYPESAFE_API_KEY (or set JEV_BASE_URL, JEV_MODEL and
    /// JEV_KEY_ENV for OpenRouter).
    /// `cargo test --release jev_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn jev_probe() {
        let mut cfg = DeciderConfig { min_confidence: 0.0, ..Default::default() };
        if let Ok(u) = std::env::var("JEV_BASE_URL") {
            cfg.base_url = u;
        }
        if let Ok(m) = std::env::var("JEV_MODEL") {
            cfg.model = m;
        }
        if let Ok(k) = std::env::var("JEV_KEY_ENV") {
            cfg.api_key_env = k;
        }
        let strip = el("AXGroup", "", 86.0, 32.0, 1384.0, 41.0);
        let field = el("AXTextField", "I'm looking for…", 213.0, 128.0, 280.0, 34.0);
        let polish = el("AXButton", "Polish", 455.0, 873.0, 60.0, 26.0);
        let describe_box = el("AXTextField", "Describe your changes", 200.0, 873.0, 250.0, 26.0);
        // (request, target, aim, under, options, the right answer)
        type Case<'a> = (&'a str, &'a str, (f64, f64), Option<Element>, Vec<Element>, Pick);
        let cases: Vec<Case> = vec![
            (
                "search linkedin for data analyst jobs",
                "Search",
                (373.0, 143.0),
                Some(field.clone()),
                vec![field.clone(), el("AXButton", "Skip to search", 164.0, 127.0, 140.0, 32.0)],
                Pick::Element(0),
            ),
            (
                "close this popup",
                "Close",
                (1427.0, 72.0),
                Some(strip.clone()),
                vec![el("AXButton", "Close", 1354.0, 39.0, 26.0, 26.0), el("AXRadioButton", "Feed | LinkedIn", 1062.0, 32.0, 175.0, 41.0)],
                Pick::Aim,
            ),
            (
                "polish my draft",
                "Click on Polish button",
                (448.0, 885.0),
                Some(describe_box.clone()),
                vec![describe_box, polish],
                Pick::Element(1),
            ),
            (
                "go to the LinkedIn tab",
                "Feed | LinkedIn",
                (1142.0, 53.0),
                Some(strip),
                vec![
                    el("AXRadioButton", "Feed | LinkedIn", 1062.0, 32.0, 175.0, 41.0),
                    el("AXStaticText", "Feed | LinkedIn", 1075.0, 84.0, 232.0, 20.0),
                ],
                Pick::Element(0),
            ),
        ];
        let mut right = 0;
        for (req, target, aim, under, opts, want) in &cases {
            let t = Instant::now();
            let got = choose(&cfg, req, target, *aim, under.as_ref(), opts);
            println!("{target:?}: got {got:?}, want {want:?}, {:?}", t.elapsed());
            right += (got.as_ref() == Some(want)) as usize;
        }
        println!("jev_probe: {right}/{} right", cases.len());
    }
}
