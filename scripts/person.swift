// A made-up person for scripts/background-round.mjs: types a known text and moves the pointer in the app in front, and notes
// what it did not do itself. It reads no text of the screen.
//
//   person check                 may this program type and move the pointer here? Nothing is typed.
//   person work <x> <y> <text>   types the text again and again and circles around x, y, until its input closes.
//                                Then one line of JSON: what it typed, and each change that was not its own.
//   person click <x> <y>         one click there, and the time it went out. The same: scroll <x> <y>, and key <x> <y>,
//                                which presses the arrow down in the app in front.
//   person letgo                 no modifier key is down any more
//   person windows               the windows from front to back: app, number and place. No titles.
//   person read <bundle>         the text in the front document of that app, one the round made itself.
import AppKit

setvbuf(stdout, nil, _IOLBF, 0)
let args = CommandLine.arguments
let mode = args.count > 1 ? args[1] : ""
func now() -> Double { Date().timeIntervalSince1970 }
func pointer() -> CGPoint { CGEvent(source: nil)?.location ?? .zero }
func front() -> String { NSWorkspace.shared.frontmostApplication?.bundleIdentifier ?? "none" }
/// As from the hardware: only what this source sends counts as a person's own input for a program that asks macOS for it.
let hardware = CGEventSource(stateID: .hidSystemState)
func since(_ t: CGEventType) -> Double { CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: t) }
/// The modifier keys that macOS holds for down, for the hardware and for the session. An arrow key carries fn (0x800000), and
/// fn+E and fn+D are shortcuts: after one arrow key each "e" and "d" of this person was gone (2026-12-27).
func flags() -> [String] { [CGEventSourceStateID.hidSystemState, .combinedSessionState].map { "0x" + String(CGEventSource.flagsState($0).rawValue, radix: 16) } }
func letGo() {
    let e = CGEvent(source: hardware)
    e?.type = .flagsChanged
    e?.flags = []
    e?.post(tap: .cghidEventTap)
}
func wait(_ s: Double) { RunLoop.main.run(until: Date().addingTimeInterval(s)) }
func line(_ o: [String: Any]) { print(String(data: try! JSONSerialization.data(withJSONObject: o, options: [.sortedKeys]), encoding: .utf8)!) }

if mode == "check" {
    line(["may": CGPreflightPostEventAccess(), "reads": AXIsProcessTrusted(), "front": front(), "flags": flags()])
    exit(0)
}
if mode == "letgo" {
    letGo()
    wait(0.1)
    line(["flags": flags()])
    exit(0)
}
if mode == "windows" {
    let all = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    for w in all where w[kCGWindowLayer as String] as? Int == 0 {
        guard let pid = w[kCGWindowOwnerPID as String] as? pid_t, let b = w[kCGWindowBounds as String] as? [String: Double] else { continue }
        let app = NSRunningApplication(processIdentifier: pid)?.bundleIdentifier ?? ""
        line(["app": app, "id": w[kCGWindowNumber as String] ?? 0, "x": b["X"] ?? 0, "y": b["Y"] ?? 0, "w": b["Width"] ?? 0, "h": b["Height"] ?? 0])
    }
    exit(0)
}
if mode == "read", args.count == 3 {
    func get(_ e: AXUIElement, _ a: String) -> CFTypeRef? { var v: CFTypeRef?; AXUIElementCopyAttributeValue(e, a as CFString, &v); return v }
    func area(_ e: AXUIElement, _ depth: Int) -> String? {
        if get(e, "AXRole") as? String == "AXTextArea" { return get(e, "AXValue") as? String ?? "" }
        return depth == 0 ? nil : (get(e, "AXChildren") as? [AXUIElement] ?? []).lazy.compactMap { area($0, depth - 1) }.first
    }
    let app = NSRunningApplication.runningApplications(withBundleIdentifier: args[2]).first.map { AXUIElementCreateApplication($0.processIdentifier) }
    let window = app.flatMap { get($0, "AXMainWindow") ?? (get($0, "AXWindows") as? [AXUIElement])?.first }
    line(["text": window.flatMap { area($0 as! AXUIElement, 6) } ?? "(no document)"])
    exit(0)
}
guard args.count >= 4, let x = Double(args[2]), let y = Double(args[3]), CGPreflightPostEventAccess() else {
    line(["error": "wrong use, or this program may not type here"])
    exit(1)
}
if mode == "key" || mode == "scroll" {
    if mode == "scroll" {
        CGEvent(mouseEventSource: hardware, mouseType: .mouseMoved, mouseCursorPosition: CGPoint(x: x, y: y), mouseButton: .left)?.post(tap: .cghidEventTap)
        wait(0.05)
        CGEvent(scrollWheelEvent2Source: hardware, units: .line, wheelCount: 1, wheel1: -1, wheel2: 0, wheel3: 0)?.post(tap: .cghidEventTap)
    } else {
        for down in [true, false] { CGEvent(keyboardEventSource: hardware, virtualKey: 125, keyDown: down)?.post(tap: .cghidEventTap) }
        letGo()
    }
    wait(0.05)
    let seen = since(mode == "key" ? .keyDown : .scrollWheel)
    line(["counts_as_a_person": seen < 1, "since": seen, "front": front(), "flags": flags()])
    exit(0)
}
if mode == "click" {
    let at = CGPoint(x: x, y: y)
    CGEvent(mouseEventSource: hardware, mouseType: .mouseMoved, mouseCursorPosition: at, mouseButton: .left)?.post(tap: .cghidEventTap)
    wait(0.05)
    for t in [CGEventType.leftMouseDown, .leftMouseUp] {
        CGEvent(mouseEventSource: hardware, mouseType: t, mouseCursorPosition: at, mouseButton: .left)?.post(tap: .cghidEventTap)
        wait(0.03)
    }
    let seen = since(.leftMouseDown)
    wait(0.3)
    line(["clicked": now(), "counts_as_a_person": seen < 1, "since": seen, "front": front()])
    exit(0)
}
let text = Array(args.dropFirst(4).joined(separator: " "))
var over = false
Thread.detachNewThread {
    while readLine() != nil {}
    over = true
}
var spaces = 0
NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.activeSpaceDidChangeNotification, object: nil, queue: .main) { _ in spaces += 1 }
let clip = NSPasteboard.general.changeCount
let mine = front()
let held = flags()
var (typed, fronts, moves): (String, [[String: Any]], [[String: Any]]) = ("", [], [])
var (last, set, step) = (mine, CGPoint(x: x, y: y), 0)
CGWarpMouseCursorPosition(set)
wait(0.2)
line(["ready": mine])
while !over || step % text.count != 0 {
    let app = front()
    if app != last { fronts.append(["at": now(), "app": app]); last = app }
    let p = pointer()
    if abs(p.x - set.x) > 2 || abs(p.y - set.y) > 2 { moves.append(["at": now(), "x": p.x, "y": p.y]) }
    // It types only in its own app: what comes while another one is in front would go there.
    if app == mine {
        let c = String(text[step % text.count])
        for down in [true, false] {
            let e = CGEvent(keyboardEventSource: hardware, virtualKey: 0, keyDown: down)
            let u = Array(c.utf16)
            e?.keyboardSetUnicodeString(stringLength: u.count, unicodeString: u)
            e?.flags = []
            e?.post(tap: .cghidEventTap)
        }
        typed += c
        step += 1
    } else if over { break }
    let a = Double(step) / 12
    set = CGPoint(x: x + 60 * cos(a), y: y + 40 * sin(a))
    CGEvent(mouseEventSource: hardware, mouseType: .mouseMoved, mouseCursorPosition: set, mouseButton: .left)?.post(tap: .cghidEventTap)
    wait(0.09)
}
wait(0.3)
line(["flags": held + flags(), "keys_count_as_a_person": since(.keyDown) < 5, "typed": typed, "app": mine, "fronts": fronts, "moves": moves, "spaces": spaces, "clipboard": NSPasteboard.general.changeCount - clip])
