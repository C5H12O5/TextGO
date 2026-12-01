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
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        handleCopy(event) || super.performKeyEquivalent(with: event)
    }
    func handleCopy(_ event: NSEvent) -> Bool {
        guard event.modifierFlags.contains(.command), event.keyCode == 8 || event.charactersIgnoringModifiers == "c" else { return false }
        guard event.cgEvent?.getIntegerValueField(.eventSourceUnixProcessID) == Int64(testPID) else { return true }
        copies += 1
        board.clearContents()
        if imageReply { board.setData(png, forType: .png) }
        else { board.setString("selected text", forType: .string) }
        return true
    }

    func mouse(_ type: CGEventType, x: CGFloat) {
        let p = convertPoint(toScreen: NSPoint(x: x, y: 55))
        let point = CGPoint(x: p.x, y: NSScreen.screens[0].frame.maxY - p.y)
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
        let item = NSPasteboardItem()
        item.setData(png, forType: .png)
        item.setString("new caption", forType: .string)
        item.setString("private data", forType: privateType)
        board.clearContents()
        board.writeObjects([item])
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
    source.drag()
    pump(1.5)
    try require(overlapConfirmed && destination.isKeyWindow, "Delayed cross-window drag did not run")
    try require(board.changeCount == revision && board.string(forType: .string) == original,
                "Cross-window drag changed the clipboard")
}

func run() throws {
    try require(CommandLine.arguments.count == 2, "Expected an isolated TextGO executable")
    let fm = FileManager.default
    let settings = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: false)
        .appendingPathComponent("top.xylitol.textgo.selection-regression")
    try fm.createDirectory(at: settings, withIntermediateDirectories: false)
    defer { try? fm.removeItem(at: settings) }
    let config: [String: Any] = ["copyOnSelect": true, "forceGetSelection": true, "iBeamCursor": false,
                                  "longPress": false, "blacklist": [], "shortcuts": [:], "minimizeToTray": true]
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
    do { try checkDelayedDrag(source, control) }
    catch { failures.append(String(describing: error)) }
    try require(failures.isEmpty, failures.joined(separator: "\n"))
    print("PASS normal drag, image rollback, newer mixed formats and delayed cross-window drag")
}

do { try run() } catch { print("FAIL", error); exit(1) }
