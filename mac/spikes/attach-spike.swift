// Attach spike: Homerow-style "label everything, pick one, stay on it", to prove how drops could
// attach to any chat in any app. Not part of the app; nothing here ships.
//
//   swift mac/spikes/attach-spike.swift          then press ⌥⌘J over any app
//   swift mac/spikes/attach-spike.swift --now    labels the frontmost app 3 seconds after start
//
// Needs Accessibility for the app you run it from (Terminal, iTerm, …). Prints timings and which
// notifications each app actually sends while you scroll, so we can compare apps.
//
// Read-only. The one write is AXManualAccessibility = true on the target app, which tells Electron
// apps to build their accessibility tree (Mimetic already does this).
//
// How it works, the way Homerow (and its open-source parent, Vimac) does it:
//  - one pass over the frontmost window's accessibility tree, reading role, position, size and title
//    in one batched call per element, and skipping every subtree that is scrolled or clipped away
//  - tables and outlines give only their visible rows; web areas (Electron, Chrome, Safari) answer one
//    search-predicate call with every visible link and button instead of a walk of thousands of nodes
//  - one transparent window draws all the labels at once
// What Homerow doesn't need and a drop does is staying attached. Here that's event driven: an
// AXObserver on the app plus a listen-only watch on scroll and drag, and only while something moves,
// the element's frame is re-read every display frame off the main thread. Idle, it costs nothing but
// a once-a-second check that the row still shows the same chat (lists reuse rows as you scroll).

import AppKit
import ApplicationServices
import Carbon.HIToolbox

setvbuf(stdout, nil, _IOLBF, 0)

// MARK: - Accessibility, batched

func attrs(_ el: AXUIElement, _ names: [String]) -> [String: AnyObject] {
    var out: CFArray?
    guard AXUIElementCopyMultipleAttributeValues(el, names as CFArray, AXCopyMultipleAttributeOptions(rawValue: 0), &out) == .success,
          let vals = out as? [AnyObject] else { return [:] }
    var d: [String: AnyObject] = [:]
    for (n, v) in zip(names, vals) {
        // a missing attribute comes back as an AXValue holding an error
        if CFGetTypeID(v) == AXValueGetTypeID(), AXValueGetType(v as! AXValue) == .axError { continue }
        d[n] = v
    }
    return d
}

func one(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: CFTypeRef?
    return AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success ? v : nil
}

func rect(_ d: [String: AnyObject]) -> CGRect? {
    guard let pv = d[kAXPositionAttribute], let sv = d[kAXSizeAttribute],
          CFGetTypeID(pv) == AXValueGetTypeID(), CFGetTypeID(sv) == AXValueGetTypeID() else { return nil }
    var p = CGPoint.zero, s = CGSize.zero
    guard AXValueGetValue(pv as! AXValue, .cgPoint, &p), AXValueGetValue(sv as! AXValue, .cgSize, &s) else { return nil }
    return CGRect(origin: p, size: s)
}

/// Reads an element's frame; nil once the element is gone (the app rebuilt or recycled it).
func frameOf(_ el: AXUIElement) -> CGRect? { rect(attrs(el, [kAXPositionAttribute, kAXSizeAttribute])) }

func label(_ d: [String: AnyObject]) -> String {
    for k in [kAXTitleAttribute, kAXDescriptionAttribute] {
        if let s = d[k] as? String, !s.isEmpty { return s }
    }
    return ""
}

/// The words a row shows: its own title, or its first few text children.
func rowText(_ el: AXUIElement) -> String {
    var queue = [el], seen = 0, parts: [String] = []
    while !queue.isEmpty, seen < 40, parts.count < 3 {
        let e = queue.removeFirst()
        seen += 1
        let d = attrs(e, [kAXRoleAttribute, kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute])
        var s = label(d)
        if s.isEmpty, d[kAXRoleAttribute] as? String == kAXStaticTextRole { s = d[kAXValueAttribute] as? String ?? "" }
        if !s.isEmpty, s.count < 200 { parts.append(s) }
        if let kids = one(e, kAXChildrenAttribute) as? [AXUIElement] { queue.append(contentsOf: kids.prefix(8)) }
    }
    return parts.joined(separator: " · ")
}

// MARK: - The scan (what Homerow does when you press its key)

struct Target {
    let el: AXUIElement
    let role: String
    let frame: CGRect
    /// a whole chat pane (web area, terminal text) rather than a row in a list
    let pane: Bool
}

let skipRoles: Set<String> = ["AXMenuBar", "AXMenuBarItem", "AXMenu", "AXMenuItem"]
let clipRoles: Set<String> = ["AXScrollArea", "AXList", "AXOutline", "AXTable", "AXWebArea", "AXGroup"]
let rowRoles: Set<String> = ["AXRow", "AXLink", "AXButton", "AXRadioButton", "AXCell", "AXTab"]
let webKeys = ["AXLinkSearchKey", "AXButtonSearchKey", "AXControlSearchKey", "AXRadioGroupSearchKey", "AXHeadingSearchKey"]
let baseAttrs = [kAXRoleAttribute, kAXPositionAttribute, kAXSizeAttribute, kAXTitleAttribute, kAXDescriptionAttribute]

final class Scan {
    var visited = 0
    var webCalls = 0
    var targets: [Target] = []
    let deadline = Date().addingTimeInterval(0.8)

    func consider(_ el: AXUIElement, _ role: String, _ f: CGRect, _ text: String) {
        if role == "AXWebArea" || role == kAXTextAreaRole, f.width > 200, f.height > 150 {
            targets.append(Target(el: el, role: role, frame: f, pane: true))
            return
        }
        // a chat row: text-sized and wide, not an icon button
        guard rowRoles.contains(role), f.height >= 14, f.height <= 90, f.width >= (text.isEmpty ? 120 : 60) else { return }
        // Homerow shows one label per thing: skip a row's own buttons and text
        if targets.contains(where: { !$0.pane && $0.frame.contains(CGPoint(x: f.midX, y: f.midY)) }) { return }
        targets.append(Target(el: el, role: role, frame: f, pane: false))
    }

    func walk(_ el: AXUIElement, clip: CGRect, depth: Int) {
        guard visited < 5000, depth < 60, Date() < deadline else { return }
        visited += 1
        let d = attrs(el, baseAttrs)
        let role = d[kAXRoleAttribute] as? String ?? ""
        if skipRoles.contains(role) { return }   // reading a menu's children opens it
        var clip = clip
        if let f = rect(d), f.width > 0, f.height > 0 {
            guard f.intersects(clip) else { return }   // scrolled away or off screen: skip the whole subtree
            if clipRoles.contains(role) { clip = clip.intersection(f) }
            consider(el, role, f.intersection(clip), label(d))
        }
        if role == "AXWebArea", let found = searchVisible(el) {
            for k in found {
                visited += 1
                let kd = attrs(k, baseAttrs)
                if let f = rect(kd), f.intersects(clip) { consider(k, kd[kAXRoleAttribute] as? String ?? "", f.intersection(clip), label(kd)) }
            }
            return
        }
        // tables and outlines: only the rows on screen, not the thousands above and below
        let kids = (role == kAXTableRole || role == kAXOutlineRole ? one(el, kAXVisibleRowsAttribute) : nil) ?? one(el, kAXChildrenAttribute)
        for k in (kids as? [AXUIElement]) ?? [] { walk(k, clip: clip, depth: depth + 1) }
    }

    /// Chromium and WebKit answer one call with every visible link and button in the page.
    func searchVisible(_ web: AXUIElement) -> [AXUIElement]? {
        var q: [String: Any] = ["AXDirection": "AXDirectionNext", "AXImmediateDescendantsOnly": false, "AXResultsLimit": -1, "AXVisibleOnly": true]
        func ask() -> [AXUIElement] {
            webCalls += 1
            var out: CFTypeRef?
            guard AXUIElementCopyParameterizedAttributeValue(web, "AXUIElementsForSearchPredicate" as CFString, q as CFDictionary, &out) == .success else { return [] }
            return out as? [AXUIElement] ?? []
        }
        q["AXSearchKey"] = webKeys
        let all = ask()
        if !all.isEmpty { return all }
        // older Chromium takes one key per call
        var seen = Set<AXUIElement>(), list: [AXUIElement] = []
        for k in webKeys {
            q["AXSearchKey"] = k
            for e in ask() where seen.insert(e).inserted { list.append(e) }
        }
        return list.isEmpty ? nil : list
    }
}

// MARK: - Screen coordinates

/// AX and CoreGraphics measure from the top-left of the main screen; AppKit from its bottom-left.
var primaryHeight: CGFloat { NSScreen.screens.first?.frame.height ?? 0 }
func toCocoa(_ r: CGRect) -> NSRect { NSRect(x: r.minX, y: primaryHeight - r.maxY, width: r.width, height: r.height) }
func toCocoa(_ p: CGPoint) -> NSPoint { NSPoint(x: p.x, y: primaryHeight - p.y) }

/// The app whose window you'd see at this point (no Screen Recording needed: only bounds and owner).
func ownerPid(at p: CGPoint) -> pid_t? {
    let me = ProcessInfo.processInfo.processIdentifier
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    for w in list {
        guard let pid = w[kCGWindowOwnerPID as String] as? pid_t, pid != me,
              (w[kCGWindowLayer as String] as? Int) == 0,
              let bd = w[kCGWindowBounds as String] as? NSDictionary,
              let b = CGRect(dictionaryRepresentation: bd as CFDictionary), b.contains(p) else { continue }
        return pid
    }
    return nil
}

// MARK: - Labels (one window draws them all)

final class KeyWindow: NSWindow {
    override var canBecomeKey: Bool { true }
}

final class ChipsView: NSView {
    var chips: [(code: String, frame: NSRect, pane: Bool)] = []
    var typed = ""
    var onPick: ((Int) -> Void)?
    var onCancel: (() -> Void)?

    override var acceptsFirstResponder: Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        let font = NSFont.monospacedSystemFont(ofSize: 11, weight: .bold)
        for c in chips where c.code.hasPrefix(typed) {
            let outline = NSBezierPath(roundedRect: c.frame.insetBy(dx: 0.5, dy: 0.5), xRadius: 4, yRadius: 4)
            (c.pane ? NSColor.systemBlue : NSColor.systemYellow).withAlphaComponent(0.55).setStroke()
            outline.lineWidth = 1
            outline.stroke()
            let text = NSAttributedString(string: c.code, attributes: [.font: font, .foregroundColor: NSColor.black])
            let s = text.size()
            let chip = NSRect(x: c.frame.minX + 2, y: c.frame.maxY - s.height - 4, width: s.width + 8, height: s.height + 2)
            (c.pane ? NSColor.systemTeal : NSColor.systemYellow).setFill()
            NSBezierPath(roundedRect: chip, xRadius: 3, yRadius: 3).fill()
            text.draw(at: NSPoint(x: chip.minX + 4, y: chip.minY + 1))
        }
    }

    override func keyDown(with e: NSEvent) {
        if e.keyCode == UInt16(kVK_Escape) { onCancel?(); return }
        guard let ch = e.charactersIgnoringModifiers?.uppercased(), ch.count == 1 else { return }
        typed += ch
        if let i = chips.firstIndex(where: { $0.code == typed }) { onPick?(i); return }
        if !chips.contains(where: { $0.code.hasPrefix(typed) }) { typed = "" }
        needsDisplay = true
    }

    override func mouseDown(with e: NSEvent) {
        let p = convert(e.locationInWindow, from: nil)
        // the smallest thing under the click, so a row wins over the pane around it
        let hits = chips.indices.filter { chips[$0].frame.contains(p) }
        if let i = hits.min(by: { chips[$0].frame.width * chips[$0].frame.height < chips[$1].frame.width * chips[$1].frame.height }) {
            onPick?(i)
        } else {
            onCancel?()
        }
    }
}

func codes(_ n: Int) -> [String] {
    let keys = Array("ASDFGHJKLQWERTYUIOPZXCVBNM").map(String.init)
    if n <= keys.count { return Array(keys.prefix(n)) }
    return Array(keys.flatMap { a in keys.map { a + $0 } }.prefix(n))
}

// MARK: - Staying attached

final class Dot: NSView {
    override func draw(_ dirtyRect: NSRect) {
        let g = NSGradient(colors: [NSColor(white: 0.97, alpha: 1), NSColor(white: 0.55, alpha: 1)])
        g?.draw(in: NSBezierPath(ovalIn: bounds.insetBy(dx: 1, dy: 1)), relativeCenterPosition: NSPoint(x: -0.3, y: 0.4))
    }
}

/// Where a scroll, drag or app notification is coming from, and how often, so we can compare apps.
var seen: [String: Int] = [:]

final class Follower {
    let pid: pid_t
    let appEl: AXUIElement
    var el: AXUIElement
    let role: String
    let pane: Bool
    /// what the row says, so we notice when the list reuses it for another chat
    let text: String
    /// the scroll area around it: the drop hides while the row is scrolled out of it
    let clip: AXUIElement?
    let panel: NSPanel
    let q = DispatchQueue(label: "attach-spike.follow", qos: .userInteractive)
    var observer: AXObserver?
    var monitor: Any?
    var timer: Timer?
    var slow: Timer?
    var reading = false
    var lost = false
    var burstUntil = Date.distantPast
    var frames = 0
    var readMs: [Double] = []

    init(pid: pid_t, target t: Target) {
        self.pid = pid
        appEl = AXUIElementCreateApplication(pid)
        el = t.el
        role = t.role
        pane = t.pane
        text = t.pane ? "" : rowText(t.el)
        var cur = t.el, found: AXUIElement?
        for _ in 0..<30 {
            guard let p = one(cur, kAXParentAttribute) else { break }
            cur = p as! AXUIElement
            let r = one(cur, kAXRoleAttribute) as? String ?? ""
            if r == kAXWindowRole { break }
            if ["AXScrollArea", "AXOutline", "AXTable", "AXList", "AXWebArea"].contains(r) { found = cur; break }
        }
        clip = t.pane ? nil : found
        panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 18, height: 18), styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.level = .floating
        panel.ignoresMouseEvents = true
        panel.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary]
        panel.contentView = Dot(frame: panel.contentRect(forFrameRect: panel.frame))
        print("attached to \(role)\(text.isEmpty ? "" : " \"\(text)\""), inside \(clip.flatMap { one($0, kAXRoleAttribute) as? String } ?? "its window")")
    }

    func start() {
        let refcon = Unmanaged.passUnretained(self).toOpaque()
        if AXObserverCreate(pid, { _, _, note, refcon in
            guard let refcon else { return }
            let me = Unmanaged<Follower>.fromOpaque(refcon).takeUnretainedValue()
            me.poke(note as String)
        }, &observer) == .success, let obs = observer {
            let notes = [kAXWindowMovedNotification, kAXWindowResizedNotification, kAXFocusedWindowChangedNotification,
                         kAXValueChangedNotification, kAXLayoutChangedNotification, kAXRowCountChangedNotification,
                         kAXSelectedChildrenChangedNotification, kAXUIElementDestroyedNotification, "AXScrollPositionChanged"]
            for n in notes { AXObserverAddNotification(obs, appEl, n as CFString, refcon) }
            AXObserverAddNotification(obs, el, kAXUIElementDestroyedNotification as CFString, refcon)
            CFRunLoopAddSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(obs), .defaultMode)
        }
        // listen only: scrolling, dragging a window or a divider, paging with keys
        monitor = NSEvent.addGlobalMonitorForEvents(matching: [.scrollWheel, .leftMouseDragged, .leftMouseUp, .keyDown]) { [weak self] e in
            self?.poke("event.\(e.type == .scrollWheel ? "scroll" : e.type == .keyDown ? "key" : "drag")")
        }
        slow = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.check() }
        poke("start")
    }

    /// Something may have moved: follow every display frame until it's been still for a moment.
    func poke(_ why: String) {
        seen[why, default: 0] += 1
        burstUntil = Date().addingTimeInterval(0.35)
        guard timer == nil else { return }
        let t = Timer(timeInterval: 1.0 / 120, repeats: true) { [weak self] _ in self?.tick() }
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    func tick() {
        guard Date() < burstUntil else {
            timer?.invalidate()
            timer = nil
            report()
            check()
            return
        }
        refresh()
    }

    /// One batched read of the row's frame (and its scroll area's), off the main thread.
    func refresh() {
        guard !reading, !lost else { return }
        reading = true
        let el = self.el, clip = self.clip
        q.async { [weak self] in
            let t0 = CFAbsoluteTimeGetCurrent()
            let f = frameOf(el)
            let c = clip.flatMap(frameOf)
            let ms = (CFAbsoluteTimeGetCurrent() - t0) * 1000
            DispatchQueue.main.async {
                guard let self else { return }
                self.reading = false
                self.readMs.append(ms)
                self.place(f, c)
            }
        }
    }

    func place(_ f: CGRect?, _ c: CGRect?) {
        guard let f, f.width > 0 else { lose("the row is gone"); return }
        let spot = pane ? CGPoint(x: f.maxX - 20, y: f.minY + 20) : CGPoint(x: f.maxX - 14, y: f.midY)
        if let c, !c.contains(CGPoint(x: f.midX, y: f.midY)) {
            panel.orderOut(nil)   // scrolled out of its list
            return
        }
        let p = toCocoa(spot)
        panel.setFrameOrigin(NSPoint(x: p.x - 9, y: p.y - 9))
        if !panel.isVisible { panel.orderFrontRegardless() }
        frames += 1
    }

    /// Once a second while idle: is the row still showing the same chat, and is its window in front?
    func check() {
        let el = self.el, text = self.text, pane = self.pane, pid = self.pid, clip = self.clip
        q.async { [weak self] in
            let f = frameOf(el)
            let c = clip.flatMap(frameOf)
            let same = pane || (f != nil && rowText(el) == text)
            let front = f.map { ownerPid(at: CGPoint(x: $0.midX, y: $0.midY)) == pid } ?? false
            DispatchQueue.main.async {
                guard let self else { return }
                if !same { self.lose(f == nil ? "the row is gone" : "the list reused the row for another chat"); return }
                if !front { self.panel.orderOut(nil); return }
                if self.lost { self.lost = false }
                self.place(f, c)
            }
        }
    }

    /// The app rebuilt or recycled the row: look for the one that shows the same chat again.
    func lose(_ why: String) {
        panel.orderOut(nil)
        guard !lost else { return }
        lost = true
        print("lost it (\(why)), looking for \"\(text)\" again")
        let root = clip ?? appEl, text = self.text, role = self.role
        q.async { [weak self] in
            let t0 = CFAbsoluteTimeGetCurrent()
            let s = Scan()
            s.walk(root, clip: CGRect(x: -1e5, y: -1e5, width: 2e5, height: 2e5), depth: 0)
            let match = s.targets.first { !$0.pane && $0.role == role && rowText($0.el) == text }
            let ms = Int((CFAbsoluteTimeGetCurrent() - t0) * 1000)
            DispatchQueue.main.async {
                guard let self else { return }
                guard let match else {
                    print("  not on screen (\(ms) ms); it stays hidden until it scrolls back")
                    self.lost = false   // the once-a-second check tries again
                    return
                }
                print("  found it again in \(ms) ms")
                self.el = match.el
                self.lost = false
                if let o = self.observer {
                    AXObserverAddNotification(o, match.el, kAXUIElementDestroyedNotification as CFString, Unmanaged.passUnretained(self).toOpaque())
                }
                self.poke("refound")
            }
        }
    }

    func report() {
        guard !readMs.isEmpty else { return }
        let sorted = readMs.sorted()
        let p50 = sorted[sorted.count / 2], p95 = sorted[min(sorted.count - 1, sorted.count * 95 / 100)]
        print(String(format: "followed %d frames, frame read p50 %.2f ms p95 %.2f ms; heard: %@", frames, p50, p95,
                     seen.sorted { $0.value > $1.value }.map { "\($0.key)×\($0.value)" }.joined(separator: " ")))
        readMs.removeAll()
        frames = 0
    }

    func stop() {
        timer?.invalidate()
        slow?.invalidate()
        if let monitor { NSEvent.removeMonitor(monitor) }
        if let observer { CFRunLoopRemoveSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(observer), .defaultMode) }
        panel.orderOut(nil)
    }
}

// MARK: - The app

var onHotKey: (() -> Void)?

final class Spike: NSObject, NSApplicationDelegate {
    var overlay: KeyWindow?
    var view: ChipsView?
    var targets: [Target] = []
    var targetApp: NSRunningApplication?
    var followers: [Follower] = []
    var hotKey: EventHotKeyRef?

    func applicationDidFinishLaunching(_ n: Notification) {
        let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        if !AXIsProcessTrustedWithOptions(opts) {
            print("Allow Accessibility for this terminal in System Settings > Privacy & Security, then run again.")
        }
        AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), 0.25)   // a hung app can't stall us
        var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        InstallEventHandler(GetApplicationEventTarget(), { _, _, _ in onHotKey?(); return noErr }, 1, &spec, nil, nil)
        RegisterEventHotKey(UInt32(kVK_ANSI_J), UInt32(cmdKey | optionKey), EventHotKeyID(signature: OSType(0x4D494D45), id: 1),
                            GetApplicationEventTarget(), 0, &hotKey)
        onHotKey = { [weak self] in self?.label() }
        print("⌥⌘J over any app labels its chats; type the letters or click one to attach a drop. ⌃C quits.")
        if CommandLine.arguments.contains("--now") {
            print("labelling the frontmost app in 3 seconds…")
            DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in self?.label() }
        }
    }

    func label() {
        guard overlay == nil, let app = NSWorkspace.shared.frontmostApplication,
              app.processIdentifier != ProcessInfo.processInfo.processIdentifier else { return }
        targetApp = app
        let pid = app.processIdentifier
        let screens = NSScreen.screens.reduce(CGRect.null) { $0.union($1.frame) }
        DispatchQueue.global(qos: .userInteractive).async { [weak self] in
            let t0 = CFAbsoluteTimeGetCurrent()
            let ax = AXUIElementCreateApplication(pid)
            let electron = AXUIElementSetAttributeValue(ax, "AXManualAccessibility" as CFString, kCFBooleanTrue) == .success
            let s = Scan()
            if let w = one(ax, kAXFocusedWindowAttribute) {
                s.walk(w as! AXUIElement, clip: CGRect(x: screens.minX, y: 0, width: screens.width, height: screens.height), depth: 0)
            }
            let ms = Int((CFAbsoluteTimeGetCurrent() - t0) * 1000)
            print("\(app.localizedName ?? "app"): \(s.visited) elements in \(ms) ms, \(s.webCalls) web searches\(electron ? ", Electron" : ""), \(s.targets.count) chat-like targets")
            DispatchQueue.main.async { self?.show(s.targets) }
        }
    }

    func show(_ list: [Target]) {
        guard !list.isEmpty else { print("nothing to label (no focused window, or the app shows no accessibility tree)"); return }
        targets = list
        let frame = NSScreen.screens.reduce(NSRect.null) { $0.union($1.frame) }
        let w = KeyWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        w.isOpaque = false
        w.backgroundColor = .clear
        w.level = .statusBar
        w.hasShadow = false
        w.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        let v = ChipsView(frame: NSRect(origin: .zero, size: frame.size))
        let names = codes(list.count)
        v.chips = list.enumerated().map { i, t -> (code: String, frame: NSRect, pane: Bool) in
            let r = toCocoa(t.frame)
            return (names[i], NSRect(x: r.minX - frame.minX, y: r.minY - frame.minY, width: r.width, height: r.height), t.pane)
        }
        v.onPick = { [weak self] i in self?.pick(i) }
        v.onCancel = { [weak self] in self?.close() }
        w.contentView = v
        overlay = w
        view = v
        NSApp.activate(ignoringOtherApps: true)
        w.makeKeyAndOrderFront(nil)
        w.makeFirstResponder(v)
    }

    func pick(_ i: Int) {
        let t = targets[i]
        let pid = targetApp?.processIdentifier ?? 0
        close()
        let f = Follower(pid: pid, target: t)
        followers.append(f)
        f.start()
    }

    func close() {
        overlay?.orderOut(nil)
        overlay = nil
        view = nil
        targetApp?.activate()
    }
}

let application = NSApplication.shared
let spike = Spike()
application.delegate = spike
application.setActivationPolicy(.accessory)
application.run()
