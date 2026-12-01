// Run with sh scripts/macos/test-selection.sh. The test uses its own Tauri settings.
import AppKit
import ApplicationServices

struct Failure: Error { let message: String }
func require(_ success: Bool, _ message: String) throws {
    if !success { throw Failure(message: message) }
}

func pump(_ seconds: TimeInterval) {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end {
        if let event = NSApp.nextEvent(matching: .any, until: min(end, Date().addingTimeInterval(0.01)),
                                       inMode: .default, dequeue: true) {
            NSApp.sendEvent(event)
        }
        NSApp.updateWindows()
    }
}

let board = NSPasteboard.general
let original = "original text"
let rich = Data(#"{\rtf1\ansi original text}"#.utf8)
let privateType = NSPasteboard.PasteboardType("org.textgo.test.private")
let png = Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAADklEQVR4nGP4z8AAQv8BD/kD/YURmXYAAAAASUVORK5CYII=")!

func seed(_ item: NSPasteboardItem = NSPasteboardItem()) {
    item.setString(original, forType: .string)
    item.setData(rich, forType: .rtf)
    board.clearContents()
    board.writeObjects([item])
}

final class OpaqueControl: NSView {
    var presses = 0
    var drags = 0
    override var acceptsFirstResponder: Bool { true }
    override func mouseDown(with event: NSEvent) {
        presses += 1
        window?.makeFirstResponder(self)
    }
    override func mouseDragged(with event: NSEvent) { drags += 1 }
    override func keyDown(with event: NSEvent) {
        if (window as? SourceWindow)?.handleCopy(event) != true { super.keyDown(with: event) }
    }
}

final class SourceWindow: NSWindow {
    var testPID: Int32 = 0
    var copies = 0
    var imageReply = false
    var replyDelay: TimeInterval = 0
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        handleCopy(event) || super.performKeyEquivalent(with: event)
    }
    func handleCopy(_ event: NSEvent) -> Bool {
        guard event.modifierFlags.contains(.command), event.keyCode == 8 || event.charactersIgnoringModifiers == "c" else { return false }
        guard event.cgEvent?.getIntegerValueField(.eventSourceUnixProcessID) == Int64(testPID) else { return true }
        copies += 1
        let reply = { [self] in
            board.clearContents()
            if imageReply { board.setData(png, forType: .png) }
            else { board.setString("selected text", forType: .string) }
        }
        if replyDelay > 0 { DispatchQueue.main.asyncAfter(deadline: .now() + replyDelay, execute: reply) }
        else { reply() }
        return true
    }

    func mouse(_ type: CGEventType, x: CGFloat) {
        let p = convertPoint(toScreen: NSPoint(x: x, y: 55))
        let point = CGPoint(x: p.x, y: NSScreen.screens[0].frame.maxY - p.y)
        // Move first: a press posted away from the cursor can register as a drag from its old position.
        if type == .leftMouseDown, CGEvent(source: nil)?.location != point {
            CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: point, mouseButton: .left)!
                .post(tap: .cghidEventTap)
            pump(0.08)
        }
        let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point, mouseButton: .left)!
        event.setIntegerValueField(.mouseEventClickState, value: 1)
        event.post(tap: .cghidEventTap)
        pump(0.05)
    }

    func drag() {
        mouse(.leftMouseDown, x: 45)
        mouse(.leftMouseDragged, x: 100)
        mouse(.leftMouseUp, x: 145)
    }

    func focus() throws {
        NSApp.activate(ignoringOtherApps: true)
        makeKeyAndOrderFront(nil)
        orderFrontRegardless()
        pump(0.4)
        let p = convertPoint(toScreen: NSPoint(x: 45, y: 55))
        try require(NSWindow.windowNumber(at: p, belowWindowWithWindowNumber: 0) == windowNumber,
                    "Test window is covered")
        mouse(.leftMouseDown, x: 45)
        mouse(.leftMouseUp, x: 45)
        pump(0.6)
        try require(isKeyWindow && NSApp.isActive, "Test window did not receive focus")
    }
}

final class SlowFormat: NSObject, NSPasteboardItemDataProvider {
    var onRead: (() -> Void)?
    func pasteboard(_ pasteboard: NSPasteboard?, item: NSPasteboardItem,
                    provideDataForType type: NSPasteboard.PasteboardType) {
        let work = onRead
        onRead = nil
        if Thread.isMainThread { work?() } else { DispatchQueue.main.sync { work?() } }
        item.setData(Data([1, 2, 3]), forType: type)
    }
}

// The drag rule appends each selection it receives to this file.
let ruleLog = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("textgo-selection-regression-\(getpid()).log")
func ruleSelections() -> [String] {
    ((try? String(contentsOf: ruleLog, encoding: .utf8)) ?? "").split(separator: "\n").map(String.init)
}

func mixedItem() -> NSPasteboardItem {
    let item = NSPasteboardItem()
    item.setData(png, forType: .png)
    item.setString("new caption", forType: .string)
    item.setString("private data", forType: privateType)
    return item
}

func checkRollback(_ source: SourceWindow, mixed: Bool) throws {
    seed()
    source.imageReply = true
    let copies = source.copies
    source.drag()
    pump(0.08)
    try require(source.copies == copies + 1 && board.data(forType: .png) == png, "Missing source PNG")
    source.mouse(.leftMouseDown, x: 210)
    source.mouse(.leftMouseUp, x: 210)
    if mixed {
        board.clearContents()
        board.writeObjects([mixedItem()])
        let revision = board.changeCount
        pump(1.3)
        try require(board.changeCount == revision && board.data(forType: .png) == png &&
                    board.string(forType: .string) == "new caption" && board.string(forType: privateType) == "private data",
                    "A cancelled selection overwrote a newer mixed-format image")
    } else {
        pump(1.3)
        try require(board.string(forType: .string) == original && board.data(forType: .rtf) == rich,
                    "Original text and RTF were not restored after the click")
    }
}

// The click comes before the image reply, which TextGO observes. A later item from
// another application must survive the cancelled capture.
func checkReplyThenNewerItem(_ source: SourceWindow) throws {
    seed()
    source.imageReply = true
    source.replyDelay = 0.25
    defer { source.replyDelay = 0; source.imageReply = false }
    let copies = source.copies
    source.drag()
    let sent = Date().addingTimeInterval(1)
    while source.copies == copies && Date() < sent { pump(0.005) }
    try require(source.copies == copies + 1, "Copy was not sent")
    source.mouse(.leftMouseDown, x: 210)
    source.mouse(.leftMouseUp, x: 210)
    let replied = Date().addingTimeInterval(1)
    while board.data(forType: .png) != png && Date() < replied { pump(0.005) }
    try require(board.data(forType: .png) == png, "Missing delayed source PNG")
    pump(0.1) // TextGO polls every 5 ms
    board.clearContents()
    board.writeObjects([mixedItem()])
    let revision = board.changeCount
    pump(1.3)
    try require(board.changeCount == revision && board.data(forType: .png) == png &&
                board.string(forType: .string) == "new caption" && board.string(forType: privateType) == "private data",
                "A cancelled selection rolled back an item written after its reply")
}

// A file promise cannot be backed up for an automatic copy. The drag rule must still
// run, through the same ordinary read used with copy on select off.
func checkUnrestorableClipboard(_ source: SourceWindow) throws {
    source.imageReply = false
    let item = NSPasteboardItem()
    item.setString(original, forType: .string)
    let promise = NSPasteboard.PasteboardType(NSFilePromiseReceiver.readableDraggedTypes[0])
    try require(item.setData(Data([1]), forType: promise), "Cannot create a file promise")
    board.clearContents()
    board.writeObjects([item])
    let rules = ruleSelections().count
    let copies = source.copies
    source.drag()
    pump(1.5)
    try require(ruleSelections().dropFirst(rules) == ["selected text"],
                "Drag rule did not run once without a restorable clipboard (got \(Array(ruleSelections().dropFirst(rules))), " +
                "copies \(source.copies - copies), text \(board.string(forType: .string) ?? "nil"), types \(board.types ?? []))")
    try require(source.copies == copies + 1 && board.string(forType: .string) == original,
                "The ordinary read did not restore the original text")
}

func checkDelayedDrag(_ source: SourceWindow, _ control: OpaqueControl) throws {
    let destination = NSWindow(contentRect: source.frame, styleMask: [.titled], backing: .buffered, defer: false)
    defer { destination.orderOut(nil) }
    destination.setFrame(source.frame, display: false)
    let editor = NSTextView(frame: source.contentView!.bounds)
    editor.string = "preexisting selection in B"
    destination.contentView?.addSubview(editor)
    let delayed = SlowFormat()
    var overlapConfirmed = false
    delayed.onRead = {
        // TextGO's main thread is fetching this representation for the preceding drag.
        let presses = control.presses
        let drags = control.drags
        source.mouse(.leftMouseDown, x: 45)
        source.mouse(.leftMouseDragged, x: 100)
        let beganInSource = source.isKeyWindow && control.presses == presses + 1 && control.drags > drags
        destination.makeKeyAndOrderFront(nil)
        destination.makeFirstResponder(editor)
        editor.selectAll(nil)
        pump(0.05)
        let p = source.convertPoint(toScreen: NSPoint(x: 45, y: 55))
        overlapConfirmed = beganInSource && destination.isKeyWindow &&
            NSWindow.windowNumber(at: p, belowWindowWithWindowNumber: 0) == destination.windowNumber
        source.mouse(.leftMouseUp, x: 145)
    }
    let item = NSPasteboardItem()
    item.setDataProvider(delayed, forTypes: [privateType])
    seed(item)
    let revision = board.changeCount
    let rules = ruleSelections().count
    source.drag()
    pump(1.5)
    try require(overlapConfirmed && destination.isKeyWindow, "Delayed cross-window drag did not run")
    try require(board.changeCount == revision && board.string(forType: .string) == original,
                "Cross-window drag changed the clipboard")
    // The drag cannot be bound to its source, so its rule reads the focused window as
    // with copy on select off, without touching the clipboard.
    try require(ruleSelections().dropFirst(rules) == ["preexisting selection in B"],
                "Unbound drag rule did not run once (got \(Array(ruleSelections().dropFirst(rules))))")
}

func run() throws {
    try require(CommandLine.arguments.count == 2, "Expected an isolated TextGO executable")
    let fm = FileManager.default
    let settings = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: false)
        .appendingPathComponent("top.xylitol.textgo.selection-regression")
    try fm.createDirectory(at: settings, withIntermediateDirectories: false)
    defer { try? fm.removeItem(at: settings) }
    try? fm.removeItem(at: ruleLog)
    defer { try? fm.removeItem(at: ruleLog) }
    let drag = "MouseClick+MouseMove"
    let config: [String: Any] = [
        "copyOnSelect": true, "forceGetSelection": true, "iBeamCursor": false,
        "longPress": false, "blacklist": [], "minimizeToTray": true,
        "scripts": [["id": "log", "lang": "shell",
                     "script": "printf '%s\\n' \"$selection\" >> '\(ruleLog.path)'"]],
        "shortcuts": [drag: ["mode": "quiet",
                             "rules": [["id": "log", "shortcut": drag, "case": "", "action": "script-log"]]]]
    ]
    try JSONSerialization.data(withJSONObject: config).write(to: settings.appendingPathComponent(".settings.dat"))
    let saved = try (board.pasteboardItems ?? []).map { item -> NSPasteboardItem in
        let copy = NSPasteboardItem()
        for type in item.types {
            try require(!NSFilePromiseReceiver.readableDraggedTypes.contains(type.rawValue),
                        "Cannot preserve an active clipboard file promise")
            guard let data = item.data(forType: type), copy.setData(data, forType: type) else {
                throw Failure(message: "Cannot preserve clipboard data")
            }
        }
        return copy
    }
    let focus = NSWorkspace.shared.frontmostApplication
    let mouse = CGEvent(source: nil)?.location
    defer {
        board.clearContents()
        if !saved.isEmpty { board.writeObjects(saved) }
        if let mouse = mouse { CGWarpMouseCursorPosition(mouse) }
        focus?.activate(options: [.activateIgnoringOtherApps])
    }
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    app.finishLaunching()
    let source = SourceWindow(contentRect: NSRect(x: 0, y: 0, width: 530, height: 180),
                              styleMask: [.titled], backing: .buffered, defer: false)
    source.center()
    let control = OpaqueControl(frame: source.contentView!.bounds)
    control.setAccessibilityElement(true)
    control.setAccessibilityRole(.button)
    source.contentView?.addSubview(control)
    let proc = Process()
    proc.executableURL = URL(fileURLWithPath: CommandLine.arguments[1])
    try proc.run()
    defer { if proc.isRunning { proc.terminate(); proc.waitUntilExit() } }
    source.testPID = proc.processIdentifier
    pump(8)
    try require(proc.isRunning, "TextGO exited before the test")
    try source.focus()
    seed()
    let beforeDrag = source.copies
    source.drag()
    pump(1.2)
    try require(source.copies == beforeDrag + 1 && board.string(forType: .string) == "selected text",
                "Normal drag failed (received \(source.copies - beforeDrag) copies, selected text present: \(board.string(forType: .string) == "selected text"))")
    try checkRollback(source, mixed: false)
    var failures: [String] = []
    do { try checkRollback(source, mixed: true) }
    catch { failures.append(String(describing: error)) }
    do { try checkReplyThenNewerItem(source) }
    catch { failures.append(String(describing: error)) }
    do { try checkUnrestorableClipboard(source) }
    catch { failures.append(String(describing: error)) }
    do { try checkDelayedDrag(source, control) }
    catch { failures.append(String(describing: error)) }
    try require(failures.isEmpty, failures.joined(separator: "\n"))
    print("PASS normal drag, image rollback, newer mixed formats, write after reply, unrestorable clipboard and delayed cross-window drag")
}

do { try run() } catch { print("FAIL", error); exit(1) }
