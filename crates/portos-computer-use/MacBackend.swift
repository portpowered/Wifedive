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
            finish(["window": w.info, "width": image.width, "height": image.height, "image": bytes.base64EncodedString(), "elements": []] as Object)
        }
    }
    fail("capture")
}

func keyboard(_ args: Any?, _ w: Window) {
    var flags: CGEventFlags = []
    var code: CGKeyCode = 0
    var chunks = [[UniChar]]()
    if let text = args as? String {
        var chunk = [UniChar]()
        for scalar in text.unicodeScalars {
            if chunk.count > 17 { chunks.append(chunk); chunk = [] }
            chunk.append(contentsOf: scalar.utf16)
        }
        if !chunk.isEmpty { chunks.append(chunk) }
    } else if let keys = args as? [String] {
        let names = "asdfhgzxcv_bqweryt123465=97-80]ou[ip_lj'k;\\,/nm."
        let special: [String: CGKeyCode] = ["enter":36,"return":36,"tab":48,"space":49,"backspace":51,"escape":53,
            "delete":117,"left":123,"right":124,"down":125,"up":126,"home":115,"end":119,"pageup":116,"pagedown":121]
        var found = false
        for key in keys.flatMap({ $0.lowercased().components(separatedBy: "+") }) {
            switch key {
            case "ctrl","control": flags.insert(.maskControl)
            case "meta","command","cmd","win": flags.insert(.maskCommand)
            case "shift": flags.insert(.maskShift)
            case "alt","option": flags.insert(.maskAlternate)
            default:
                guard !found, let number = special[key] ?? Array(names).firstIndex(where: { String($0) == key && $0 != "_" }).map(CGKeyCode.init) else { fail("unsupported") }
                code = number
                found = true
            }
        }
        guard found else { fail("unsupported") }
        chunks = [[]]
    } else { fail("unsupported") }
    for chunk in chunks {
        guard active(), focused(w) else { fail("failed") }
        for down in [true, false] {
            guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else { fail("failed") }
            event.flags = flags
            if !chunk.isEmpty { event.keyboardSetUnicodeString(stringLength: chunk.count, unicodeString: chunk) }
            event.postToPid(w.pid)
        }
    }
}

func focused(_ w:Window) -> Bool {
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier == w.pid
    let top = windows().first(where: { $0.pid == w.pid })?.key == w.key
    return front && top
}

func input(_ request: Object, _ w: Window) {
    guard AXIsProcessTrusted(), CGPreflightPostEventAccess() else { fail("permission") }
    guard let expected = request["window"] as? Object, expected["epoch"] as? UInt64 == w.epoch,
          expected["appId"] as? String == w.id, focused(w) else { fail("stale") }
    guard let action = request["input"] as? Object, let kind = action["type"] as? String else { fail("unsupported") }
    if kind == "press-keys" || kind == "type-text" { keyboard(action["args"], w); return }
    guard let args = action["args"] as? Object else { fail("unsupported") }
    let path = args["path"] as? [Object] ?? [args]
    let points = path.compactMap { p -> CGPoint? in
        guard let x = p["x"] as? CGFloat, let y = p["y"] as? CGFloat else { return nil }
        return CGPoint(x: w.bounds.minX + x, y: w.bounds.minY + y)
    }
    guard points.count == path.count, let first = points.first, let last = points.last,
          points.allSatisfy({ w.bounds.contains($0) }) else { fail("stale") }
    // Quartz targets the visible window at the pointer. Refuse obscured points.
    let system = AXUIElementCreateSystemWide()
    guard points.allSatisfy({ p in
        var element: AXUIElement?
        var pid: pid_t = 0
        guard AXUIElementCopyElementAtPosition(system, Float(p.x), Float(p.y), &element) == .success,
              let element, AXUIElementGetPid(element, &pid) == .success else { return false }
        return pid == w.pid && windows().first(where: { $0.bounds.contains(p) })?.key == w.key
    }) else { fail("stale") }
    let button: CGMouseButton = args["button"] as? String == "right" ? .right : args["button"] as? String == "middle" ? .center : .left
    let types: [CGEventType] = button == .left ? [.leftMouseDown,.leftMouseDragged,.leftMouseUp] :
        button == .right ? [.rightMouseDown,.rightMouseDragged,.rightMouseUp] : [.otherMouseDown,.otherMouseDragged,.otherMouseUp]
    func mouse(_ t: CGEventType, _ pt: CGPoint, _ n: Int = 1) {
        guard let e = CGEvent(mouseEventSource: nil, mouseType: t, mouseCursorPosition: pt, mouseButton: button) else { fail("failed") }
        e.setIntegerValueField(.mouseEventClickState, value: Int64(n))
        e.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(w.number))
        e.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(w.number))
        e.post(tap: .cgSessionEventTap)
    }
    switch kind {
    case "move-pointer": mouse(.mouseMoved, first)
    case "scroll":
        guard let dy = args["dy"] as? Int32, let dx = args["dx"] as? Int32,
              let e = CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 2, wheel1: -dy, wheel2: -dx, wheel3: 0) else { fail("failed") }
        e.location = first
        e.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(w.number))
        e.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(w.number))
        e.post(tap: .cgSessionEventTap)
    case "click", "drag":
        mouse(.mouseMoved, first)
        for n in 1...(args["count"] as? Int ?? 1) {
            mouse(types[0], first, n)
            // Let polling applications observe both edges at 30 fps.
            Thread.sleep(forTimeInterval: 0.075)
            for pt in points.dropFirst() { mouse(types[1], pt) }
            mouse(types[2], last, n)
        }
    default: fail("unsupported")
    }
}

// Names come from the application inventory. Never interpolate model input
// into a filesystem path, shell command or launch argument.
func application(named name: String) -> URL? {
    if let installed = NSWorkspace.shared.urlForApplication(withBundleIdentifier: name) {
        return installed
    }
    let manager = FileManager.default
    let name = name.lowercased()
    let dirs = ["/Applications", "/Applications/Utilities", "/System/Applications",
                "/System/Applications/Utilities"].map { URL(fileURLWithPath: $0) }
        + [manager.homeDirectoryForCurrentUser.appendingPathComponent("Applications")]
    for dir in dirs {
        guard let entries = try? manager.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil,
                                                            options: [.skipsHiddenFiles]) else { continue }
        for entry in entries where entry.pathExtension.lowercased() == "app" {
            if entry.lastPathComponent.lowercased() == name || entry.deletingPathExtension().lastPathComponent.lowercased() == name {
                return entry
            }
        }
    }
    return nil
}

func identify(_ url: URL?) -> Never {
    guard let url, let id = Bundle(url: url)?.bundleIdentifier else { fail("unknownApp") }
    finish(["appId": id, "name": url.deletingPathExtension().lastPathComponent])
}

// The engine has already checked the bundle ID against the live session.
// Use that exact app even if the default browser changed since resolution.
@MainActor func openApplication(_ req: Object) async {
    let workspace = NSWorkspace.shared
    guard let id = req["app"] as? String,
          let target = workspace.urlForApplication(withBundleIdentifier: id),
          Bundle(url: target)?.bundleIdentifier == id else { fail("unknownApp") }
    do {
        if let raw = req["url"] as? String {
            guard #available(macOS 12, *), let page = URL(string: raw),
                  ["http", "https"].contains(page.scheme?.lowercased() ?? ""),
                  page.host?.isEmpty == false,
                  workspace.urlsForApplications(toOpen: page).contains(where: { $0.standardizedFileURL == target.standardizedFileURL })
            else { fail("unknownApp") }
            _ = try await workspace.open([page], withApplicationAt: target, configuration: .init())
        } else {
            _ = try await workspace.openApplication(at: target, configuration: .init())
        }
    } catch { fail("failed") }
}

@main struct Main {
    @MainActor static func main() async {
        alarm(12)
        guard let req = try? JSONSerialization.jsonObject(with: FileHandle.standardInput.readDataToEndOfFile()) as? Object else { exit(1) }
        if req["op"] as? String == "status" {
            finish(["available":active(), "screen":CGPreflightScreenCaptureAccess(), "input":AXIsProcessTrusted() && CGPreflightPostEventAccess()])
        }
        guard active() else { fail("permission") }
        let all = windows()
        let key = req["id"] as? String ?? (req["window"] as? Object)?["windowId"] as? String
        switch req["op"] as? String {
        case "windows": finish(all.map(\.info))
        case "apps":
            var seen = Set<String>()
            finish(all.filter { seen.insert($0.id).inserted }.map { ["appId": $0.id, "name": $0.app.localizedName ?? $0.id] })
        case "resolve":
            guard let name = req["name"] as? String else { fail("unknownApp") }
            identify(application(named: name))
        case "browser":
            guard let scheme = URL(string: "https://example.invalid") else { fail("unknownApp") }
            identify(NSWorkspace.shared.urlForApplication(toOpen: scheme))
        case "launch", "open":
            await openApplication(req)
        default:
            guard let w = all.first(where: { $0.key == key }) else { fail("stale") }
            switch req["op"] as? String {
            case "observe":
                if #available(macOS 14, *) {
                    do { try await capture(w) } catch { fail("capture") }
                } else { fail("unsupported") }
            case "focus":
                guard all.first(where: { $0.pid == w.pid })?.key == key else { fail("unsupported") }
                guard w.app.activate(options: []) else { fail("failed") }
            case "act":
                input(req, w)
                // Keep the event source alive through dispatch to the target.
                try? await Task.sleep(for: .milliseconds(100))
            default: fail("unsupported")
            }
        }
        finish([:] as Object)
    }
}
