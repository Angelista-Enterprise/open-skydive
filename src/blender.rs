//! Build things in Blender from a script instead of keystrokes.
//!
//! Blender's viewport has no accessibility tree and modelling takes hundreds
//! of precise steps, so pressing shortcuts from screenshots fails: on a real
//! call ("make a carrot cartoon character", then "a Ben 10 character") the
//! agent pressed select-all, delete and the Add menu about fifteen times,
//! wiped its own work each time, and said "done" over an empty viewport.
//!
//! Instead the model writes one Blender Python script (Blender's own
//! scripting interface; it accepts no other language). This module, all in
//! Rust, checks the script, runs it in a background Blender with a fixed
//! footer that frames the result and saves a .blend, sends any error back
//! so the model can fix it, and opens the saved file for the user.

use anyhow::{anyhow, bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A background Blender run that takes longer than this is stopped.
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
/// Scripts longer than this are refused (a voice call shouldn't need more).
const MAX_SCRIPT: usize = 60_000;
/// Lines of Blender's output sent back on an error.
const ERROR_LINES: usize = 25;
/// Marks the footer's one line of results in Blender's output.
const SUMMARY_TAG: &str = "SKYDIVE_SUMMARY ";

/// The Blender program, if installed.
pub fn binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("OPEN_SKYDIVE_BLENDER") {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let mut candidates = vec![PathBuf::from("/Applications/Blender.app/Contents/MacOS/Blender")];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("Applications/Blender.app/Contents/MacOS/Blender"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join("blender")));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Python modules a modelling script may import. Anything else (files,
/// processes, the network) is refused before Blender runs.
const ALLOWED_IMPORTS: &[&str] = &["bpy", "bmesh", "math", "mathutils", "random", "colorsys"];

/// Text that reaches outside the scene: the file system, other programs,
/// add-ons, Blender's own startup and handlers, or Python's escape hatches.
const BLOCKED: &[(&str, &str)] = &[
    ("__", "double-underscore names"),
    ("exec(", "exec"),
    ("eval(", "eval"),
    ("compile(", "compile"),
    ("open(", "opening files"),
    ("getattr(", "getattr"),
    ("setattr(", "setattr"),
    ("globals(", "globals"),
    ("locals(", "locals"),
    ("vars(", "vars"),
    ("input(", "input"),
    ("breakpoint(", "breakpoint"),
    ("bpy.ops.wm.", "bpy.ops.wm (files and windows; the result is saved for you)"),
    ("bpy.ops.script", "bpy.ops.script"),
    ("bpy.ops.preferences", "bpy.ops.preferences"),
    ("bpy.ops.extensions", "bpy.ops.extensions"),
    ("bpy.ops.import_", "importing files"),
    ("bpy.ops.export_", "exporting files"),
    ("bpy.ops.image.save", "saving images"),
    ("bpy.ops.render.render", "rendering to disk"),
    ("bpy.utils", "bpy.utils"),
    ("bpy.app", "bpy.app"),
    ("bpy.data.texts", "text blocks"),
    ("bpy.data.libraries", "linked libraries"),
    (".filepath", "file paths"),
    ("bpy.context.preferences", "preferences"),
];

/// Refuses a script that does more than build a scene. Not a sandbox, but
/// it keeps a script the model was talked into from touching files or
/// running programs.
pub fn check_script(code: &str) -> Result<(), String> {
    if code.trim().is_empty() {
        return Err("the script is empty".into());
    }
    if code.len() > MAX_SCRIPT {
        return Err(format!("the script is {} characters; keep it under {MAX_SCRIPT}", code.len()));
    }
    // `x = 1; import os` and `if x: import os` are imports too. The owner reads the script before it runs all the same.
    for line in code.split(['\n', '\r', ';', ':']) {
        let l = line.trim();
        let imported: Vec<&str> = if let Some(rest) = l.strip_prefix("import ") {
            rest.split(',').filter_map(|m| m.split_whitespace().next()).collect()
        } else if let Some(rest) = l.strip_prefix("from ") {
            rest.split_whitespace().next().into_iter().collect()
        } else {
            continue;
        };
        for m in imported {
            let root = m.split('.').next().unwrap_or(m);
            if !ALLOWED_IMPORTS.contains(&root) {
                return Err(format!(
                    "importing {m:?} is not allowed; only {} may be imported",
                    ALLOWED_IMPORTS.join(", ")
                ));
            }
        }
    }
    for (pat, what) in BLOCKED {
        if code.contains(pat) {
            return Err(format!("the script uses {what} ({pat:?}), which is not allowed in a modelling script"));
        }
    }
    Ok(())
}

/// What a successful run made.
#[derive(Debug, Clone, PartialEq)]
pub struct Built {
    pub blend: PathBuf,
    /// The footer's report, e.g. "7 objects: Head (MESH, 1.0×1.0×1.2 m), …".
    pub summary: String,
}

/// Python run after the model's script, in the same Blender. Fixed text,
/// the only Python this app carries: Blender has no other way to save a
/// file or set its view. `{BLEND}` is replaced with the output path.
const FOOTER: &str = r#"
import bpy, json
from mathutils import Vector
_sky_objs = list(bpy.context.scene.objects)
_sky_vis = [o for o in _sky_objs if o.type in {'MESH', 'CURVE', 'SURFACE', 'META', 'FONT', 'GPENCIL', 'GREASEPENCIL'}]
if not _sky_vis:
    raise RuntimeError("the script made no visible objects")
_sky_pts = [o.matrix_world @ Vector(c) for o in _sky_vis for c in o.bound_box]
_sky_lo = Vector((min(p.x for p in _sky_pts), min(p.y for p in _sky_pts), min(p.z for p in _sky_pts)))
_sky_hi = Vector((max(p.x for p in _sky_pts), max(p.y for p in _sky_pts), max(p.z for p in _sky_pts)))
_sky_center = (_sky_lo + _sky_hi) / 2
_sky_size = max((_sky_hi - _sky_lo).length, 0.1)
if not any(o.type == 'LIGHT' for o in _sky_objs):
    _sky_light = bpy.data.objects.new("Key Light", bpy.data.lights.new("Key Light", 'SUN'))
    _sky_light.rotation_euler = (0.8, 0.2, 0.6)
    bpy.context.scene.collection.objects.link(_sky_light)
if bpy.context.scene.camera is None:
    _sky_cam = bpy.data.objects.new("Camera", bpy.data.cameras.new("Camera"))
    bpy.context.scene.collection.objects.link(_sky_cam)
    _sky_cam.location = _sky_center + Vector((0.0, -1.0, 0.35)).normalized() * _sky_size * 2.2
    _sky_cam.rotation_euler = (_sky_center - _sky_cam.location).to_track_quat('-Z', 'Y').to_euler()
    bpy.context.scene.camera = _sky_cam
for _sky_screen in bpy.data.screens:
    for _sky_area in _sky_screen.areas:
        if _sky_area.type != 'VIEW_3D':
            continue
        for _sky_space in _sky_area.spaces:
            if _sky_space.type != 'VIEW_3D':
                continue
            try:
                _sky_space.shading.type = 'MATERIAL'
            except Exception:
                pass
            _sky_r = _sky_space.region_3d
            if _sky_r is not None:
                _sky_r.view_location = _sky_center
                _sky_r.view_distance = _sky_size * 1.6
                _sky_r.view_perspective = 'PERSP'
for _sky_o in bpy.context.selected_objects:
    _sky_o.select_set(False)
bpy.ops.wm.save_as_mainfile(filepath={BLEND})
def _sky_dims(o):
    d = o.dimensions
    return f"{d.x:.2f}x{d.y:.2f}x{d.z:.2f}"
print("SKYDIVE_SUMMARY " + json.dumps({
    "objects": len(_sky_vis),
    "size": [round(v, 2) for v in (_sky_hi - _sky_lo)],
    "parts": [f"{o.name} ({o.type.lower()}, {_sky_dims(o)})" for o in _sky_vis[:40]],
    "materials": sorted({s.material.name for o in _sky_vis for s in o.material_slots if s.material})[:20],
}))
"#;

/// Python's string literal for `s` (JSON's escaping is valid Python).
fn py_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// The program Blender runs: start from an empty scene, the model's
/// script (compiled under its own name, so error line numbers match what
/// the model wrote), then the footer.
fn wrapper(script: &Path, blend: &Path) -> String {
    format!(
        "import bpy\n\
         for _sky_o in list(bpy.data.objects):\n    bpy.data.objects.remove(_sky_o, do_unlink=True)\n\
         with open({script}, encoding='utf-8') as _sky_f:\n    _sky_code = _sky_f.read()\n\
         exec(compile(_sky_code, 'script.py', 'exec'), {{'__name__': '__main__'}})\n{footer}",
        script = py_string(&script.display().to_string()),
        footer = FOOTER.replace("{BLEND}", &py_string(&blend.display().to_string())),
    )
}

/// A file-name-safe version of the model's title.
fn file_stem(title: &str) -> String {
    let s: String = title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let s: String = s.chars().take(40).collect();
    if s.is_empty() { "model".into() } else { s }
}

/// Where saved models go: a folder the user can find.
pub fn out_dir() -> PathBuf {
    if let Ok(p) = std::env::var("OPEN_SKYDIVE_BLENDER_DIR") {
        return PathBuf::from(p);
    }
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Open Skydive")
        .join("Blender")
}

/// The useful end of Blender's output for an error: the Python traceback
/// if there is one, else the last lines.
pub fn error_tail(output: &str) -> String {
    let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines
        .iter()
        .rposition(|l| l.starts_with("Traceback"))
        .unwrap_or_else(|| lines.len().saturating_sub(ERROR_LINES));
    let tail: Vec<&str> = lines[start..]
        .iter()
        .copied()
        // Our wrapper's frames only confuse the model.
        .filter(|l| !l.contains("-run.py"))
        .take(ERROR_LINES)
        .collect();
    tail.join("\n")
}

/// The footer's report, in words for the model.
pub fn summary_from(output: &str) -> Option<String> {
    let line = output.lines().rev().find_map(|l| l.split_once(SUMMARY_TAG).map(|(_, r)| r))?;
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let n = v.get("objects")?.as_u64()?;
    let size = v
        .get("size")
        .and_then(|s| s.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_f64()).map(|x| format!("{x}")).collect::<Vec<_>>().join("×"))
        .unwrap_or_default();
    let parts = v
        .get("parts")
        .and_then(|p| p.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
        .unwrap_or_default();
    let materials = v
        .get("materials")
        .and_then(|p| p.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
        .unwrap_or_default();
    let mut s = format!("{n} object{}", if n == 1 { "" } else { "s" });
    if !size.is_empty() {
        s.push_str(&format!(", {size} m overall"));
    }
    if !parts.is_empty() {
        s.push_str(&format!(": {parts}"));
    }
    s.push_str(if materials.is_empty() { ". No materials." } else { ". Materials: " });
    s.push_str(&materials);
    Some(s)
}

/// Runs `program` with `args`, stopping it after `timeout`. Returns
/// whether it succeeded and everything it printed.
fn run_with_timeout(program: &Path, args: &[&str], timeout: Duration) -> Result<(bool, String)> {
    let mut child = crate::apart::command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", program.display()))?;
    // Read both pipes on threads so a chatty Blender can't fill one and stall.
    let mut out = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
    let mut err = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = format!("{}\n{}", out_t.join().unwrap_or_default(), err_t.join().unwrap_or_default());
    match status {
        Some(st) => Ok((st.success(), text)),
        None => bail!("Blender took longer than {}s; make the script simpler", timeout.as_secs()),
    }
}

/// Checks and runs `code` in a background Blender and saves the result.
/// On a script error, the error says what Blender printed.
pub fn build(blender: &Path, code: &str, title: &str, dir: &Path) -> Result<Built> {
    check_script(code).map_err(|e| anyhow!("{e}"))?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let stem = format!("{}-{}", file_stem(title), chrono::Local::now().format("%Y%m%d-%H%M%S"));
    let script = dir.join(format!("{stem}.py"));
    let runner = dir.join(format!("{stem}-run.py"));
    let blend = dir.join(format!("{stem}.blend"));
    std::fs::write(&script, code)?;
    std::fs::write(&runner, wrapper(&script, &blend))?;
    let runner_s = runner.display().to_string();
    let (ok, output) = run_with_timeout(
        blender,
        &["--background", "--factory-startup", "--python-exit-code", "1", "--python", &runner_s],
        RUN_TIMEOUT,
    )?;
    let _ = std::fs::remove_file(&runner);
    if !ok || !blend.is_file() {
        bail!("the script failed in Blender:\n{}", error_tail(&output));
    }
    let summary = summary_from(&output).unwrap_or_else(|| "the model was saved".into());
    Ok(Built { blend, summary })
}

/// Opens a saved model in Blender for the user (the running Blender if
/// there is one).
pub fn open(blender: &Path, blend: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        // The .app bundle that holds the binary, so macOS reuses its window.
        let app = blender.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
        let mut cmd = Command::new("open");
        match app {
            Some(app) => cmd.arg("-a").arg(app),
            None => cmd.arg("-a").arg("Blender"),
        };
        let st = cmd.arg(blend).status().context("running open")?;
        if !st.success() {
            bail!("macOS could not open {}", blend.display());
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Command::new(blender)
            .arg(blend)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("starting {}", blender.display()))?;
        Ok(())
    }
}

/// The `blender_script` tool: build, then open. The text is the tool result.
pub fn run(code: &str, title: Option<&str>) -> String {
    let Some(blender) = binary() else {
        return "error: Blender is not installed (looked in /Applications and on PATH). Tell the user.".into();
    };
    let title = title.filter(|t| !t.trim().is_empty()).unwrap_or("model");
    match build(&blender, code, title, &out_dir()) {
        Ok(built) => {
            log::info!("blender: built {} ({})", built.blend.display(), built.summary);
            let opened = match open(&blender, &built.blend) {
                Ok(()) => "Blender is opening it".to_string(),
                Err(e) => format!("but opening it failed ({e:#}); tell the user where it is"),
            };
            format!(
                "ok; the script ran and saved {} ({}), and {opened}, framed on the model in Material \
                 Preview. Look at the screen to check it. If Blender asks to save the current file, \
                 that's the previous scene. To change anything, call blender_script again with the \
                 whole updated script: each run starts from an empty scene. Don't use shortcuts to edit it.",
                built.blend.display(),
                built.summary
            )
        }
        Err(e) => {
            log::info!("blender: script refused or failed: {}", crate::tools::ellipsize(&format!("{e:#}"), 300));
            format!(
                "error: {e:#}\nNothing was opened. Fix the script and call blender_script again with the \
                 whole script."
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "import bpy, math\nfrom mathutils import Vector\n\
        bpy.ops.mesh.primitive_uv_sphere_add(radius=1, location=(0, 0, 1))\n\
        head = bpy.context.active_object\nhead.name = 'Head'\n\
        mat = bpy.data.materials.new('Skin')\nhead.data.materials.append(mat)\n";

    #[test]
    fn modelling_scripts_pass() {
        assert_eq!(check_script(GOOD), Ok(()));
        assert_eq!(check_script("import bmesh\nimport random as r\nfrom math import pi\n"), Ok(()));
    }

    #[test]
    fn scripts_that_leave_the_scene_are_refused() {
        for bad in [
            "import os\nos.system('rm -rf ~')",
            "import subprocess",
            "x = 1; import os; os.system('id')",
            "if True: import os",
            "import bpy, socket",
            "from urllib import request",
            "__import__('os')",
            "x = open('/etc/passwd').read()",
            "bpy.ops.wm.quit_blender()",
            "bpy.utils.register_class(X)",
            "bpy.app.handlers.load_post.append(f)",
            "bpy.data.texts['x'].as_module()",
            "getattr(bpy, 'ops')",
            "",
        ] {
            assert!(check_script(bad).is_err(), "should refuse: {bad:?}");
        }
        assert!(check_script(&"x = 1\n".repeat(MAX_SCRIPT)).is_err());
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_stem("Ben 10: Heatblast!"), "ben-10-heatblast");
        assert_eq!(file_stem("../../etc"), "etc");
        assert_eq!(file_stem("   "), "model");
    }

    #[test]
    fn paths_become_python_strings() {
        let w = wrapper(Path::new("/tmp/a \"b\".py"), Path::new("/tmp/o.blend"));
        assert!(w.contains(r#"open("/tmp/a \"b\".py""#));
        assert!(w.contains(r#"save_as_mainfile(filepath="/tmp/o.blend")"#));
        assert!(!w.contains("{BLEND}"));
    }

    #[test]
    fn errors_show_the_traceback() {
        let out = "Blender 5.3.1\nRead prefs\nTraceback (most recent call last):\n  \
            File \"/x/ben-run.py\", line 5, in <module>\n  File \"script.py\", line 3, in <module>\n\
            NameError: name 'hed' is not defined\nBlender quit\n";
        let t = error_tail(out);
        assert!(t.starts_with("Traceback"));
        assert!(t.contains("script.py\", line 3"));
        assert!(t.contains("NameError"));
        assert!(!t.contains("-run.py"));
    }

    #[test]
    fn summary_reads_the_footer() {
        let out = "noise\nSKYDIVE_SUMMARY {\"objects\": 2, \"size\": [1.0, 1.0, 2.5], \
            \"parts\": [\"Head (mesh, 1.00x1.00x1.00)\", \"Body (mesh, 1.00x1.00x1.50)\"], \"materials\": [\"Skin\"]}\n";
        assert_eq!(
            summary_from(out).unwrap(),
            "2 objects, 1×1×2.5 m overall: Head (mesh, 1.00x1.00x1.00), Body (mesh, 1.00x1.00x1.50). Materials: Skin"
        );
        assert_eq!(summary_from("nothing here"), None);
    }

    /// Runs only where Blender is installed (not in CI).
    #[test]
    fn builds_in_real_blender() {
        let Some(blender) = binary() else { return };
        let dir = std::env::temp_dir().join(format!("skydive-blender-test-{}", std::process::id()));
        let built = build(&blender, GOOD, "test head", &dir).expect("good script builds");
        assert!(built.blend.is_file());
        assert!(built.summary.starts_with("1 object"), "{}", built.summary);
        assert!(built.summary.contains("Head"), "{}", built.summary);

        let err = build(&blender, "import bpy\nbpy.ops.mesh.primitive_cube_add()\nhed.scale = 2\n", "broken", &dir)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("NameError"), "{msg}");
        assert!(msg.contains("line 3"), "{msg}");

        let err = build(&blender, "import bpy\nx = 1\n", "empty", &dir).unwrap_err();
        assert!(format!("{err:#}").contains("no visible objects"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The example in the bundled skill, as the model would send it.
    fn skill_example() -> &'static str {
        let skill = include_str!("../skills/blender/SKILL.md");
        let start = skill.find("```python\n").expect("example block") + "```python\n".len();
        let len = skill[start..].find("```").expect("end of example");
        &skill[start..start + len]
    }

    #[test]
    fn the_skill_example_passes_the_check() {
        assert_eq!(check_script(skill_example()), Ok(()));
    }

    /// Runs only where Blender is installed (not in CI).
    #[test]
    fn the_skill_example_builds_a_character() {
        let Some(blender) = binary() else { return };
        let dir = std::env::temp_dir().join(format!("skydive-blender-example-{}", std::process::id()));
        let built = build(&blender, skill_example(), "hero", &dir).expect("the example builds");
        let n: u32 = built.summary.split(' ').next().unwrap().parse().unwrap();
        assert!(n >= 30, "{}", built.summary);
        for name in ["Head", "Hair Spike", "Wrist Gadget", "Shoe"] {
            assert!(built.summary.contains(name), "{name} missing: {}", built.summary);
        }
        assert!(built.summary.contains("Skin"), "{}", built.summary);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
