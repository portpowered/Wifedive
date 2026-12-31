// One request per launch. The Rust engine owns sessions, grants and observation expiry.
import Cocoa
import CryptoKit
import ScreenCaptureKit

typealias Object = [String: Any]

func finish(_ value: Any) -> Never {
    guard let data = try? JSONSerialization.data(withJSONObject: value) else { exit(1) }
    FileHandle.standardOutput.write(data)
    exit(0)
}

func fail(_ reason: String) -> Never { finish(["error": reason]) }

// One request per process. Start this clock before any system lookup.
// An app can be slow to respond to Accessibility. Never send fresh input
// on behalf of a dead worker, even if it died before this helper started.
struct InputLease {
    let parent = getppid()
    let deadline = DispatchTime.now() + .seconds(2)

    func check(parent current: pid_t = getppid(), now: DispatchTime = .now()) {
        guard parent > 1, current == parent, now < deadline else { fail("failed") }
    }
}

let lease = InputLease()

func active() -> Bool {
    guard let s = CGSessionCopyCurrentDictionary() as? Object else { return false }
    return s["kCGSSessionOnConsoleKey"] as? Bool == true && s["CGSSessionScreenIsLocked"] as? Bool != true
}

struct Window {
    let pid: pid_t
    let number: CGWindowID
    let app: NSRunningApplication
    let id: String
    let title: String
    let bounds: CGRect
    var key: String {
        let raw = "\(pid)-\(number)-\(app.launchDate?.timeIntervalSince1970 ?? 0)"
        return Data(SHA256.hash(data: Data(raw.utf8))).base64EncodedString()
    }
    var epoch: UInt64 {
        // Deterministic across helper launches, including changes of display scale.
        let geometry = "\(bounds)-\(NSScreen.screens.map { ($0.frame, $0.backingScaleFactor) })"
        return geometry.utf8.reduce(0) { ($0 &* 16777619) ^ UInt64($1) } >> 12
    }
    var info: Object { ["windowId": key, "appId": id, "title": title, "epoch": epoch] }
}

func windows() -> [Window] {
    let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [Object] ?? []
    return rows.compactMap { row in
        guard row["kCGWindowLayer"] as? Int == 0,
              let pid = row["kCGWindowOwnerPID"] as? pid_t,
              let number = row["kCGWindowNumber"] as? CGWindowID,
              let app = NSRunningApplication(processIdentifier: pid), let id = app.bundleIdentifier,
              let box = row["kCGWindowBounds"] as? Object, let rect = CGRect(dictionaryRepresentation: box as CFDictionary),
              rect.width > 1, rect.height > 1 else { return nil }
        return Window(pid: pid, number: number, app: app, id: id, title: row["kCGWindowName"] as? String ?? "", bounds: rect)
    }
}

@available(macOS 14, *)
func capture(_ w: Window) async throws {
    guard CGPreflightScreenCaptureAccess() else { fail("permission") }
    let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
    guard let source = content.windows.first(where: { $0.windowID == w.number && $0.owningApplication?.processID == w.pid && $0.owningApplication?.bundleIdentifier == w.id }) else { fail("stale") }
    let cfg = SCStreamConfiguration()
    cfg.width = Int(w.bounds.width)
    cfg.height = Int(w.bounds.height)
    cfg.showsCursor = false
    cfg.ignoreShadowsSingleWindow = true
    cfg.scalesToFit = true
    let image = try await SCScreenshotManager.captureImage(contentFilter: SCContentFilter(desktopIndependentWindow: source), configuration: cfg)
    guard windows().contains(where: { $0.key == w.key && $0.epoch == w.epoch }), active() else { fail("stale") }
    let rep = NSBitmapImageRep(cgImage: image)
    for quality in [0.85, 0.60, 0.35, 0.15] {
        if let bytes = rep.representation(using: .jpeg, properties: [.compressionFactor: quality]), bytes.count <= 384*1024 {
            finish(["window": w.info, "width": image.width, "height": image.height, "image": bytes.base64EncodedString()] as Object)
        }
    }
    fail("capture")
}

let modifiers: [String: (CGKeyCode, CGEventFlags)] = [
    "ctrl": (59, .maskControl), "control": (59, .maskControl), "shift": (56, .maskShift), "alt": (58, .maskAlternate),
    "option": (58, .maskAlternate), "meta": (55, .maskCommand), "command": (55, .maskCommand), "cmd": (55, .maskCommand),
    "win": (55, .maskCommand), "super": (55, .maskCommand)]

let specialKeys: [String: CGKeyCode] = ["enter":36,"return":36,"tab":48,"space":49,"backspace":51,"esc":53,"escape":53,
    "delete":117,"del":117,"insert":114,"ins":114,"home":115,"end":119,"pageup":116,"page_up":116,"pgup":116,
    "pagedown":121,"page_down":121,"pgdn":121,"left":123,"arrowleft":123,"right":124,"arrowright":124,"down":125,"arrowdown":125,
    "up":126,"arrowup":126,"capslock":57,"menu":110,"contextmenu":110,"plus":24,"minus":27,"`":50,
    "f1":122,"f2":120,"f3":99,"f4":118,"f5":96,"f6":97,"f7":98,"f8":100,"f9":101,"f10":109,"f11":103,"f12":111,
    "f13":105,"f14":107,"f15":113,"f16":106,"f17":64,"f18":79,"f19":80,"f20":90]

/// Letters, digits and punctuation at the place of their key code, by the US keyboard.
let plainKeys = Array("asdfhgzxcv_bqweryt123465=97-80]ou[ip_lj'k;\\,/nm.")

func keyCode(_ name: String) -> CGKeyCode? {
    if let code = modifiers[name]?.0 ?? specialKeys[name] { return code }
    guard name != "_", let place = plainKeys.firstIndex(where: { String($0) == name }) else { return nil }
    return CGKeyCode(place)
}

func flags(_ keys: [String]) -> CGEventFlags {
    keys.reduce(into: []) { all, key in if let flag = modifiers[key]?.1 { all.insert(flag) } }
}

/// Presses or lets go of one key. `held` is what is down once it is done.
func key(_ name: String, _ down: Bool, _ held: [String]) {
    guard let code = keyCode(name) else { fail("unsupported") }
    guard postKey(code, down, held) else { fail("failed") }
}

func postKey(_ code: CGKeyCode, _ down: Bool, _ held: [String]) -> Bool {
    guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else { return false }
    event.flags = flags(held)
    if down { lease.check() }
    event.post(tap: .cgSessionEventTap)
    return true
}

func type(_ text: String, _ w: Window) {
    var chunks = [[UniChar]]()
    var chunk = [UniChar]()
    for scalar in text.unicodeScalars {
        if chunk.count > 17 { chunks.append(chunk); chunk = [] }
        chunk.append(contentsOf: scalar.utf16)
    }
    if !chunk.isEmpty { chunks.append(chunk) }
    for chunk in chunks { stroke(0, [], chunk, w) }
}

func press(_ chords: [String], _ held: [String], _ w: Window) {
    // Every name is checked before the first key goes down.
    let strokes = chords.map { chord -> (CGKeyCode, CGEventFlags) in
        let names = chord.lowercased().components(separatedBy: "+")
        guard let last = names.last, let code = keyCode(last), names.dropLast().allSatisfy({ modifiers[$0] != nil }) else { fail("unsupported") }
        return (code, flags(names + held))
    }
    for (code, flags) in strokes { stroke(code, flags, [], w) }
}

func stroke(_ code: CGKeyCode, _ flags: CGEventFlags, _ text: [UniChar], _ w: Window) {
    guard active(), focused(w) else { fail("failed") }
    // Prepare both edges before sending either one.
    guard let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true),
          let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false) else { fail("failed") }
    for event in [down, up] {
        event.flags = flags
        if !text.isEmpty { event.keyboardSetUnicodeString(stringLength: text.count, unicodeString: text) }
    }
    lease.check()
    down.postToPid(w.pid)
    up.postToPid(w.pid)
}

func focused(_ w:Window) -> Bool {
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier == w.pid
    let top = windows().first(where: { $0.pid == w.pid })?.key == w.key
    return front && top
}

func pointer() -> CGPoint {
    guard let at = CGEvent(source: nil)?.location else { fail("failed") }
    return at
}

/// Posts one mouse event, with the modifiers that are held.
func mouse(_ name: String, _ edge: Int, _ at: CGPoint, _ held: [String], _ w: Window?, _ n: Int = 1) {
    guard postMouse(name, edge, at, held, w, n) else { fail("failed") }
}

func postMouse(_ name: String, _ edge: Int, _ at: CGPoint, _ held: [String], _ w: Window?, _ n: Int) -> Bool {
    let button: CGMouseButton = name == "right" ? .right : name == "middle" ? .center : .left
    // Down, dragged, up, moved.
    let types: [CGEventType] = button == .left ? [.leftMouseDown, .leftMouseDragged, .leftMouseUp, .mouseMoved] :
        button == .right ? [.rightMouseDown, .rightMouseDragged, .rightMouseUp, .mouseMoved] :
        [.otherMouseDown, .otherMouseDragged, .otherMouseUp, .mouseMoved]
    guard let e = CGEvent(mouseEventSource: nil, mouseType: types[edge], mouseCursorPosition: at, mouseButton: button) else { return false }
    e.flags = flags(held)
    if edge != 3 { e.setIntegerValueField(.mouseEventClickState, value: Int64(n)) }
    if let w {
        e.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(w.number))
        e.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(w.number))
    }
    if edge != 2 { lease.check() }
    e.post(tap: .cgSessionEventTap)
    return true
}

/// Attempt every release even if an earlier event could not be constructed.
/// Release buttons at the current pointer and keys in reverse order.
func release(_ buttons: [String], _ keys: [String]) -> Bool {
    var complete = true
    for name in buttons {
        guard let at = CGEvent(source: nil)?.location, postMouse(name, 2, at, keys, nil, 1) else {
            complete = false
            continue
        }
    }
    var left = keys
    while let name = left.popLast() {
        guard let code = keyCode(name), postKey(code, false, left) else {
            complete = false
            continue
        }
    }
    return complete
}

/// Quartz targets the visible window at the pointer. Refuse obscured points.
func uncovered(_ p: CGPoint, _ w: Window) -> Bool {
    var element: AXUIElement?
    var pid: pid_t = 0
    let system = AXUIElementCreateSystemWide()
    guard AXUIElementSetMessagingTimeout(system, 0.5) == .success,
          AXUIElementCopyElementAtPosition(system, Float(p.x), Float(p.y), &element) == .success,
          let element, AXUIElementGetPid(element, &pid) == .success else { return false }
    return pid == w.pid && windows().first(where: { $0.bounds.contains(p) })?.key == w.key
}

/// Does one input and answers with what the caller needs for the next.
func input(_ request: Object, _ w: Window) -> Object {
    guard AXIsProcessTrusted(), CGPreflightPostEventAccess() else { fail("permission") }
    guard let action = request["input"] as? Object, let kind = action["type"] as? String else { fail("unsupported") }
    let buttons = request["buttons"] as? [String] ?? []
    let keys = request["keys"] as? [String] ?? []
    let args = action["args"] as? Object ?? [:]
    let name = action["args"] as? String ?? ""
    // A release harms no window, so it is sent whatever is in front.
    if kind == "button-up" { mouse(name, 2, pointer(), keys, nil); return [:] }
    if kind == "key-up" { key(name, false, keys.filter { $0 != name }); return [:] }
    let dragging = args["dragging"] as? Bool == true
    guard let expected = request["window"] as? Object, expected["appId"] as? String == w.id else { fail("stale") }
    // While dragging the window may be moving with the pointer.
    guard dragging || (expected["epoch"] as? UInt64 == w.epoch && focused(w)) else { fail("stale") }
    var origin = w.bounds.origin
    if dragging, let from = request["origin"] as? Object, let x = from["x"] as? CGFloat, let y = from["y"] as? CGFloat {
        origin = CGPoint(x: x, y: y)
    }
    /// The place an input names, or where the pointer is, once it is known to be the window's.
    func place(_ value: Any?) -> CGPoint {
        var at = pointer()
        if let p = value as? Object {
            guard let x = p["x"] as? CGFloat, let y = p["y"] as? CGFloat else { fail("unsupported") }
            at = CGPoint(x: origin.x + x, y: origin.y + y)
        }
        guard uncovered(at, w) else { fail("stale") }
        return at
    }
    switch kind {
    case "type-text": type(name, w)
    case "press-keys": press(action["args"] as? [String] ?? [], keys, w)
    case "key-down": key(name, true, keys)
    case "move-pointer":
        let to = place(args["to"])
        if dragging, let button = buttons.first { mouse(button, 1, to, keys, w) } else { mouse("left", 3, to, keys, w) }
    case "button-down":
        mouse(name, 0, place(nil), keys, w)
        return ["origin": ["x": origin.x, "y": origin.y]]
    case "scroll":
        guard let dy = args["dy"] as? Int32, let dx = args["dx"] as? Int32,
              let e = CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 2, wheel1: -dy, wheel2: -dx, wheel3: 0) else { fail("failed") }
        let at = place(args["at"])
        if args["at"] is Object { mouse("left", 3, at, keys, w) }
        e.location = at
        e.flags = flags(keys)
        e.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(w.number))
        e.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(w.number))
        lease.check()
        e.post(tap: .cgSessionEventTap)
    case "click":
        guard let button = args["button"] as? String, let count = args["count"] as? Int, count > 0 else { fail("unsupported") }
        let at = place(args["at"])
        if args["at"] is Object { mouse("left", 3, at, keys, w) }
        for n in 1...count {
            mouse(button, 0, at, keys, w, n)
            // Let polling applications observe both edges at 30 fps.
            Thread.sleep(forTimeInterval: 0.075)
            mouse(button, 2, at, keys, w, n)
        }
    default: fail("unsupported")
    }
    return [:]
}

/// An installed application by its bundle ID, or by the name Finder shows.
@MainActor func installed(_ name: String) -> URL? {
    if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: name) { return url }
    let wanted = name.lowercased()
    let folders = FileManager.default.urls(for: .applicationDirectory, in: .allDomainsMask)
        + [URL(fileURLWithPath: "/System/Applications/Utilities"), URL(fileURLWithPath: "/Applications/Utilities")]
    for folder in folders {
        let found = (try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)) ?? []
        if let app = found.first(where: { $0.pathExtension == "app" && $0.deletingPathExtension().lastPathComponent.lowercased() == wanted }) { return app }
    }
    return nil
}

func identity(_ url: URL?) -> Never {
    guard let url, let id = Bundle(url: url)?.bundleIdentifier else { fail("stale") }
    finish(["appId": id, "name": url.deletingPathExtension().lastPathComponent])
}

#if !PORTOS_TEST_INPUT_LEASE
@main
#endif
struct Main {
    @MainActor static func main() async {
        alarm(12)
        guard let req = try? JSONSerialization.jsonObject(with: FileHandle.standardInput.readDataToEndOfFile()) as? Object else { exit(1) }
        // Leave enough of the worker's stop budget to send key and
        // button releases. Capture has its own longer, read-only deadline.
        if let op = req["op"] as? String, op != "observe" {
            alarm(2)
            if ["act", "launch", "focus"].contains(op) {
                guard (req["workerPid"] as? pid_t) == lease.parent else { fail("failed") }
                lease.check()
            }
        }
        if req["op"] as? String == "status" {
            finish(["available":active(), "screen":CGPreflightScreenCaptureAccess(), "input":AXIsProcessTrusted() && CGPreflightPostEventAccess()])
        }
        if req["op"] as? String == "idle" {
            // Even in HID state, the all-events clock resets when we post text
            // to a PID. The individual hardware clocks distinguish those posts
            // from physical input, including input concurrent with our own.
            let inputs: [CGEventType] = [
                .keyDown, .keyUp, .flagsChanged, .mouseMoved, .scrollWheel,
                .leftMouseDown, .leftMouseUp, .leftMouseDragged,
                .rightMouseDown, .rightMouseUp, .rightMouseDragged,
                .otherMouseDown, .otherMouseUp, .otherMouseDragged,
                .tabletPointer, .tabletProximity,
            ]
            let times = inputs.map { CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: $0) }
            guard let idle = times.min() else { fail("unsupported") }
            finish(["seconds": idle])
        }
        if req["op"] as? String == "release" {
            // Quartz gives no result for post(). Still try every release when
            // access changes, but never claim success without permission.
            let permitted = AXIsProcessTrusted() && CGPreflightPostEventAccess()
            let complete = release(req["buttons"] as? [String] ?? [], req["keys"] as? [String] ?? [])
            try? await Task.sleep(for: .milliseconds(100))
            guard permitted, AXIsProcessTrusted(), CGPreflightPostEventAccess() else { fail("permission") }
            guard complete else { fail("failed") }
            finish([:] as Object)
        }
        guard active() else { fail("permission") }
        let all = windows()
        let key = req["id"] as? String ?? (req["window"] as? Object)?["windowId"] as? String
        switch req["op"] as? String {
        case "windows": finish(all.map(\.info))
        case "apps":
            var seen = Set<String>()
            finish(all.filter { seen.insert($0.id).inserted }.map { ["appId": $0.id, "name": $0.app.localizedName ?? $0.id] })
        case "launch":
            guard let id = req["app"] as? String, let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: id) else { fail("stale") }
            do {
                if let text = req["url"] as? String {
                    guard let page = URL(string: text) else { fail("unsupported") }
                    lease.check()
                    _ = try await NSWorkspace.shared.open([page], withApplicationAt: url, configuration: .init())
                } else {
                    lease.check()
                    _ = try await NSWorkspace.shared.openApplication(at: url, configuration: .init())
                }
            } catch { fail("failed") }
        case "resolve": identity(installed(req["app"] as? String ?? ""))
        case "browser": identity(URL(string: "https://example.com").flatMap { NSWorkspace.shared.urlForApplication(toOpen: $0) })
        default:
            guard let w = all.first(where: { $0.key == key }) else { fail("stale") }
            switch req["op"] as? String {
            case "observe":
                if #available(macOS 14, *) {
                    do { try await capture(w) } catch { fail("capture") }
                } else { fail("unsupported") }
            case "focus":
                guard all.first(where: { $0.pid == w.pid })?.key == key else { fail("unsupported") }
                lease.check()
                guard w.app.activate(options: []) else { fail("failed") }
            case "act":
                let done = input(req, w)
                // Keep the event source alive through dispatch to the target.
                try? await Task.sleep(for: .milliseconds(100))
                finish(done)
            default: fail("unsupported")
            }
        }
        finish([:] as Object)
    }
}
