// Mimetic for macOS: a Dock app that runs the watcher and shows its dashboard. Pick the chats it
// watches on the dashboard (or let it follow every new T3 Code thread you start); each one's
// to-dos, proof and state show there, and the Dock icon counts the chats waiting on you.
// Read-only unless you turn on Speak for me for a chat.

import AppKit
import ApplicationServices
import Security
import ServiceManagement
import SwiftUI
import WebKit

// MARK: - Daemon

let port = ProcessInfo.processInfo.environment["MIMETIC_PORT"] ?? "7457"
let base = "http://127.0.0.1:\(port)"

/// What the app needs to know about a chat; the dashboard shows the rest.
struct ThreadInfo: Decodable {
    let id: String; let title: String; let app: String; let state: String
    let parent: String?
    /// when it was started in T3 Code, by whom ("user", "agent", "system"), and T3's own chat id
    let started: String?
    let started_by: String?
    let t3_thread: String?
    /// you let Mimetic send its nudge into this chat
    let send: Bool?
}

func parseDate(_ iso: String) -> Date? {
    let f = ISO8601DateFormatter()
    f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    return f.date(from: iso) ?? ISO8601DateFormatter().date(from: iso)
}

struct StateResp: Decodable { let threads: [ThreadInfo] }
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
        guard let u = URL(string: "\(base)/api/state?days=30&all=true&brief=1"),
              let (d, _) = try? await session.data(from: u),
              let r = try? JSONDecoder().decode(StateResp.self, from: d) else { return nil }
        return Dictionary(r.threads.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
    }

    /// Tell the watcher which chats you watch; only those show on the dashboard.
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

    /// Start the bundled daemon unless one is already up, and give it a few seconds to answer,
    /// so the dashboard doesn't open on a watcher that isn't listening yet.
    static func ensure() async {
        if await healthy() { return }
        start()
        for _ in 0..<40 {
            try? await Task.sleep(nanoseconds: 250_000_000)
            if await healthy() { return }
        }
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

// MARK: - Windows and accessibility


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

// MARK: - Watched chats

/// What an older version saved for each drop on screen. Only the chat it watched still matters.
struct SavedDrop: Decodable { let threadId: String }

final class MenuAction: NSObject {
    let run: () -> Void
    init(_ run: @escaping () -> Void) { self.run = run }
    @objc func fire() { run() }
}

final class AppDelegate: NSObject, NSApplicationDelegate, WKScriptMessageHandler, WKNavigationDelegate {
    static var shared: AppDelegate?
    var threads: [String: ThreadInfo] = [:]
    var daemonUp = false
    var timer: Timer?

    var dataDir: URL {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("mimetic")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    func applicationDidFinishLaunching(_ n: Notification) {
        AppDelegate.shared = self
        keepOldDrops()
        NSApp.mainMenu = mainMenu()
        Task { @MainActor in
            await Backend.ensure()
            self.poll()
            self.openDashboard(nil)
            if !UserDefaults.standard.bool(forKey: "welcomed") {
                UserDefaults.standard.set(true, forKey: "welcomed")
                self.openSettings()
            }
        }
        // the dashboard keeps its own view fresh; this only follows new T3 threads, the Dock badge
        // and the watched list, so it can be slow
        let t = Timer.scheduledTimer(withTimeInterval: 10, repeats: true) { [weak self] _ in self?.poll() }
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    func applicationWillTerminate(_ n: Notification) { Backend.stop() }

    /// Closing the window keeps Mimetic watching; it's still in the Dock. Quit stops it.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if dashboard?.isVisible != true { openDashboard(nil) }
        return true
    }

    func applicationDockMenu(_ sender: NSApplication) -> NSMenu? {
        let m = NSMenu()
        add(m, autoSince != nil ? "Stop watching new T3 threads automatically" : "Watch every new T3 thread automatically") { [weak self] in self?.toggleAutoAttach() }
        return m
    }

    /// Chats watched with a drop on an older version stay watched.
    func keepOldDrops() {
        let path = dataDir.appendingPathComponent("drops.json")
        guard let data = try? Data(contentsOf: path), let list = try? JSONDecoder().decode([SavedDrop].self, from: data) else { return }
        var p = pinned
        for d in list where !p.contains(d.threadId) { p.append(d.threadId) }
        pinned = p
        try? FileManager.default.removeItem(at: path)
    }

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
            // the dashboard's "Open chat", "Watch" and "Stop watching" buttons reach the app through this
            cfg.userContentController.add(self, name: "mimetic")
            let web = WKWebView(frame: w.contentView!.bounds, configuration: cfg)
            web.autoresizingMask = [.width, .height]
            web.navigationDelegate = self
            w.contentView?.addSubview(web)
            w.center()
            w.setFrameAutosaveName("MimeticDashboard")
            dashboard = w
            webView = web
            web.load(URLRequest(url: url))
        } else if let web = webView {
            if thread != nil, let cur = web.url, cur.path == "/" {
                web.evaluateJavaScript("location.hash = '\(hash)'", completionHandler: nil)
            } else if web.url == nil || thread != nil || !pageLoaded {
                web.load(URLRequest(url: url))
            }
        }
        NSApp.activate(ignoringOtherApps: true)
        dashboard?.makeKeyAndOrderFront(nil)
    }

    /// The page loaded from the watcher. False until then, and again when a load fails (the
    /// watcher wasn't listening yet) or WebKit drops the page; the next poll that reaches the
    /// watcher loads it again.
    var pageLoaded = false

    func webView(_ w: WKWebView, didFinish n: WKNavigation!) {
        pageLoaded = true
        tellPage()
    }
    func webView(_ w: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) { pageLoaded = false }
    func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) { pageLoaded = false }
    func webViewWebContentProcessDidTerminate(_ w: WKWebView) {
        pageLoaded = false
        reloadIfNeeded()
    }

    func reloadIfNeeded() {
        guard daemonUp, !pageLoaded, let web = webView, !web.isLoading, let home = URL(string: base + "/") else { return }
        // the page it was on, hash and all, if it got that far
        if let cur = web.url, cur.host == "127.0.0.1" { web.load(URLRequest(url: cur)) } else { web.load(URLRequest(url: home)) }
    }

    func userContentController(_ c: WKUserContentController, didReceive m: WKScriptMessage) {
        guard let body = m.body as? [String: String] else { return }
        if let id = body["open"] { openChat(id) }
        if let id = body["watch"] { watch(id) }
        if let id = body["detach"] { unwatch(id) }
        if body["settings"] != nil { openSettings() }
        if body["auto"] != nil { toggleAutoAttach() }
    }

    /// Bring the chat to the front: its app, and for T3 Code the thread's row in the sidebar.
    func openChat(_ id: String) {
        let t = threads[id]
        let running = NSWorkspace.shared.runningApplications
        let app = t.flatMap { t in running.first { ($0.localizedName ?? "").hasPrefix(t.app) } }
        guard let app else {
            let alert = NSAlert()
            alert.messageText = "This chat has no window on this Mac"
            alert.informativeText = "It may run in a terminal you closed, or as a Remote Control session. Its to-dos are still on the dashboard."
            NSApp.activate(ignoringOtherApps: true)
            alert.runModal()
            return
        }
        app.activate(options: [.activateIgnoringOtherApps])
        guard t?.app == "T3 Code", let title = t?.title else { return }
        // pressing the thread's row needs Accessibility; ask the first time it's wanted
        if !AXIsProcessTrusted() {
            let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
            _ = AXIsProcessTrustedWithOptions(opts)
            return
        }
        let pid = app.processIdentifier
        DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + 0.3) { _ = pressRow(pid: pid, title: title) }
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

    // MARK: menus

    func add(_ m: NSMenu, _ title: String, _ key: String = "", mods: NSEvent.ModifierFlags = [.command], state: Bool? = nil, _ f: @escaping () -> Void) {
        let a = MenuAction(f)
        let i = NSMenuItem(title: title, action: #selector(MenuAction.fire), keyEquivalent: key)
        i.keyEquivalentModifierMask = mods
        i.target = a
        i.representedObject = a
        if let s = state { i.state = s ? .on : .off }
        m.addItem(i)
    }

    var autoItem: NSMenuItem?

    func mainMenu() -> NSMenu {
        let main = NSMenu()
        let appItem = NSMenuItem()
        main.addItem(appItem)
        let am = NSMenu(title: "Mimetic")
        add(am, "About Mimetic") { NSApp.orderFrontStandardAboutPanel(nil) }
        am.addItem(.separator())
        add(am, "Settings…", ",") { [weak self] in self?.openSettings() }
        am.addItem(.separator())
        add(am, "Hide Mimetic", "h") { NSApp.hide(nil) }
        add(am, "Quit Mimetic", "q") { NSApp.terminate(nil) }
        appItem.submenu = am

        let editItem = NSMenuItem()
        main.addItem(editItem)
        let edit = NSMenu(title: "Edit")
        edit.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        let redo = edit.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "z")
        redo.keyEquivalentModifierMask = [.command, .shift]
        edit.addItem(.separator())
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = edit

        let chatsItem = NSMenuItem()
        main.addItem(chatsItem)
        let cm = NSMenu(title: "Chats")
        add(cm, "Dashboard", "d") { [weak self] in self?.openDashboard(nil) }
        add(cm, "Reload", "r") { [weak self] in self?.webView?.reload() }
        cm.addItem(.separator())
        add(cm, "Watch every new T3 thread automatically", state: autoSince != nil) { [weak self] in self?.toggleAutoAttach() }
        autoItem = cm.items.last
        chatsItem.submenu = cm

        let winItem = NSMenuItem()
        main.addItem(winItem)
        let wm = NSMenu(title: "Window")
        wm.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        wm.addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        winItem.submenu = wm
        NSApp.windowsMenu = wm
        return main
    }

    // MARK: watching

    func poll() {
        Task { @MainActor in
            let s = await Daemon.state()
            daemonUp = s != nil
            guard let s else { return }
            threads = s
            reloadIfNeeded()
            autoAttach()
            // sent every time (an unchanged list writes nothing), so a failed send or a new
            // ledger catches up on the next poll
            await Daemon.setWatched(watchedIds())
            // the Dock icon counts the watched chats waiting on you
            let waiting = watchedIds().filter { threads[$0]?.state == "needs_you" }.count
            NSApp.dockTile.badgeLabel = waiting > 0 ? "\(waiting)" : nil
            autoItem?.state = autoSince != nil ? .on : .off
            tellPage()
            writeStatus()
        }
    }

    /// The dashboard shows whether new T3 threads are watched automatically; only the app knows.
    func tellPage() {
        webView?.evaluateJavaScript("window.appState && appState({auto: \(autoSince != nil)})", completionHandler: nil)
    }

    func writeStatus() {
        let list: [[String: Any]] = watchedIds().map { id in ["thread": id, "title": threads[id]?.title ?? "", "app": threads[id]?.app ?? ""] }
        let o: [String: Any] = ["accessibility": AXIsProcessTrusted(), "watched": list, "at": ISO8601DateFormatter().string(from: Date())]
        if let data = try? JSONSerialization.data(withJSONObject: o, options: [.prettyPrinted, .sortedKeys]) {
            try? data.write(to: dataDir.appendingPathComponent("app-status.json"))
        }
    }

    /// The chats Mimetic watches, picked on the dashboard or followed automatically.
    var pinned: [String] {
        get { UserDefaults.standard.stringArray(forKey: "pinned") ?? [] }
        set { UserDefaults.standard.set(newValue, forKey: "pinned") }
    }

    func watchedIds() -> [String] { pinned }

    func watch(_ id: String) {
        var p = pinned
        guard !p.contains(id) else { return }
        p.append(id)
        pinned = p
        // a T3 chat you picked yourself isn't one for auto-watch to take up again later
        if let c = threads[id]?.t3_thread, !autoTaken.contains(c) { autoTaken.append(c) }
        Task { @MainActor in
            await Daemon.setWatched(self.watchedIds())
            self.poll()
        }
    }

    /// Stop watching a chat: it leaves the dashboard, and nothing more is said for you there.
    func unwatch(_ id: String) {
        pinned.removeAll { $0 == id }
        autoPinned.removeAll { $0 == id }
        // following new T3 threads mustn't bring it back (with speaking for you on)
        if let c = threads[id]?.t3_thread, !autoTaken.contains(c) { autoTaken.append(c) }
        Task { @MainActor in
            await Daemon.setSend(id, false)
            await Daemon.setWatched(self.watchedIds())
            self.poll()
        }
    }

    /// Watch every new T3 Code thread you start, with "Speak for me" on: on since this time, off
    /// when nil. Only threads you started (not an agent) after it was turned on, never a sub-agent.
    var autoSince: String? {
        get { UserDefaults.standard.string(forKey: "autoAttachSince") }
        set { UserDefaults.standard.set(newValue, forKey: "autoAttachSince") }
    }
    /// T3 chats auto-attach already took up (by T3's own id, which survives a hand-off to another
    /// account), so one you stop watching stays unwatched
    var autoTaken: [String] {
        get { UserDefaults.standard.stringArray(forKey: "autoAttachTaken") ?? [] }
        set { UserDefaults.standard.set(newValue, forKey: "autoAttachTaken") }
    }
    /// the sessions auto-attach added, so they can leave the list once they go quiet for good
    var autoPinned: [String] {
        get { UserDefaults.standard.stringArray(forKey: "autoAttachPinned") ?? [] }
        set { UserDefaults.standard.set(newValue, forKey: "autoAttachPinned") }
    }

    func toggleAutoAttach() {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        autoSince = autoSince == nil ? f.string(from: Date()) : nil
        autoItem?.state = autoSince != nil ? .on : .off
        tellPage()
        poll()
    }

    /// New T3 Code threads you start join the watched list, with speaking for you on. A chat T3
    /// hands to another account (a new session, same T3 chat) stays watched only if it still was.
    func autoAttach() {
        guard let since = autoSince.flatMap(parseDate) else { return }
        var taken = autoTaken, mine = autoPinned, p = pinned
        // sessions auto-attach added that dropped out of the last 30 days leave the list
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
        if p != pinned { pinned = p }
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
                Text("Mimetic watches your Claude Code, T3 Code and Codex threads on this Mac. It only reads, unless you turn on Speak for me for a chat on the dashboard.")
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
                    judgeNote = v == "off" ? "Off. Mimetic matches words, which is often wrong." : "The watcher restarted. Watched chats get checked within a couple of minutes."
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

// MARK: - Start

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
