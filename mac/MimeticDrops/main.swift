// Mimetic for macOS: a menu-bar app that runs the watcher and puts liquid-metal drops on your chat windows (T3 Code, Claude Code, Codex,
// a terminal). Switch drops on from the menu bar, drag one out of the tray and drop it on a chat.
// Mimetic reads the chat's text to work out which thread it is (or asks you), then the drop stays
// pinned to that window, colored by the thread's state. Hover for its name, click for its to-dos,
// ⌥⌘M shows every drop's name at once. Read-only: nothing is ever typed into a chat.

import AppKit
import ApplicationServices
import Carbon.HIToolbox
import Security
import ServiceManagement
import SwiftUI
import WebKit

// MARK: - Daemon

let port = ProcessInfo.processInfo.environment["MIMETIC_PORT"] ?? "7457"
let base = "http://127.0.0.1:\(port)"

struct Evidence: Decodable { let note: String }
struct Todo: Decodable {
    let id: Int64; let text: String; let status: String
    let evidence: [Evidence]?
    /// the to-do said so it stands on its own; `text` stays your own words
    let plain: String?
    let context: String?
    var shown: String { plain ?? text }
    /// what you typed, when the shown line is a plainer version of it
    var yourWords: String? { plain == nil ? nil : (context ?? text) }
    /// you marked it yourself; nothing automatic changes it
    var byYou: Bool { (evidence ?? []).contains { $0.note.hasPrefix("you: ") } }
}
struct ThreadInfo: Decodable {
    let id: String; let title: String; let app: String; let state: String; let why: String
    let todos: [Todo]; let done: Int; let draft: String?
    let subagents: [String]?
    let last_event_at: String?
    let parent: String?
    /// when it was started in T3 Code, by whom ("user", "agent", "system"), and T3's own chat id
    let started: String?
    let started_by: String?
    let t3_thread: String?
    /// you let Mimetic send its nudge into this chat
    let send: Bool?
    /// answers Mimetic gave (or would give) when the agent stopped to ask, newest first
    let decisions: [Decision]?
    /// what Mimetic last said as you in this chat: a message in a T3 Code chat (`spoke_in_t3`),
    /// elsewhere Stop hook feedback the chat shows as a hook note, so the drop says it too.
    let spoke: Spoken?
    let spoke_in_t3: Bool?
}
struct Spoken: Decodable { let at: String; let detail: String }

func parseDate(_ iso: String) -> Date? {
    let f = ISO8601DateFormatter()
    f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    return f.date(from: iso) ?? ISO8601DateFormatter().date(from: iso)
}

/// within the last two minutes
func isRecent(_ iso: String) -> Bool {
    parseDate(iso).map { Date().timeIntervalSince($0) < 120 } ?? false
}

/// "just now", "5 min ago", "3 h ago", "2 d ago"
func ago(_ iso: String) -> String {
    guard let d = parseDate(iso) else { return "" }
    let s = Int(Date().timeIntervalSince(d))
    if s < 60 { return "just now" }
    if s < 3600 { return "\(s / 60) min ago" }
    if s < 86400 { return "\(s / 3600) h ago" }
    return "\(s / 86400) d ago"
}

/// The first line of what Mimetic said, for a one-line label.
func gist(_ s: String) -> String {
    let lines = s.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    guard let first = lines.first else { return "" }
    // "did these get done?" alone says little: name the first to-do too
    if lines.count > 1, first.hasSuffix("?") { return "\(first) \(lines[1])" }
    return first
}
struct Decision: Decodable {
    let question: String; let options: [String]; let choice: Int
    let confidence: Double; let flagged: Bool; let sent: Bool; let at: String
    let changed: Bool?
}
struct StateResp: Decodable { let threads: [ThreadInfo] }
struct Candidate: Decodable { let id: String; let title: String; let app: String; let state: String; let score: Double }
struct MatchResp: Decodable { let candidates: [Candidate] }
/// One Claude Code or Codex account, in its own home folder, the way T3 Code keeps them.
struct Account: Codable, Identifiable, Equatable {
    var id: String; var driver: String; var name: String; var home: String?; var enabled: Bool
}
struct AccountStatus: Decodable {
    let id: String; let driver: String; let name: String; let home: String?; let enabled: Bool
    let installed: Bool; let signed_in: Bool; let path: String?
    /// Mimetic's hook is in this account (it hears when an agent stops)
    let hooked: Bool?
    var account: Account { Account(id: id, driver: driver, name: name, home: home, enabled: enabled) }
}
struct ProvidersResp: Decodable { let accounts: [AccountStatus]; let t3: Bool? }

enum Daemon {
    static let session: URLSession = {
        let c = URLSessionConfiguration.ephemeral
        c.timeoutIntervalForRequest = 3
        c.connectionProxyDictionary = [:]
        return URLSession(configuration: c)
    }()

    static func state() async -> [String: ThreadInfo]? {
        guard let u = URL(string: "\(base)/api/state?days=30&all=true"),
              let (d, _) = try? await session.data(from: u),
              let r = try? JSONDecoder().decode(StateResp.self, from: d) else { return nil }
        return Dictionary(r.threads.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
    }

    /// Tell the watcher which threads have a drop on them; only those show on the dashboard.
    static func setWatched(_ ids: [String]) async {
        guard let u = URL(string: "\(base)/api/watched") else { return }
        var req = URLRequest(url: u)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["ids": ids])
        _ = try? await session.data(for: req)
    }

    /// Let Mimetic send its nudge into this chat when the agent stops early, or stop it.
    static func setSend(_ id: String, _ on: Bool) async {
        guard let u = URL(string: "\(base)/api/send") else { return }
        var req = URLRequest(url: u)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["id": id, "on": on])
        _ = try? await session.data(for: req)
    }

    /// Change an answer Mimetic gave for you; it goes to the agent the next time it stops.
    static func changeDecision(_ thread: String, at: String, choice: Int) async {
        guard let u = URL(string: "\(base)/api/decision") else { return }
        var req = URLRequest(url: u)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["id": thread, "at": at, "choice": choice])
        _ = try? await session.data(for: req)
    }

    static func setTodo(_ id: Int64, done: Bool, notATodo: Bool = false) async {
        guard let u = URL(string: "\(base)/api/todo") else { return }
        var req = URLRequest(url: u)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        var body: [String: Any] = ["id": id, "done": done]
        if notATodo { body["status"] = "not_a_todo" }
        req.httpBody = try? JSONSerialization.data(withJSONObject: body)
        _ = try? await session.data(for: req)
    }

    static func providers() async -> ProvidersResp? {
        guard let u = URL(string: "\(base)/api/providers") else { return nil }
        var req = URLRequest(url: u)
        req.timeoutInterval = 30
        guard let (d, _) = try? await session.data(for: req) else { return nil }
        return try? JSONDecoder().decode(ProvidersResp.self, from: d)
    }

    static func saveProviders(_ list: [Account]) async -> ProvidersResp? {
        guard let u = URL(string: "\(base)/api/providers") else { return nil }
        var req = URLRequest(url: u)
        req.httpMethod = "POST"
        req.timeoutInterval = 30
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONEncoder().encode(list)
        guard let (d, _) = try? await session.data(for: req) else { return nil }
        return try? JSONDecoder().decode(ProvidersResp.self, from: d)
    }

    /// Bring over T3 Code's Claude Code and Codex accounts (T3's settings are only read).
    static func importT3() async -> ProvidersResp? {
        guard let u = URL(string: "\(base)/api/providers/import-t3") else { return nil }
        var req = URLRequest(url: u)
        req.httpMethod = "POST"
        req.timeoutInterval = 30
        guard let (d, _) = try? await session.data(for: req) else { return nil }
        return try? JSONDecoder().decode(ProvidersResp.self, from: d)
    }

    static func match(title: String, app: String, texts: [String]) async -> [Candidate]? {
        guard let u = URL(string: "\(base)/api/match") else { return nil }
        var req = URLRequest(url: u)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["window_title": title, "app": app, "texts": texts])
        guard let (d, _) = try? await session.data(for: req),
              let r = try? JSONDecoder().decode(MatchResp.self, from: d) else { return nil }
        return r.candidates
    }
}

// MARK: - The watcher inside the app

/// Mimetic.app carries the Rust daemon at Contents/MacOS/mimetic and runs it while the app runs.
/// If a daemon is already listening (say one started from Terminal), the app uses that instead.
enum Backend {
    static var proc: Process?
    static var binary: URL? { Bundle.main.url(forAuxiliaryExecutable: "mimetic") }
    static var log: URL {
        let dir = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("mimetic.log")
    }
    static var owned: Bool { proc?.isRunning == true }

    static func healthy() async -> Bool {
        guard let u = URL(string: "\(base)/health"), let (d, r) = try? await Daemon.session.data(from: u) else { return false }
        return (r as? HTTPURLResponse)?.statusCode == 200 && String(decoding: d, as: UTF8.self) == "ok"
    }

    /// Start the bundled daemon unless one is already up. Keys come from the Keychain.
    static func ensure() async {
        if await healthy() { return }
        start()
    }

    static func start() {
        guard !owned, let bin = binary else { return }
        let p = Process()
        p.executableURL = bin
        p.arguments = ["daemon"]
        var env = ProcessInfo.processInfo.environment
        for k in Keys.names { if let v = Keys.get(k), !v.isEmpty { env[k] = v } }
        // the AI judge runs through your own Claude Code or Codex sign-in
        if let j = UserDefaults.standard.string(forKey: "judge"), j != "off" { env["MIMETIC_JUDGE"] = j }
        p.environment = env
        if !FileManager.default.fileExists(atPath: log.path) { FileManager.default.createFile(atPath: log.path, contents: nil) }
        if let h = try? FileHandle(forWritingTo: log) {
            h.seekToEndOfFile()
            p.standardOutput = h
            p.standardError = h
        }
        try? p.run()
        proc = p
    }

    static func stop() {
        proc?.terminate()
        proc?.waitUntilExit()
        proc = nil
    }

    static func restart() {
        stop()
        start()
    }

    /// Runs `mimetic <args>` and returns what it printed.
    static func run(_ args: [String]) -> String {
        guard let bin = binary else { return "The watcher isn't inside this app. Rebuild it with mac/package.sh." }
        let p = Process()
        p.executableURL = bin
        p.arguments = args
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = pipe
        do { try p.run() } catch { return error.localizedDescription }
        p.waitUntilExit()
        return String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
    }
}

/// API keys live in the login Keychain, never in a file.
enum Keys {
    static let names = ["ANTHROPIC_API_KEY", "TYPESAFE_API_KEY"]
    static let service = "Mimetic"

    static func get(_ name: String) -> String? {
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
                                kSecAttrAccount as String: name, kSecReturnData as String: true, kSecMatchLimit as String: kSecMatchLimitOne]
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
        return String(data: d, encoding: .utf8)
    }

    /// Save (or, when empty, remove) a key. Returns nil when it worked, else why it didn't.
    @discardableResult
    static func set(_ name: String, _ value: String) -> String? {
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: name]
        SecItemDelete(q as CFDictionary)
        let v = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !v.isEmpty else { return nil }
        var add = q
        add[kSecValueData as String] = Data(v.utf8)
        let status = SecItemAdd(add as CFDictionary, nil)
        if status == errSecSuccess, get(name) == v { return nil }
        return (SecCopyErrorMessageString(status, nil) as String?) ?? "Keychain error \(status)"
    }
}

// MARK: - Look

enum Tone: String {
    case gold, crimson, cobalt, silver, gunmetal, emerald, dull

    static func of(_ state: String?) -> Tone {
        switch state {
        case "needs_you": return .gold
        case "failing": return .crimson
        case "speaking": return .cobalt
        case "working": return .silver
        case "paused": return .gunmetal
        case "done": return .emerald
        default: return .dull
        }
    }

    var label: String {
        switch self {
        case .gold: return "Needs you"
        case .crimson: return "Failing"
        case .cobalt: return "Would speak up"
        case .silver: return "Working"
        case .gunmetal: return "Paused"
        case .emerald: return "Done"
        case .dull: return "Not matched yet"
        }
    }

    /// highlight, light, mid, dark, rim — the same stops as the design page's drops
    var stops: [NSColor] {
        func c(_ hex: UInt32) -> NSColor {
            NSColor(srgbRed: CGFloat((hex >> 16) & 0xff) / 255, green: CGFloat((hex >> 8) & 0xff) / 255, blue: CGFloat(hex & 0xff) / 255, alpha: 1)
        }
        switch self {
        case .silver: return [c(0xffffff), c(0xffffff), c(0xc9ced4), c(0x6b737c), c(0x2a2e33)]
        case .cobalt: return [c(0xffffff), c(0xeef3ff), c(0x8fa8f0), c(0x30489a), c(0x101a3c)]
        case .gold: return [c(0xffffff), c(0xfff6d0), c(0xf0c94f), c(0xa07a10), c(0x3e2e04)]
        case .emerald: return [c(0xffffff), c(0xe6fff0), c(0x77e0a6), c(0x1f7a52), c(0x082a1c)]
        case .crimson: return [c(0xffffff), c(0xffe6e9), c(0xee8a95), c(0x8a2834), c(0x2e080e)]
        case .gunmetal: return [c(0xdfe3e8), c(0xb5bbc2), c(0x5f666f), c(0x24282d), c(0x0f1114)]
        case .dull: return [c(0xc4c9cf), c(0x9aa1a9), c(0x5b626b), c(0x3a4047), c(0x2a2e33)]
        }
    }

    var lively: Bool { self == .silver || self == .cobalt || self == .gold || self == .crimson }
}

extension NSRect { var center: NSPoint { NSPoint(x: midX, y: midY) } }

/// Cocoa screen coordinates (origin bottom-left) <-> CoreGraphics/AX (origin top-left).
var primaryHeight: CGFloat { NSScreen.screens.first?.frame.height ?? 0 }
func toCG(_ p: NSPoint) -> CGPoint { CGPoint(x: p.x, y: primaryHeight - p.y) }
func toCocoa(_ p: CGPoint) -> NSPoint { NSPoint(x: p.x, y: primaryHeight - p.y) }

// MARK: - Drop view

final class DropView: NSView {
    var tone: Tone = .silver { didSet { needsDisplay = true; if tone != oldValue { onTone?(tone) } } }
    var onTone: ((Tone) -> Void)?
    var phase: CGFloat = 0 { didSet { if thinking { needsDisplay = true } } }
    /// true once the metal shader (same as the dashboard's) is showing underneath; then this view
    /// only handles the mouse and draws nothing but the matching ring.
    var metalReady = false { didSet { needsDisplay = true } }
    var thinking = false
    var onClick: (() -> Void)?
    var onDragEnd: (() -> Void)?
    var onRightClick: ((NSEvent) -> Void)?
    var onHover: ((Bool) -> Void)?
    private(set) var dragging = false
    private var start: NSPoint?
    private var origin: NSPoint?

    override var isFlipped: Bool { false }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func updateTrackingAreas() {
        trackingAreas.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: self, userInfo: nil))
    }
    override func mouseEntered(with event: NSEvent) { onHover?(true) }
    override func mouseExited(with event: NSEvent) { onHover?(false) }

    override func mouseDown(with event: NSEvent) {
        start = NSEvent.mouseLocation
        origin = window?.frame.origin
        dragging = false
    }
    override func mouseDragged(with event: NSEvent) {
        guard let s = start, let o = origin, let w = window else { return }
        let p = NSEvent.mouseLocation
        if abs(p.x - s.x) + abs(p.y - s.y) > 3 { dragging = true }
        if dragging {
            onHover?(false)
            w.setFrameOrigin(NSPoint(x: o.x + p.x - s.x, y: o.y + p.y - s.y))
        }
    }
    override func mouseUp(with event: NSEvent) {
        let wasDragging = dragging
        dragging = false
        start = nil
        if wasDragging { onDragEnd?() } else { onClick?() }
    }
    override func rightMouseDown(with event: NSEvent) { onRightClick?(event) }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        let inset: CGFloat = bounds.width < 24 ? 2.5 : 4
        let r = bounds.insetBy(dx: inset, dy: inset)
        if metalReady {
            if thinking {
                ctx.setStrokeColor(NSColor.white.withAlphaComponent(0.35 + 0.25 * sin(phase * 2)).cgColor)
                ctx.setLineWidth(1)
                ctx.strokeEllipse(in: r.insetBy(dx: -2, dy: -2))
            }
            return
        }
        let stops = tone.stops
        // soft contact shadow
        ctx.saveGState()
        ctx.setShadow(offset: CGSize(width: 0, height: -1.5), blur: 3.5, color: NSColor.black.withAlphaComponent(0.6).cgColor)
        ctx.setFillColor(stops[3].cgColor)
        ctx.fillEllipse(in: r)
        ctx.restoreGState()
        // body: a radial gradient whose highlight drifts a little, so it reads as liquid
        ctx.saveGState()
        ctx.addEllipse(in: r)
        ctx.clip()
        let space = CGColorSpace(name: CGColorSpace.sRGB)!
        if let g = CGGradient(colorsSpace: space, colors: stops.map(\.cgColor) as CFArray, locations: [0, 0.08, 0.24, 0.64, 1]) {
            let hx = r.minX + r.width * 0.34
            let hy = r.minY + r.height * 0.72
            ctx.drawRadialGradient(g, startCenter: CGPoint(x: hx, y: hy), startRadius: 0,
                                   endCenter: CGPoint(x: r.midX, y: r.midY), endRadius: r.width * 0.62,
                                   options: [.drawsAfterEndLocation])
        }
        // bottom rim light
        if let rim = CGGradient(colorsSpace: space, colors: [NSColor.white.withAlphaComponent(0).cgColor, NSColor.white.withAlphaComponent(0.22).cgColor] as CFArray, locations: [0.6, 1]) {
            ctx.drawRadialGradient(rim, startCenter: CGPoint(x: r.midX, y: r.midY + r.height * 0.1), startRadius: 0,
                                   endCenter: CGPoint(x: r.midX, y: r.midY + r.height * 0.1), endRadius: r.width * 0.56, options: [])
        }
        ctx.restoreGState()
        if thinking {
            ctx.setStrokeColor(NSColor.white.withAlphaComponent(0.35 + 0.25 * sin(phase * 2)).cgColor)
            ctx.setLineWidth(1)
            ctx.strokeEllipse(in: r.insetBy(dx: -2, dy: -2))
        }
    }
}

final class FloatPanel: NSPanel {
    init(size: NSSize) {
        super.init(contentRect: NSRect(origin: .zero, size: size), styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        level = .statusBar
        hidesOnDeactivate = false
        isReleasedWhenClosed = false
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
    }
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

/// A small dark label beside a drop: its thread's name and state.
final class Label {
    let panel = FloatPanel(size: NSSize(width: 10, height: 10))
    private let text = NSTextField(labelWithString: "")
    private let sub = NSTextField(labelWithString: "")

    init() {
        let bg = NSVisualEffectView()
        bg.material = .hudWindow
        bg.state = .active
        bg.blendingMode = .behindWindow
        bg.wantsLayer = true
        bg.layer?.cornerRadius = 7
        bg.layer?.masksToBounds = true
        text.font = .systemFont(ofSize: 12, weight: .medium)
        // the material turns light in light mode, so the text follows the appearance too
        text.textColor = .labelColor
        text.lineBreakMode = .byTruncatingTail
        sub.font = .systemFont(ofSize: 10.5)
        sub.textColor = .secondaryLabelColor
        let stack = NSStackView(views: [text, sub])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 1
        stack.edgeInsets = NSEdgeInsets(top: 5, left: 9, bottom: 6, right: 9)
        stack.translatesAutoresizingMaskIntoConstraints = false
        bg.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: bg.leadingAnchor), stack.trailingAnchor.constraint(equalTo: bg.trailingAnchor),
            stack.topAnchor.constraint(equalTo: bg.topAnchor), stack.bottomAnchor.constraint(equalTo: bg.bottomAnchor),
        ])
        panel.contentView = bg
        panel.ignoresMouseEvents = true
        panel.level = .popUpMenu
    }

    func show(_ title: String, _ detail: String, beside drop: NSRect) {
        text.stringValue = title
        sub.stringValue = detail
        let w = min(320, max(text.intrinsicContentSize.width, sub.intrinsicContentSize.width) + 20)
        let h: CGFloat = detail.isEmpty ? 26 : 40
        var x = drop.maxX + 4
        if let screen = NSScreen.screens.first(where: { $0.frame.contains(drop.center) }), x + w > screen.frame.maxX {
            x = drop.minX - 4 - w
        }
        panel.setFrame(NSRect(x: x, y: drop.midY - h / 2, width: w, height: h), display: true)
        panel.orderFrontRegardless()
    }

    func hide() { panel.orderOut(nil) }
}

// MARK: - Windows and accessibility

struct Win { let number: Int; let pid: pid_t; let owner: String; let bounds: CGRect; let layer: Int }

/// On-screen windows of other apps, front to back.
func onscreenWindows() -> [Win] {
    guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else { return [] }
    let me = ProcessInfo.processInfo.processIdentifier
    return list.compactMap { d in
        guard let n = d[kCGWindowNumber as String] as? Int,
              let pid = d[kCGWindowOwnerPID as String] as? Int32, pid != me,
              let layer = d[kCGWindowLayer as String] as? Int,
              let bd = d[kCGWindowBounds as String] as? NSDictionary,
              let b = CGRect(dictionaryRepresentation: bd as CFDictionary) else { return nil }
        if (d[kCGWindowAlpha as String] as? Double ?? 1) < 0.05 || b.width < 80 || b.height < 60 { return nil }
        return Win(number: n, pid: pid, owner: d[kCGWindowOwnerName as String] as? String ?? "App", bounds: b, layer: layer)
    }
}

func topWindow(at p: CGPoint, in wins: [Win]) -> Win? { wins.first { $0.layer == 0 && $0.bounds.contains(p) } }

/// T3 Code has no link to a thread, so open it the way you would: press its row in the sidebar
/// (the first button or link whose text is the thread's title). Needs Accessibility.
func pressRow(pid: pid_t, title: String) -> Bool {
    guard AXIsProcessTrusted(), title.count >= 4 else { return false }
    let app = AXUIElementCreateApplication(pid)
    AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanTrue)
    let want = title.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: " .…"))
    guard let win = ax(app, kAXFocusedWindowAttribute) ?? (ax(app, kAXWindowsAttribute) as? [AXUIElement])?.first else { return false }
    var queue = [win as! AXUIElement]
    var seen = 0
    while !queue.isEmpty && seen < 3000 {
        let n = queue.removeFirst()
        seen += 1
        let role = axText(n, kAXRoleAttribute) ?? ""
        if ["AXButton", "AXLink", "AXRow", "AXCell", "AXGroup"].contains(role) {
            for a in [kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute] {
                guard let t = axText(n, a)?.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: " .…")), t.count >= 4 else { continue }
                if t == want || (t.count >= 12 && want.hasPrefix(t)) || t.hasPrefix(want) {
                    return AXUIElementPerformAction(n, kAXPressAction as CFString) == .success
                }
            }
        }
        if let kids = ax(n, kAXChildrenAttribute) as? [AXUIElement] { queue.append(contentsOf: kids) }
    }
    return false
}

func ax(_ el: AXUIElement, _ attr: String) -> CFTypeRef? {
    var v: CFTypeRef?
    return AXUIElementCopyAttributeValue(el, attr as CFString, &v) == .success ? v : nil
}
func axText(_ el: AXUIElement, _ attr: String) -> String? { ax(el, attr) as? String }

/// What a chat window shows: its title and the visible text around the point. Electron apps
/// (T3 Code) only build their accessibility tree once asked, so we ask and wait a moment.
func chatText(pid: pid_t, at p: CGPoint) -> (String, [String]) {
    guard AXIsProcessTrusted() else { return ("", []) }
    let app = AXUIElementCreateApplication(pid)
    AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanTrue)
    Thread.sleep(forTimeInterval: 0.35)
    var texts: [String] = []
    var window: AXUIElement?
    var hit: AXUIElement?
    if AXUIElementCopyElementAtPosition(app, Float(p.x), Float(p.y), &hit) == .success, var cur = hit {
        for _ in 0..<60 {
            for a in [kAXTitleAttribute, kAXValueAttribute, kAXDescriptionAttribute] {
                if let s = axText(cur, a), s.count > 2 { texts.append(String(s.prefix(600))) }
            }
            if axText(cur, kAXRoleAttribute) == kAXWindowRole { window = cur; break }
            guard let parent = ax(cur, kAXParentAttribute) else { break }
            cur = parent as! AXUIElement
        }
    }
    if window == nil, let w = ax(app, kAXFocusedWindowAttribute) { window = (w as! AXUIElement) }
    let title = window.flatMap { axText($0, kAXTitleAttribute) } ?? ""
    if let w = window {
        var queue = [w]
        var visited = 0
        var total = 0
        while !queue.isEmpty && visited < 2500 && total < 30000 {
            let n = queue.removeFirst()
            visited += 1
            let role = axText(n, kAXRoleAttribute) ?? ""
            if ["AXStaticText", "AXTextArea", "AXTextField", "AXHeading", "AXLink", "AXButton"].contains(role),
               let s = axText(n, kAXValueAttribute) ?? axText(n, kAXTitleAttribute) ?? axText(n, kAXDescriptionAttribute), s.count > 2 {
                texts.append(String(s.prefix(600)))
                total += min(s.count, 600)
            }
            if let kids = ax(n, kAXChildrenAttribute) as? [AXUIElement] { queue.append(contentsOf: kids) }
        }
    }
    return (title, texts)
}

// MARK: - Drops

struct Attachment: Codable {
    var threadId: String
    var title: String
    var owner: String
    var pid: Int32
    var window: Int
    /// where the drop sits, from the window's top-left corner
    var dx: CGFloat
    var dy: CGFloat
}

final class Drop {
    static let size: CGFloat = 30
    /// smaller once it's watching a chat and sits in the tray
    static let attachedSize: CGFloat = 20
    let panel = FloatPanel(size: NSSize(width: Drop.size, height: Drop.size))
    let view = DropView(frame: NSRect(x: 0, y: 0, width: Drop.size, height: Drop.size))
    var attachment: Attachment?
    var dispenser: Bool
    var hovering = false

    let metal: WKWebView

    init(dispenser: Bool) {
        self.dispenser = dispenser
        let frame = NSRect(x: 0, y: 0, width: Drop.size, height: Drop.size)
        metal = WKWebView(frame: frame)
        metal.setValue(false, forKey: "drawsBackground")
        let box = NSView(frame: frame)
        box.addSubview(metal)
        box.addSubview(view)
        for v in [box, metal, view] as [NSView] { v.autoresizingMask = [.width, .height] }
        panel.contentView = box
        metal.load(URLRequest(url: URL(string: "\(base)/drop.html#silver")!))
        view.onTone = { [weak self] t in self?.showTone(t) }
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [weak self] in self?.showTone(self?.view.tone ?? .silver) }
    }

    func setSize(_ s: CGFloat) {
        guard panel.frame.width != s else { return }
        let c = NSPoint(x: panel.frame.midX, y: panel.frame.midY)
        panel.setFrame(NSRect(x: c.x - s / 2, y: c.y - s / 2, width: s, height: s), display: true)
        view.needsDisplay = true
    }

    /// The metal page draws the drop; if the watcher isn't up yet the plain drawing stays.
    func showTone(_ t: Tone) {
        let name = t == .dull ? "gunmetal" : t.rawValue
        metal.evaluateJavaScript("location.hash='\(name)'; document.querySelector('.orb.gl') ? 1 : 0") { [weak self] r, _ in
            let ok = (r as? Int) == 1
            self?.view.metalReady = ok
            if !ok { self?.metal.load(URLRequest(url: URL(string: "\(base)/drop.html#\(name)")!)) }
        }
    }
}

final class MenuAction: NSObject {
    let run: () -> Void
    init(_ run: @escaping () -> Void) { self.run = run }
    @objc func fire() { run() }
}

final class AppDelegate: NSObject, NSApplicationDelegate, WKScriptMessageHandler {
    static var shared: AppDelegate?
    var status: NSStatusItem!
    var tray = FloatPanel(size: NSSize(width: 176, height: 50))
    var drops: [Drop] = []
    var label = Label()
    var peekLabels: [Label] = []
    var threads: [String: ThreadInfo] = [:]
    /// the last time Mimetic spoke in each chat, so a new one shows on its drop once
    var spokeSeen: [String: String] = [:]
    var spokePrimed = false
    /// the "Sent as you" label showing beside each chat's drop, one per chat
    var sentLabels: [String: Label] = [:]
    var daemonUp = false
    var on = true
    var peeking = false
    var popover: NSPopover?
    var timers: [Timer] = []

    var savePath: URL {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("mimetic")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("drops.json")
    }

    func applicationDidFinishLaunching(_ n: Notification) {
        AppDelegate.shared = self
        Task { @MainActor in
            await Backend.ensure()
            self.poll()
            if !UserDefaults.standard.bool(forKey: "welcomed") {
                UserDefaults.standard.set(true, forKey: "welcomed")
                self.openDashboard(nil)
                self.openSettings()
            }
        }
        let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        _ = AXIsProcessTrustedWithOptions(opts)
        buildStatusItem()
        buildTray()
        restore()
        spawnDispenser()
        registerHotKey()
        timers.append(Timer.scheduledTimer(withTimeInterval: 1.0 / 30, repeats: true) { [weak self] _ in self?.animate() })
        timers.append(Timer.scheduledTimer(withTimeInterval: 0.15, repeats: true) { [weak self] _ in self?.track() })
        timers.append(Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in self?.poll() })
        timers.forEach { RunLoop.main.add($0, forMode: .common) }
        poll()
    }

    func applicationWillTerminate(_ n: Notification) { Backend.stop() }

    // MARK: windows

    var dashboard: NSWindow?
    var webView: WKWebView?
    var settings: NSWindow?

    func openDashboard(_ thread: String?) {
        let hash = thread.map { "#t=" + ($0.addingPercentEncoding(withAllowedCharacters: .urlFragmentAllowed) ?? $0) } ?? ""
        let url = URL(string: base + "/" + hash)!
        if dashboard == nil {
            let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1180, height: 800), styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
            w.title = "Mimetic"
            w.isReleasedWhenClosed = false
            w.appearance = NSAppearance(named: .darkAqua)
            let cfg = WKWebViewConfiguration()
            // the dashboard's "Open chat" and "Detach" buttons reach the app through this
            cfg.userContentController.add(self, name: "mimetic")
            let web = WKWebView(frame: w.contentView!.bounds, configuration: cfg)
            web.autoresizingMask = [.width, .height]
            w.contentView?.addSubview(web)
            w.center()
            w.setFrameAutosaveName("MimeticDashboard")
            dashboard = w
            webView = web
            web.load(URLRequest(url: url))
        } else if let web = webView {
            if thread != nil, let cur = web.url, cur.path == "/" {
                web.evaluateJavaScript("location.hash = '\(hash)'", completionHandler: nil)
            } else if web.url == nil || thread != nil {
                web.load(URLRequest(url: url))
            } else {
                web.reload()
            }
        }
        NSApp.activate(ignoringOtherApps: true)
        dashboard?.makeKeyAndOrderFront(nil)
    }

    func userContentController(_ c: WKUserContentController, didReceive m: WKScriptMessage) {
        guard let body = m.body as? [String: String] else { return }
        if let id = body["open"] { openChat(id) }
        if let id = body["detach"] { detach(id) }
    }

    /// Bring the chat to the front: its app and the window the drop was put on, and for T3 Code
    /// the thread's row in the sidebar.
    func openChat(_ id: String) {
        let a = drops.compactMap(\.attachment).first { $0.threadId == id }
        let t = threads[id]
        let appName = a?.owner ?? (t?.app == "T3 Code" ? "T3 Code" : nil)
        let running = NSWorkspace.shared.runningApplications
        let app = a.flatMap { x in running.first { $0.processIdentifier == x.pid } }
            ?? appName.flatMap { n in running.first { ($0.localizedName ?? "").hasPrefix(n) } }
        guard let app else {
            let alert = NSAlert()
            alert.messageText = "This chat has no window on this Mac"
            alert.informativeText = "It may run in a terminal you closed, or as a Remote Control session. Its to-dos are still on the dashboard."
            NSApp.activate(ignoringOtherApps: true)
            alert.runModal()
            return
        }
        app.activate(options: [.activateIgnoringOtherApps])
        let title = t?.title ?? a?.title ?? ""
        let pid = app.processIdentifier
        let isT3 = t?.app == "T3 Code" || (app.localizedName ?? "").hasPrefix("T3")
        DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + 0.3) {
            if isT3 { _ = pressRow(pid: pid, title: title) }
        }
    }

    /// Stop watching a chat: its drops come off, it leaves the menu's list, and nothing more is
    /// said for you there.
    func detach(_ id: String) {
        for d in drops where d.attachment?.threadId == id { d.panel.orderOut(nil) }
        drops.removeAll { $0.attachment?.threadId == id }
        pinned.removeAll { $0 == id }
        label.hide()
        save()
        rebuildMenu()
        Task { @MainActor in
            await Daemon.setSend(id, false)
            self.poll()
        }
    }

    func openSettings() {
        if settings == nil {
            let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 460, height: 420), styleMask: [.titled, .closable], backing: .buffered, defer: false)
            w.title = "Mimetic Settings"
            w.isReleasedWhenClosed = false
            w.contentViewController = NSHostingController(rootView: SettingsView())
            w.center()
            settings = w
        }
        NSApp.activate(ignoringOtherApps: true)
        settings?.makeKeyAndOrderFront(nil)
    }

    // MARK: menu bar

    func buildStatusItem() {
        status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        let img = NSImage(systemSymbolName: "drop.circle", accessibilityDescription: "Mimetic")
        img?.isTemplate = true
        status.button?.image = img
        rebuildMenu()
    }

    func rebuildMenu() {
        let m = NSMenu()
        func item(_ title: String, _ key: String = "", mods: NSEvent.ModifierFlags = [], state: Bool? = nil, _ f: @escaping () -> Void) {
            let a = MenuAction(f)
            let i = NSMenuItem(title: title, action: #selector(MenuAction.fire), keyEquivalent: key)
            i.keyEquivalentModifierMask = mods
            i.target = a
            i.representedObject = a
            if let s = state { i.state = s ? .on : .off }
            m.addItem(i)
        }
        let attached = Set(watchedIds()).count
        let head = NSMenuItem(title: !daemonUp ? "Starting the watcher…" : attached == 0 ? "No chats watched yet: drag a drop onto one" : attached == 1 ? "Watching 1 chat" : "Watching \(attached) chats", action: nil, keyEquivalent: "")
        head.isEnabled = false
        m.addItem(head)
        m.addItem(.separator())
        if !AXIsProcessTrusted() {
            item("Allow Accessibility so drops find their chat…") { openAccessibilitySettings() }
        }
        item("Drops on", state: on) { [weak self] in self?.setOn(!(self?.on ?? true)) }
        item("Show every drop's name", "m", mods: [.command, .option], state: peeking) { [weak self] in self?.togglePeek() }
        m.addItem(.separator())
        item("Open Dashboard", "d", mods: [.command]) { [weak self] in self?.openDashboard(nil) }
        // chats with no window to drop on: the most recent ones, newest first
        let recent = threads.values
            .filter { $0.parent == nil }
            .sorted { ($0.last_event_at ?? "") > ($1.last_event_at ?? "") }
            .prefix(12)
        if !recent.isEmpty {
            let sub = NSMenu()
            for t in recent {
                let a = MenuAction { [weak self] in self?.togglePinned(t.id) }
                let i = NSMenuItem(title: "\(t.title)  ·  \(t.app)", action: #selector(MenuAction.fire), keyEquivalent: "")
                i.target = a
                i.representedObject = a
                i.state = pinned.contains(t.id) ? .on : .off
                sub.addItem(i)
            }
            let w = NSMenuItem(title: "Watch a chat without a drop", action: nil, keyEquivalent: "")
            w.submenu = sub
            m.addItem(w)
        }
        item("Watch new T3 threads automatically (Claude)", state: autoSince != nil) { [weak self] in self?.toggleAutoAttach() }
        item("Detach all drops") { [weak self] in self?.detachAll() }
        m.addItem(.separator())
        item("Settings…", ",", mods: [.command]) { [weak self] in self?.openSettings() }
        item("Quit Mimetic", "q", mods: [.command]) { NSApp.terminate(nil) }
        status.menu = m
    }

    func setOn(_ v: Bool) {
        on = v
        if !v { label.hide(); peek(false) }
        track()
        rebuildMenu()
    }

    // MARK: tray and dispenser

    func buildTray() {
        let bg = NSVisualEffectView()
        bg.material = .hudWindow
        bg.state = .active
        bg.blendingMode = .behindWindow
        bg.wantsLayer = true
        bg.layer?.cornerRadius = 14
        bg.layer?.masksToBounds = true
        let t = NSTextField(labelWithString: "Drag a drop\nonto a chat")
        t.font = .systemFont(ofSize: 11.5, weight: .medium)
        // follows light and dark mode, like the tray's material does
        t.textColor = .labelColor
        t.maximumNumberOfLines = 2
        t.frame = NSRect(x: 52, y: 9, width: 90, height: 32)
        bg.addSubview(t)
        hint = t
        let dash = NSButton(image: NSImage(systemSymbolName: "rectangle.grid.2x2", accessibilityDescription: "Open the dashboard") ?? NSImage(),
                            target: self, action: #selector(openDashboardFromTray))
        dash.isBordered = false
        dash.contentTintColor = .secondaryLabelColor
        dash.toolTip = "Open the dashboard (⌘D)"
        dash.frame = NSRect(x: 176 - 32, y: 13, width: 24, height: 24)
        // stays at the right end as the tray grows to the left
        dash.autoresizingMask = [.minXMargin]
        bg.addSubview(dash)
        tray.contentView = bg
        tray.level = .floating
        tray.isMovableByWindowBackground = true
        positionTray()
    }

    @objc func openDashboardFromTray() { openDashboard(nil) }

    func positionTray() {
        guard let s = NSScreen.main ?? NSScreen.screens.first else { return }
        let f = s.visibleFrame
        tray.setFrameOrigin(NSPoint(x: f.maxX - tray.frame.width - 18, y: f.minY + 18))
    }

    var traySlot: NSPoint { NSPoint(x: tray.frame.minX + 12, y: tray.frame.midY - Drop.size / 2) }

    /// A drop that's watching a chat docks in the tray, beside the one you drag. macOS has no way
    /// to put a view inside another app's window, and a drop chasing a chat row lags and jumps.
    var hint: NSTextField?
    var docked: [Drop] { drops.filter { !$0.dispenser && $0.attachment != nil } }
    let dockGap: CGFloat = 8

    func dockSlot(_ i: Int) -> NSPoint {
        NSPoint(x: tray.frame.minX + 12 + Drop.size + 12 + CGFloat(i) * (Drop.attachedSize + dockGap),
                y: tray.frame.midY - Drop.attachedSize / 2)
    }

    /// The tray grows to the left as drops dock, keeping its right edge where it was.
    func layoutTray() {
        let n = docked.count
        hint?.isHidden = n > 0
        let w = max(176, 12 + Drop.size + 12 + CGFloat(n) * (Drop.attachedSize + dockGap) + 4 + 32)
        guard tray.frame.width != w else { return }
        let f = tray.frame
        tray.setFrame(NSRect(x: f.maxX - w, y: f.minY, width: w, height: f.height), display: true)
    }

    func spawnDispenser() {
        let d = Drop(dispenser: true)
        d.view.tone = .silver
        wire(d)
        drops.append(d)
        d.panel.setFrameOrigin(traySlot)
    }

    func wire(_ d: Drop) {
        d.view.onDragEnd = { [weak self, weak d] in if let d { self?.dropped(d) } }
        d.view.onClick = { [weak self, weak d] in if let d { self?.clicked(d) } }
        d.view.onRightClick = { [weak self, weak d] e in if let d { self?.contextMenu(d, e) } }
        d.view.onHover = { [weak self, weak d] inside in
            guard let self, let d else { return }
            d.hovering = inside
            if inside, let id = d.attachment?.threadId { self.sentLabels.removeValue(forKey: id)?.hide() }
            if inside, !d.dispenser {
                let (t, s) = self.describe(d)
                self.label.show(t, s, beside: d.panel.frame)
            } else {
                self.label.hide()
            }
        }
    }

    func describe(_ d: Drop) -> (String, String) {
        guard let a = d.attachment else { return ("Matching…", "") }
        guard let t = threads[a.threadId] else { return (a.title, daemonUp ? "Not active in the last 30 days" : "The watcher is starting") }
        let todos = t.todos.isEmpty ? "" : " · \(t.done) of \(t.todos.count) to-dos done"
        let state = t.spoke != nil && Tone.of(t.state) == .cobalt ? "Spoke up as you" : Tone.of(t.state).label
        let sent = t.spoke.map { " · sent as you \(ago($0.at))" } ?? ""
        return (t.title, state + todos + sent)
    }

    // MARK: dropping

    func dropped(_ d: Drop) {
        // a docked drop goes back to its place; right-click it to change the chat or detach
        guard d.dispenser || d.attachment == nil else { return }
        let c = d.panel.frame.center
        if tray.frame.insetBy(dx: -10, dy: -10).contains(c) {
            if d.dispenser { d.panel.setFrameOrigin(traySlot) } else { remove(d) }
            return
        }
        let p = toCG(c)
        let wins = onscreenWindows()
        guard let w = topWindow(at: p, in: wins) else {
            if d.dispenser { d.panel.setFrameOrigin(traySlot) }
            return
        }
        if d.dispenser {
            d.dispenser = false
            spawnDispenser()
        }
        d.view.tone = .dull
        d.view.thinking = true
        Task { @MainActor in
            let (title, texts) = await Task.detached { chatText(pid: w.pid, at: p) }.value
            let cands = await Daemon.match(title: title, app: w.owner, texts: texts)
            d.view.thinking = false
            guard let cands, !cands.isEmpty else {
                self.pick(d, w, p, [], note: cands == nil ? "The watcher isn't answering yet. Try again in a moment." : "No threads in the last 7 days.")
                return
            }
            let top = cands[0]
            let second = cands.count > 1 ? cands[1].score : 0
            if top.score >= 0.25 && top.score >= second * 1.6 {
                self.attach(d, top.id, top.title, w, p)
            } else {
                self.pick(d, w, p, cands, note: AXIsProcessTrusted() ? "Which thread is this chat?" : "Which thread is this chat? (Allow Accessibility for automatic matching)")
            }
        }
    }

    func pick(_ d: Drop, _ w: Win, _ p: CGPoint, _ cands: [Candidate], note: String) {
        let m = NSMenu()
        let head = NSMenuItem(title: note, action: nil, keyEquivalent: "")
        head.isEnabled = false
        m.addItem(head)
        var actions: [MenuAction] = []
        for c in cands.prefix(8) {
            let a = MenuAction { [weak self] in self?.attach(d, c.id, c.title, w, p) }
            actions.append(a)
            let i = NSMenuItem(title: "\(c.title)  ·  \(c.app)", action: #selector(MenuAction.fire), keyEquivalent: "")
            i.target = a
            i.image = swatch(Tone.of(c.state))
            m.addItem(i)
        }
        m.addItem(.separator())
        if !AXIsProcessTrusted() {
            let allow = MenuAction { [weak self] in self?.remove(d); openAccessibilitySettings() }
            actions.append(allow)
            let ai = NSMenuItem(title: "Allow Accessibility so drops find their chat…", action: #selector(MenuAction.fire), keyEquivalent: "")
            ai.target = allow
            m.addItem(ai)
        }
        // cancelling a new drop removes it; a docked drop keeps its chat
        let cancel = MenuAction { [weak self] in if d.attachment == nil { self?.remove(d) } }
        actions.append(cancel)
        let ci = NSMenuItem(title: "Cancel", action: #selector(MenuAction.fire), keyEquivalent: "")
        ci.target = cancel
        m.addItem(ci)
        NSApp.activate(ignoringOtherApps: true)
        let chose = m.popUp(positioning: nil, at: NSPoint(x: Drop.size, y: Drop.size / 2), in: d.view)
        withExtendedLifetime(actions) {}
        if !chose && d.attachment == nil { remove(d) }
    }

    func swatch(_ t: Tone) -> NSImage {
        NSImage(size: NSSize(width: 12, height: 12), flipped: false) { r in
            let v = DropView(frame: NSRect(x: 0, y: 0, width: r.width + 8, height: r.height + 8))
            v.tone = t
            NSGraphicsContext.current?.cgContext.translateBy(x: -4, y: -4)
            v.draw(v.bounds)
            return true
        }
    }

    /// What the app knows about itself, for troubleshooting: ~/Library/Application Support/mimetic/app-status.json
    func writeStatus() {
        let list: [[String: Any]] = docked.map { d in
            ["title": d.attachment?.title ?? "", "thread": d.attachment?.threadId ?? "", "app": d.attachment?.owner ?? ""]
        }
        let o: [String: Any] = ["accessibility": AXIsProcessTrusted(), "drops": list, "at": ISO8601DateFormatter().string(from: Date())]
        if let data = try? JSONSerialization.data(withJSONObject: o, options: [.prettyPrinted, .sortedKeys]) {
            try? data.write(to: savePath.deletingLastPathComponent().appendingPathComponent("app-status.json"))
        }
    }

    func attach(_ d: Drop, _ id: String, _ title: String, _ w: Win, _ p: CGPoint) {
        d.attachment = Attachment(threadId: id, title: title, owner: w.owner, pid: w.pid, window: w.number, dx: p.x - w.bounds.minX, dy: p.y - w.bounds.minY)
        d.setSize(Drop.attachedSize)
        d.view.tone = Tone.of(threads[id]?.state)
        save()
        let (t, s) = describe(d)
        label.show("Watching: \(t)", s, beside: d.panel.frame)
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.5) { [weak self, weak d] in
            if let d, !d.hovering { self?.label.hide() }
        }
        poll()
        // a chat already underway: ask once about the to-dos Mimetic has no proof for
        Task { @MainActor [weak self, weak d] in
            guard let self else { return }
            await Daemon.setWatched(self.watchedIds())
            guard let s = await Daemon.state() else { return }
            self.threads = s
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard let d, d.attachment?.threadId == id, !d.view.dragging,
                  let t = self.threads[id], t.todos.contains(where: { !$0.byYou && $0.status != "done" }) else { return }
            self.clicked(d, ask: true)
        }
    }

    func remove(_ d: Drop) {
        d.panel.orderOut(nil)
        drops.removeAll { $0 === d }
        label.hide()
        save()
    }

    func detachAll() {
        for d in drops where !d.dispenser { d.panel.orderOut(nil) }
        drops.removeAll { !$0.dispenser }
        save()
    }

    // MARK: clicking

    func clicked(_ d: Drop, ask: Bool = false) {
        guard !d.dispenser, let a = d.attachment else { return }
        label.hide()
        let pop = NSPopover()
        pop.behavior = .transient
        pop.contentViewController = NSHostingController(rootView: Card(
            thread: threads[a.threadId], fallback: a.title, up: daemonUp,
            subagents: (threads[a.threadId]?.subagents ?? []).compactMap { threads[$0] },
            open: { [weak self] in pop.close(); self?.openDashboard(a.threadId) },
            detach: { [weak self] in pop.close(); self?.detach(a.threadId) },
            openChat: { [weak self] in pop.close(); self?.openChat(a.threadId) },
            ask: ask
        ))
        popover = pop
        NSApp.activate(ignoringOtherApps: true)
        pop.show(relativeTo: d.view.bounds, of: d.view, preferredEdge: .maxX)
    }

    func contextMenu(_ d: Drop, _ e: NSEvent) {
        guard !d.dispenser, let a = d.attachment else { return }
        let m = NSMenu()
        let t = NSMenuItem(title: a.title, action: nil, keyEquivalent: "")
        t.isEnabled = false
        m.addItem(t)
        let change = MenuAction { [weak self] in
            guard let self else { return }
            let p = toCG(d.panel.frame.center)
            let wins = onscreenWindows()
            if let w = wins.first(where: { $0.number == a.window }) ?? wins.first(where: { $0.layer == 0 && $0.owner == a.owner }) {
                Task { @MainActor in
                    let cands = await Daemon.match(title: "", app: w.owner, texts: []) ?? []
                    self.pick(d, w, p, cands, note: "Watch which thread instead?")
                }
            }
        }
        let detach = MenuAction { [weak self] in self?.detach(a.threadId) }
        let openIt = MenuAction { [weak self] in self?.openChat(a.threadId) }
        let sending = threads[a.threadId]?.send ?? false
        let send = MenuAction { [weak self] in
            Task { @MainActor in
                await Daemon.setSend(a.threadId, !sending)
                self?.poll()
            }
        }
        for (title, act, on) in [("Open chat", openIt, false), ("Change thread…", change, false), ("Speak for me in this chat", send, sending), ("Detach", detach, false)] {
            let i = NSMenuItem(title: title, action: #selector(MenuAction.fire), keyEquivalent: "")
            i.target = act
            i.representedObject = act
            i.state = on ? .on : .off
            if act === send {
                i.toolTip = "When the agent stops with to-dos still open, Mimetic sends the nudge as you: a message in a T3 Code chat running Claude, otherwise through Claude Code's or Codex's Stop hook. Questions the agent asks wait for you. Off until you turn it on."
            }
            m.addItem(i)
        }
        NSMenu.popUpContextMenu(m, with: e, for: d.view)
    }

    // MARK: the tray

    func animate() {
        for d in drops where d.panel.isVisible { d.view.phase += 0.08 }
    }

    func track() {
        layoutTray()
        let dock = docked
        for d in drops {
            guard on else { d.panel.orderOut(nil); continue }
            if d.view.dragging { continue }
            if d.dispenser {
                d.panel.setFrameOrigin(traySlot)
            } else if let i = dock.firstIndex(where: { $0 === d }) {
                d.panel.setFrameOrigin(dockSlot(i))
            } else {
                // still matching or being picked: stays where it was dropped
                continue
            }
            d.panel.orderFrontRegardless()
        }
        if on { tray.orderFrontRegardless() } else { tray.orderOut(nil) }
        if peeking { peek(true) }
    }

    func poll() {
        Task { @MainActor in
            let s = await Daemon.state()
            let wasUp = daemonUp
            daemonUp = s != nil
            if let s { threads = s }
            if s != nil { autoAttach() }
            if s != nil { await Daemon.setWatched(watchedIds()) }
            for d in drops where !d.view.metalReady { d.showTone(d.view.tone) }
            for d in drops where !d.dispenser {
                if let a = d.attachment, !d.view.thinking { d.view.tone = Tone.of(threads[a.threadId]?.state) }
            }
            if s != nil { showNewlySpoken() }
            if wasUp != daemonUp || s != nil { rebuildMenu() }
            writeStatus()
        }
    }

    /// When Mimetic sends something into a chat, its drop says so for a few seconds (outside T3
    /// Code the chat itself shows it only as a hook note). What it sent before this app started isn't shown.
    func showNewlySpoken() {
        let first = !spokePrimed
        spokePrimed = true
        for (id, t) in threads {
            guard let sp = t.spoke, spokeSeen[id] != sp.at else { continue }
            spokeSeen[id] = sp.at
            // an older message's label goes, whether or not this one shows
            sentLabels.removeValue(forKey: id)?.hide()
            // only what was just sent: a chat back in the 30-day list brings its old message along
            guard !first, isRecent(sp.at),
                  let d = drops.first(where: { $0.attachment?.threadId == id && $0.panel.isVisible }), !d.hovering
            else { continue }
            let l = Label()
            sentLabels[id] = l
            l.show("Sent as you: \(t.title)", gist(sp.detail), beside: d.panel.frame)
            DispatchQueue.main.asyncAfter(deadline: .now() + 6) { [weak self] in
                // a newer message to the same chat keeps its label up for its own 6 s
                guard let self, self.spokeSeen[id] == sp.at else { return }
                self.sentLabels.removeValue(forKey: id)?.hide()
            }
        }
    }

    // MARK: ⌥⌘M: every drop's name at once

    func togglePeek() {
        peeking.toggle()
        peek(peeking)
        rebuildMenu()
    }

    func peek(_ show: Bool) {
        let visible = drops.filter { !$0.dispenser && $0.panel.isVisible }
        while peekLabels.count < visible.count { peekLabels.append(Label()) }
        for (i, l) in peekLabels.enumerated() {
            if show && i < visible.count {
                let (t, s) = describe(visible[i])
                l.show(t, s, beside: visible[i].panel.frame)
            } else {
                l.hide()
            }
        }
    }

    // MARK: saving

    /// Chats you watch without a drop on screen (a chat with no window to drop on, like a
    /// Remote Control session), picked from the menu bar.
    var pinned: [String] {
        get { UserDefaults.standard.stringArray(forKey: "pinned") ?? [] }
        set { UserDefaults.standard.set(newValue, forKey: "pinned") }
    }

    /// Every chat Mimetic watches: the ones with a drop, and the ones you picked from the menu.
    func watchedIds() -> [String] {
        var ids = drops.compactMap(\.attachment).map(\.threadId)
        for p in pinned where !ids.contains(p) { ids.append(p) }
        return ids
    }

    /// Watch every new T3 Code thread you start, with "Speak for me" on: on since this time, off
    /// when nil. Only threads you started (not an agent) after it was turned on, never a sub-agent.
    var autoSince: String? {
        get { UserDefaults.standard.string(forKey: "autoAttachSince") }
        set { UserDefaults.standard.set(newValue, forKey: "autoAttachSince") }
    }
    /// T3 chats auto-attach already took up (by T3's own id, which survives a hand-off to another
    /// account), so one you detach stays detached
    var autoTaken: [String] {
        get { UserDefaults.standard.stringArray(forKey: "autoAttachTaken") ?? [] }
        set { UserDefaults.standard.set(newValue, forKey: "autoAttachTaken") }
    }
    /// the sessions auto-attach pinned, so they can leave the list once they go quiet for good
    var autoPinned: [String] {
        get { UserDefaults.standard.stringArray(forKey: "autoAttachPinned") ?? [] }
        set { UserDefaults.standard.set(newValue, forKey: "autoAttachPinned") }
    }

    func toggleAutoAttach() {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        autoSince = autoSince == nil ? f.string(from: Date()) : nil
        rebuildMenu()
        poll()
    }

    /// New T3 Code threads you start join the watched list, with speaking for you on. A chat T3
    /// hands to another account (a new session, same T3 chat) stays watched only if it still was.
    func autoAttach() {
        guard let since = autoSince.flatMap(parseDate) else { return }
        var taken = autoTaken, mine = autoPinned, p = pinned
        // sessions auto-attach pinned that dropped out of the last 30 days leave the list
        let gone = mine.filter { threads[$0] == nil }
        if !gone.isEmpty {
            p.removeAll { gone.contains($0) }
            mine.removeAll { gone.contains($0) }
        }
        for t in threads.values where t.app == "T3 Code" && t.parent == nil && t.started_by == "user" {
            guard let chat = t.t3_thread, !p.contains(t.id) else { continue }
            // a brand-new chat speaks for you; a hand-off keeps what the watched session had
            var speak = true
            if taken.contains(chat) {
                // a hand-off of a chat that's still watched: the new session is watched too
                let prev = threads.values.first { $0.t3_thread == chat && $0.id != t.id && p.contains($0.id) }
                guard let prev, !mine.contains(t.id) else { continue }
                speak = prev.send ?? false
            } else {
                guard t.started.flatMap(parseDate).map({ $0 > since }) ?? false else { continue }
                taken.append(chat)
            }
            p.append(t.id)
            mine.append(t.id)
            if speak { Task { await Daemon.setSend(t.id, true) } }
        }
        if taken != autoTaken { autoTaken = Array(taken.suffix(1000)) }
        autoPinned = mine
        if p != pinned {
            pinned = p
            save()
        }
    }

    func togglePinned(_ id: String) {
        var p = pinned
        if let i = p.firstIndex(of: id) {
            p.remove(at: i)
            // unwatched means nothing is said for you there, now or when you watch it again
            Task { await Daemon.setSend(id, false) }
        } else {
            p.append(id)
        }
        pinned = p
        save()
        rebuildMenu()
    }

    func save() {
        let list = drops.compactMap(\.attachment)
        let ids = watchedIds()
        Task { await Daemon.setWatched(ids) }
        if let data = try? JSONEncoder().encode(list) { try? data.write(to: savePath) }
        writeStatus()
    }

    /// Window numbers change when an app restarts, so a saved drop goes back on that app's
    /// first window if its own is gone.
    func restore() {
        guard let data = try? Data(contentsOf: savePath), let list = try? JSONDecoder().decode([Attachment].self, from: data) else { return }
        let wins = onscreenWindows()
        for var a in list {
            if !wins.contains(where: { $0.number == a.window }), let w = wins.first(where: { $0.layer == 0 && $0.owner == a.owner }) {
                a.window = w.number
                a.pid = w.pid
            }
            let d = Drop(dispenser: false)
            d.attachment = a
            d.view.tone = .dull
            d.setSize(Drop.attachedSize)
            wire(d)
            drops.append(d)
        }
    }
}

// MARK: - Card shown when you click a drop

struct Card: View {
    let thread: ThreadInfo?
    let fallback: String
    let up: Bool
    let subagents: [ThreadInfo]
    let open: () -> Void
    let detach: () -> Void
    var openChat: () -> Void = {}
    /// just attached to a chat already underway: ask about what has no proof yet
    var ask = false
    @State private var marked: [Int64: String] = [:]
    @State private var showDone = false
    @State private var answered: Set<Int64> = []
    @State private var changed: [String: Int] = [:]

    /// One answer Mimetic gave for you. Pick another option to change it.
    func decisionRow(_ t: ThreadInfo, _ d: Decision) -> some View {
        let now = changed[d.at] ?? d.choice
        return VStack(alignment: .leading, spacing: 4) {
            Text(d.question).font(.callout).fixedSize(horizontal: false, vertical: true)
            ForEach(Array(d.options.enumerated()), id: \.offset) { i, o in
                Button {
                    guard i != now else { return }
                    changed[d.at] = i
                    Task { await Daemon.changeDecision(t.id, at: d.at, choice: i) }
                } label: {
                    HStack(alignment: .top, spacing: 6) {
                        Image(systemName: i == now ? "largecircle.fill.circle" : "circle")
                            .foregroundColor(i == now ? .accentColor : .secondary)
                        Text(o).font(.callout).fixedSize(horizontal: false, vertical: true)
                    }
                }
                .buttonStyle(.plain)
            }
            Text(changed[d.at] != nil || d.changed == true ? "Changed. Mimetic tells the agent, as you, the next time it stops."
                 : d.flagged ? "Jev wasn't sure, so this is the agent's own pick (or the easiest to undo)."
                 : "Jev picked this (\(Int(d.confidence * 100))% sure).\(d.sent ? "" : " Not sent: sending is off for this chat.")")
                .font(.caption2).foregroundColor(d.flagged && changed[d.at] == nil ? .orange : .secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(8)
        .background(RoundedRectangle(cornerRadius: 8).fill(Color.secondary.opacity(0.08)))
    }

    /// A to-do Mimetic has no proof for and you haven't answered: open, or only claimed.
    func unsure(_ x: Todo) -> Bool { !x.byYou && x.status != "done" && !answered.contains(x.id) }

    /// One question: did this get done?
    func askRow(_ x: Todo) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(x.shown).font(.callout).fixedSize(horizontal: false, vertical: true)
            if let w = x.yourWords {
                Text("You said: “\(w)”").font(.caption).foregroundColor(.secondary)
                    .lineLimit(3).fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: 6) {
                Button("Done") {
                    answered.insert(x.id); marked[x.id] = "done"
                    Task { await Daemon.setTodo(x.id, done: true) }
                }
                Button("Not yet") { answered.insert(x.id) }
                    .help("Leave it open; Mimetic keeps watching for proof")
                Button("Not a to-do") {
                    answered.insert(x.id); marked[x.id] = "dropped"
                    Task { await Daemon.setTodo(x.id, done: false, notATodo: true) }
                }
            }
            .controlSize(.small)
        }
        .padding(8)
        .background(RoundedRectangle(cornerRadius: 8).fill(Color.secondary.opacity(0.08)))
    }

    func status(_ x: Todo) -> String { marked[x.id] ?? x.status }

    /// One to-do; its circle marks it done or not done (you decide, and Mimetic keeps it).
    func row(_ x: Todo) -> some View {
        let st = status(x)
        return HStack(alignment: .top, spacing: 7) {
            Button {
                let done = st != "done"
                marked[x.id] = done ? "done" : "open"
                Task { await Daemon.setTodo(x.id, done: done) }
            } label: {
                Image(systemName: st == "done" ? "checkmark.circle.fill" : st == "claimed" ? "circle.dashed" : "circle")
                    .foregroundColor(st == "done" ? .green : st == "claimed" ? .blue : .secondary)
            }
            .buttonStyle(.plain)
            .help(st == "done" ? "Mark not done" : "Mark done")
            Text(x.shown).font(.callout).foregroundColor(st == "done" ? .secondary : .primary)
                .strikethrough(st == "done")
                .fixedSize(horizontal: false, vertical: true)
                .help(x.yourWords.map { "You said: “\($0)”" } ?? "")
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(thread?.title ?? fallback).font(.headline).lineLimit(2)
            if let t = thread {
                Text("\(t.app) · \(Tone.of(t.state).label). \(t.why)").font(.caption).foregroundColor(.secondary)
                let questions = ask ? t.todos.filter(unsure) : []
                if !questions.isEmpty {
                    Text("THIS CHAT WAS ALREADY GOING · DID THESE GET DONE?").font(.caption2).foregroundColor(.secondary)
                    Text("Mimetic can't see proof for these yet. What you say here counts as proof.")
                        .font(.caption).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
                    ForEach(Array(questions.prefix(6)), id: \.id) { x in askRow(x) }
                    if questions.count > 6 { Text("\(questions.count - 6) more after these").font(.caption).foregroundColor(.secondary) }
                } else if t.todos.isEmpty {
                    Text("No to-dos from your words yet.").font(.callout).foregroundColor(.secondary)
                } else {
                    let open = t.todos.filter { status($0) != "done" && status($0) != "dropped" }
                    let done = t.todos.filter { status($0) == "done" }
                    Text("TO-DOS · \(done.count) OF \(t.todos.count) DONE · CLICK A CIRCLE TO MARK IT").font(.caption2).foregroundColor(.secondary)
                    ForEach(Array(open.prefix(10)), id: \.id) { x in row(x) }
                    if open.count > 10 { Text("and \(open.count - 10) more").font(.caption).foregroundColor(.secondary) }
                    if !done.isEmpty {
                        DisclosureGroup("Done · \(done.count)", isExpanded: $showDone) {
                            VStack(alignment: .leading, spacing: 6) {
                                ForEach(done, id: \.id) { x in row(x) }
                            }
                            .padding(.top, 4)
                        }
                        .font(.callout)
                    }
                }
                if !subagents.isEmpty {
                    let left = subagents.filter { s in s.todos.contains { $0.status != "done" } }
                    Text("SUB-AGENTS · \(subagents.count - left.count) OF \(subagents.count) FINISHED").font(.caption2).foregroundColor(.secondary)
                    ForEach(subagents, id: \.id) { s in
                        let n = s.todos.filter { $0.status != "done" }.count
                        HStack(spacing: 7) {
                            Circle().fill(Color(nsColor: Tone.of(s.state).stops[2])).frame(width: 9, height: 9)
                            Text(s.title).font(.callout).lineLimit(1)
                            Spacer()
                            Text(n == 0 ? (s.todos.isEmpty ? "no asks" : "done") : "\(n) left").font(.caption).foregroundColor(.secondary)
                        }
                    }
                }
                if let ds = t.decisions, !ds.isEmpty {
                    Text("DECIDED FOR YOU · TAP ANOTHER OPTION TO CHANGE IT").font(.caption2).foregroundColor(.secondary)
                    ForEach(Array(ds.prefix(3)), id: \.at) { d in decisionRow(t, d) }
                }
                if let sp = t.spoke {
                    Text("SAID AS YOU · \(ago(sp.at).uppercased())").font(.caption2).foregroundColor(.secondary)
                    Text(sp.detail).font(.system(.callout, design: .monospaced))
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(8)
                        .background(RoundedRectangle(cornerRadius: 8).fill(Color.blue.opacity(0.12)))
                    Text(t.spoke_in_t3 == true
                         ? "It went into the chat as a message starting “[Mimetic, speaking for you]”. T3 Code marks it as sent through its tools, not typed by you."
                         : "The agent got this as Stop hook feedback, so \(t.app) shows it as a hook note starting “[Mimetic, speaking for you]”, not as your message.")
                        .font(.caption2).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
                }
                if let draft = t.draft, t.state != "done", !(t.spoke?.detail.hasSuffix(draft) ?? false) {
                    Text(t.send == true ? "SAYS AS YOU WHEN THE AGENT STOPS" : "WOULD SAY AS YOU").font(.caption2).foregroundColor(.secondary)
                    Text(draft).font(.system(.callout, design: .monospaced))
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(8)
                        .background(RoundedRectangle(cornerRadius: 8).fill(Color.blue.opacity(0.12)))
                    Text(t.send == true ? "Sending is on for this chat (right-click the drop to turn it off)." : "Only drafted. Right-click the drop > Speak for me in this chat to send it.")
                        .font(.caption2).foregroundColor(.secondary)
                }
            } else {
                Text(up ? "This thread hasn't been active in the last 30 days." : "The watcher is starting. Try again in a moment.")
                    .font(.callout).foregroundColor(.secondary)
            }
            HStack {
                Button("Open chat", action: openChat)
                Button("Open in Mimetic", action: open)
                Spacer()
                Button("Detach", action: detach)
            }
        }
        .padding(14)
        .frame(width: 340)
    }
}

/// Opens System Settings at Privacy & Security > Accessibility, with Mimetic added to the list.
func openAccessibilitySettings() {
    let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
    _ = AXIsProcessTrustedWithOptions(opts)
    if let u = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
        NSWorkspace.shared.open(u)
    }
}

// MARK: - Settings

struct SettingsView: View {
    @State private var anthropic = Keys.get("ANTHROPIC_API_KEY") ?? ""
    @State private var typesafe = Keys.get("TYPESAFE_API_KEY") ?? ""
    @State private var atLogin = SMAppService.mainApp.status == .enabled
    @State private var note = ""
    @State private var hooksNote = ""
    @State private var judge = (UserDefaults.standard.string(forKey: "judge") ?? "off") == "off" ? "off" : "on"
    @State private var judgeNote = ""
    @State private var accounts: [AccountStatus] = []
    @State private var t3 = false
    @State private var checking = true

    func show(_ r: ProvidersResp?) {
        if let r { accounts = r.accounts; t3 = r.t3 ?? false }
        checking = false
    }

    func loadProviders() async {
        checking = true
        show(await Daemon.providers())
    }

    /// Save the list; the watcher restarts so it also reads each account's own chats.
    func save(_ list: [Account]) {
        checking = true
        Task {
            show(await Daemon.saveProviders(list))
            Backend.restart()
        }
    }

    /// A Claude Code or Codex account in a folder you pick (its CLAUDE_CONFIG_DIR or CODEX_HOME).
    func addAccount(_ driver: String) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.showsHiddenFiles = true
        panel.message = "Pick the folder this \(driver == "claude" ? "Claude Code" : "Codex") account keeps its sign-in in, for example ~/.claude-work"
        panel.directoryURL = FileManager.default.homeDirectoryForCurrentUser
        guard panel.runModal() == .OK, let url = panel.url else { return }
        let home = url.path.replacingOccurrences(of: FileManager.default.homeDirectoryForCurrentUser.path, with: "~")
        let name = url.lastPathComponent.trimmingCharacters(in: CharacterSet(charactersIn: "."))
        var list = accounts.map(\.account)
        list.append(Account(id: "\(driver)-\(UUID().uuidString.prefix(8))", driver: driver, name: name.isEmpty ? driver : name, home: home, enabled: true))
        save(list)
    }

    /// Opens Terminal on the provider's own login (claude auth login / codex login), the same
    /// way T3 Code has you sign in. Mimetic never sees the password or token.
    func signIn(_ a: AccountStatus) {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("mimetic")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let f = dir.appendingPathComponent("sign-in-\(a.id).command")
        let bin = a.path.map { "'\($0)'" } ?? a.driver
        let args = a.driver == "claude" ? "auth login" : "login"
        let home = a.home.map { h -> String in
            let v = a.driver == "claude" ? "CLAUDE_CONFIG_DIR" : "CODEX_HOME"
            return "export \(v)=\"\(h.replacingOccurrences(of: "~", with: "$HOME"))\"\n"
        } ?? ""
        let script = "#!/bin/zsh -l\necho 'Signing in \(a.name)'\n\(home)\(bin) \(args)\necho\necho 'Done. Close this window and click Check again in Mimetic.'\n"
        try? script.write(to: f, atomically: true, encoding: .utf8)
        try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: f.path)
        NSWorkspace.shared.open(f)
        judgeNote = "Finish signing in \(a.name) in the Terminal window, then click Check again."
    }

    var inApplications: Bool {
        let p = Bundle.main.bundlePath
        return !p.contains("/AppTranslocation/") && !p.contains("/Volumes/") && (p.hasPrefix("/Applications/") || p.contains("/Applications/"))
    }

    var body: some View {
        Form {
            Section {
                Text("Mimetic watches your Claude Code, T3 Code and Codex threads on this Mac. It only reads, unless you turn on Speak for me for a chat (right-click its drop).")
                    .font(.callout).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Section(header: Text("Connect your coding apps")) {
                Text("Signing in lets Mimetic's judge use an account. The hook is separate: it lets Mimetic hear when an agent stops, so it can nudge for you. This adds it to every account below. Your other hooks are kept and a backup is saved next to each file.")
                    .font(.caption).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
                HStack {
                    Button("Connect Claude Code and Codex") {
                        hooksNote = inApplications
                            ? Backend.run(["hooks", "--apply"]).trimmingCharacters(in: .whitespacesAndNewlines)
                            : "Move Mimetic to your Applications folder first, then try again, so the hooks point at a place that stays put."
                        Task { await loadProviders() }
                    }
                    Spacer()
                }
                if !hooksNote.isEmpty { Text(hooksNote).font(.caption).textSelection(.enabled).fixedSize(horizontal: false, vertical: true) }
            }
            Section(header: Text("Accounts: sign in like T3 Code")) {
                Text("Connect as many Claude Code and Codex accounts as you like, each signed in through its own app in its own folder. Mimetic reads the chats in each one, and the judge asks them in order, moving on when one is signed out or out of usage. No keys or passwords go to Mimetic.")
                    .font(.caption).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
                if accounts.isEmpty {
                    Text(checking ? "Checking…" : "Start the watcher first").font(.caption).foregroundColor(.secondary)
                }
                ForEach(accounts, id: \.id) { a in
                    HStack {
                        Toggle("", isOn: Binding(get: { a.enabled }, set: { on in
                            save(accounts.map { $0.id == a.id ? Account(id: a.id, driver: a.driver, name: a.name, home: a.home, enabled: on) : $0.account })
                        })).labelsHidden()
                        VStack(alignment: .leading, spacing: 1) {
                            Text(a.name)
                            Text("\(a.driver == "claude" ? "Claude Code" : "Codex") · \(a.home ?? (a.driver == "claude" ? "~/.claude" : "~/.codex")) · \(a.hooked == true ? "hook connected" : "no hook yet")")
                                .font(.caption).foregroundColor(a.hooked == true ? .secondary : .orange)
                        }
                        Spacer()
                        if a.signed_in {
                            SwiftUI.Label("Signed in", systemImage: "checkmark.circle.fill").foregroundColor(.green).font(.callout)
                        } else if a.installed {
                            Button("Sign in…") { signIn(a) }
                        } else {
                            Button("Install…") { NSWorkspace.shared.open(URL(string: a.driver == "claude" ? "https://code.claude.com/docs/en/setup" : "https://github.com/openai/codex")!) }
                        }
                        Button { save(accounts.filter { $0.id != a.id }.map(\.account)) } label: { Image(systemName: "minus.circle") }
                            .buttonStyle(.borderless).help("Remove this account from Mimetic (its sign-in stays)")
                    }
                }
                HStack {
                    Menu("Add account") {
                        Button("Claude Code…") { addAccount("claude") }
                        Button("Codex…") { addAccount("codex") }
                    }
                    .fixedSize()
                    if t3 {
                        Button("Import from T3 Code") { checking = true; Task { show(await Daemon.importT3()); Backend.restart() } }
                    }
                    Button("Check again") { Task { await loadProviders() } }
                    Spacer()
                }
                Picker("Check my chats with", selection: $judge) {
                    Text("Off (word matching)").tag("off")
                    Text("These accounts").tag("on")
                }
                .onChange(of: judge) { v in
                    UserDefaults.standard.set(v, forKey: "judge")
                    Backend.restart()
                    judgeNote = v == "off" ? "Off. Mimetic matches words, which is often wrong." : "The watcher restarted. Chats with a drop get checked within a couple of minutes."
                }
                if !judgeNote.isEmpty { Text(judgeNote).font(.caption).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true) }
            }
            Section(header: Text("Keys (optional, saved in your Keychain)")) {
                SecureField("Anthropic API key: better to-dos", text: $anthropic)
                SecureField("TypeSafe API key: Jev judges every event", text: $typesafe)
                HStack {
                    Button("Save and restart the watcher") {
                        // say so when the Keychain refused, instead of looking saved
                        let failed = [("Anthropic", Keys.set("ANTHROPIC_API_KEY", anthropic)),
                                      ("TypeSafe", Keys.set("TYPESAFE_API_KEY", typesafe))]
                            .compactMap { name, err in err.map { "\(name) key not saved: \($0)" } }
                        if !failed.isEmpty {
                            note = failed.joined(separator: " ")
                        } else if Backend.owned || Backend.binary != nil {
                            Backend.restart()
                            note = "Saved. The watcher restarted with your keys."
                        } else {
                            note = "Saved. Restart Mimetic to use them."
                        }
                    }
                    Spacer()
                }
                if !note.isEmpty { Text(note).font(.caption).foregroundColor(.secondary) }
            }
            Section {
                Toggle("Open Mimetic when you log in", isOn: $atLogin)
                    .onChange(of: atLogin) { v in
                        do { if v { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() } } catch { atLogin = !v }
                    }
                Text("Log: ~/Library/Logs/mimetic.log").font(.caption).foregroundColor(.secondary).textSelection(.enabled)
            }
        }
        .formStyle(.grouped)
        .task { await loadProviders() }
        .frame(width: 460)
        .fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: - Hot key

var hotKeyRef: EventHotKeyRef?

func registerHotKey() {
    var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
    InstallEventHandler(GetApplicationEventTarget(), { _, _, _ in
        DispatchQueue.main.async { AppDelegate.shared?.togglePeek() }
        return noErr
    }, 1, &spec, nil, nil)
    let id = EventHotKeyID(signature: OSType(0x4D494D45), id: 1)
    RegisterEventHotKey(UInt32(kVK_ANSI_M), UInt32(cmdKey | optionKey), id, GetApplicationEventTarget(), 0, &hotKeyRef)
}

/// A menu-bar app has no menu bar of its own, and without one ⌘V, ⌘C, ⌘X and ⌘A do nothing in
/// text fields (you couldn't paste a key into Settings). The menu is never shown; it only
/// carries the shortcuts.
func editMenu() -> NSMenu {
    let main = NSMenu()
    let item = NSMenuItem()
    main.addItem(item)
    let edit = NSMenu(title: "Edit")
    edit.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
    let redo = edit.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "z")
    redo.keyEquivalentModifierMask = [.command, .shift]
    edit.addItem(.separator())
    edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
    edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
    edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
    edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
    item.submenu = edit
    return main
}

// MARK: - Start

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.mainMenu = editMenu()
app.run()
