// Spike 20: what passkey (WebAuthn) paths does an ad-hoc signed app get on macOS?
// Read only: every WebAuthn call is aborted after 4 s and every ASAuthorization flow is cancelled,
// so nothing can be created or signed without a click. Assertions only for ASAuthorization.
// Non-persistent store, test page on http://localhost only. See docs/SPIKES.md section 20.
import AuthenticationServices
import Cocoa
import IOKit.hid
import WebKit

setbuf(stdout, nil)
let PAGE = "http://localhost:8720/"
let ABORT_MS = 4000
let app = NSApplication.shared
app.setActivationPolicy(.accessory)

func now() -> Double { CFAbsoluteTimeGetCurrent() }
func spin(_ s: Double, until: () -> Bool = { false }) { let end = now() + s; while now() < end && !until() { RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.02)) } }
func line(_ s: String) { print(s) }

// Windows of other processes on screen: a new one during a call is the sign of a system sheet.
func windows() -> [Int: String] {
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    var out: [Int: String] = [:]
    for w in list {
        guard let n = w[kCGWindowNumber as String] as? Int, let o = w[kCGWindowOwnerName as String] as? String else { continue }
        out[n] = o + ((w[kCGWindowOwnerPID as String] as? Int32) == getpid() ? " (self)" : "")
    }
    return out
}
/// Runs `start`, spins until `done()` or `hard` seconds, and returns the owners of windows that appeared meanwhile.
func watch(_ hard: Double, start: () -> Void, done: () -> Bool) -> [String] {
    let base = windows(); var seen = Set<String>()
    start()
    let end = now() + hard
    while now() < end && !done() {
        spin(0.2)
        for (n, o) in windows() where base[n] == nil { seen.insert(o) }
    }
    return seen.sorted()
}

// WebKit's own API tests make a window report itself key so a page has focus without taking it
// from the user (TestWKWebViewHostWindow). Used only in the "window reports key" variants.
final class KeyWin: NSWindow {
    var fakeKey = false
    override var isKeyWindow: Bool { fakeKey || super.isKeyWindow }
    override var canBecomeKey: Bool { true }
}
let win = KeyWin(contentRect: NSRect(x: -5000, y: -5000, width: 400, height: 300), styleMask: [.titled], backing: .buffered, defer: false)
win.alphaValue = 0.01
win.orderFront(nil)

// 1. Private WebKit names, read only (nothing is called on them).
line("== private WebKit names (read only)")
let panelCls: AnyClass? = NSClassFromString("_WKWebAuthenticationPanel")
line("_WKWebAuthenticationPanel class: \(panelCls != nil)")
if let c = panelCls {
    var n: UInt32 = 0
    if let m = class_copyMethodList(c, &n) { line("  methods: " + (0 ..< Int(n)).map { NSStringFromSelector(method_getName(m[$0])) }.sorted().joined(separator: " ")); free(m) }
}
if let p = objc_getProtocol("WKUIDelegatePrivate") {
    var names: [String] = []
    for req in [true, false] { var n: UInt32 = 0; if let d = protocol_copyMethodDescriptionList(p, req, true, &n) { for i in 0 ..< Int(n) { if let s = d[i].name { names.append(NSStringFromSelector(s)) } }; free(d) } }
    line("WKUIDelegatePrivate authentication methods: " + names.filter { $0.lowercased().contains("authentication") }.sorted().joined(separator: " "))
} else { line("WKUIDelegatePrivate protocol: not found at runtime") }
let prefs = WKPreferences()
for k in ["_webAuthenticationEnabled", "_webAuthenticationModernEnabled", "_digitalCredentialsEnabled"] {
    let sel = NSSelectorFromString(k)
    line("WKPreferences \(k): " + (prefs.responds(to: sel) ? "\(prefs.value(forKey: k) ?? "nil")" : "not present"))
}

// 2. WKWebView on http://localhost.
final class UI: NSObject, WKUIDelegate, WKNavigationDelegate {
    var finished = false, panelCalls = 0, answerPanel = false
    func webView(_ w: WKWebView, didFinish n: WKNavigation!) { finished = true }
    // Private hook, used only in the "panel" variant to see whether WebKit routes the call to it.
    @objc(_webView:runWebAuthenticationPanel:initiatedByFrame:completionHandler:)
    func runPanel(_ w: WKWebView, _ panel: AnyObject, _ frame: WKFrameInfo, _ done: @escaping (Int) -> Void) {
        panelCalls += 1; done(0) // 0 = _WKWebAuthenticationPanelResultUnavailable
    }
    override func responds(to s: Selector!) -> Bool {
        if s == NSSelectorFromString("_webView:runWebAuthenticationPanel:initiatedByFrame:completionHandler:") { return answerPanel }
        return super.responds(to: s)
    }
}
func makeView(_ ui: UI) -> WKWebView? {
    let cfg = WKWebViewConfiguration()
    cfg.websiteDataStore = .nonPersistent()
    let v = WKWebView(frame: NSRect(x: 0, y: 0, width: 400, height: 300), configuration: cfg)
    v.uiDelegate = ui; v.navigationDelegate = ui
    win.contentView?.addSubview(v)
    v.load(URLRequest(url: URL(string: PAGE)!))
    spin(8) { ui.finished }
    return ui.finished ? v : nil
}
func callAsync(_ v: WKWebView, _ body: String, _ args: [String: Any], hard: Double) -> (String, [String]) {
    var out: String?
    let seen = watch(hard, start: {
        v.callAsyncJavaScript(body, arguments: args, in: nil, in: .page) { r in
            switch r { case .success(let x): out = "\(x ?? "nil")"; case .failure(let e): out = "js error: \(e)" }
        }
    }, done: { out != nil })
    return (out ?? "no answer in \(hard) s", seen)
}
func evalNoGesture(_ v: WKWebView, _ kind: String, hard: Double) -> (String, [String]) {
    v.evaluateJavaScript("window.__r = null; probe('\(kind)', \(ABORT_MS)).then(r => window.__r = r); 0", completionHandler: nil)
    var out: String?
    let seen = watch(hard, start: {}, done: {
        v.evaluateJavaScript("window.__r") { x, _ in if let s = x as? String { out = s } }
        return out != nil
    })
    return (out ?? "no answer in \(hard) s", seen)
}

line("== WKWebView, non-persistent store, \(PAGE)")
for variant in ["evaluateJavaScript (no gesture)", "callAsyncJavaScript (gesture)", "callAsyncJavaScript, window reports key", "callAsyncJavaScript, window reports key + private panel delegate"] {
    let ui = UI(); ui.answerPanel = variant.contains("panel")
    win.fakeKey = variant.contains("reports key")
    guard let v = makeView(ui) else { line("FAIL \(variant): page did not load"); continue }
    if win.fakeKey {
        win.makeFirstResponder(v)
        NotificationCenter.default.post(name: NSWindow.didBecomeKeyNotification, object: win)
        spin(0.5)
        line("\(variant) caps: " + callAsync(v, "return await caps()", [:], hard: 5).0)
    }
    if variant == "callAsyncJavaScript (gesture)" {
        line("caps: " + callAsync(v, "return await caps()", [:], hard: 5).0)
    }
    for kind in ["get", "create"] {
        let t0 = now()
        let (r, seen) = variant.hasPrefix("evaluate") ? evalNoGesture(v, kind, hard: 8) : callAsync(v, "return await probe(kind, ms)", ["kind": kind, "ms": ABORT_MS], hard: 8)
        line("\(variant) \(kind): \(r) | new windows: \(seen.isEmpty ? "none" : seen.joined(separator: ", ")) | \(Int((now() - t0) * 1000)) ms")
    }
    if ui.answerPanel { line("private panel delegate calls: \(ui.panelCalls)") }
    v.removeFromSuperview()
}

// 3. ASAuthorization, assertions only, on a domain this app is not associated with.
final class Auth: NSObject, ASAuthorizationControllerDelegate, ASAuthorizationControllerPresentationContextProviding {
    var result: String?
    func authorizationController(controller: ASAuthorizationController, didCompleteWithAuthorization a: ASAuthorization) { result = "AUTHORIZED \(type(of: a.credential))" }
    func authorizationController(controller: ASAuthorizationController, didCompleteWithError e: Error) {
        let n = e as NSError; result = "error \(n.domain) \(n.code): \(n.localizedDescription) \(n.userInfo)"
    }
    func presentationAnchor(for controller: ASAuthorizationController) -> ASPresentationAnchor { win }
}
func runAuth(_ name: String, _ req: ASAuthorizationRequest) {
    let a = Auth(); let c = ASAuthorizationController(authorizationRequests: [req])
    c.delegate = a; c.presentationContextProvider = a
    var cancelled = false
    let t0 = now()
    let seen = watch(8, start: { c.performRequests() }, done: {
        if !cancelled && now() - t0 > Double(ABORT_MS) / 1000 { cancelled = true; c.cancel() }
        return a.result != nil
    })
    if a.result == nil { c.cancel(); spin(2) { a.result != nil } }
    line("\(name): \(a.result ?? "no answer") | cancel sent: \(cancelled) | new windows: \(seen.isEmpty ? "none" : seen.joined(separator: ", ")) | \(Int((now() - t0) * 1000)) ms")
}
line("== ASAuthorization (assertion only, rp example.com)")
let challenge = Data(count: 32)
let plat = ASAuthorizationPlatformPublicKeyCredentialProvider(relyingPartyIdentifier: "example.com")
runAuth("platform, app style (needs associated domain)", plat.createCredentialAssertionRequest(challenge: challenge))
runAuth("platform, browser style (clientData)", plat.createCredentialAssertionRequest(clientData: ASPublicKeyCredentialClientData(challenge: challenge, origin: "https://example.com")))
runAuth("security key, app style", ASAuthorizationSecurityKeyPublicKeyCredentialProvider(relyingPartyIdentifier: "example.com").createCredentialAssertionRequest(challenge: challenge))
let mgr = ASAuthorizationWebBrowserPublicKeyCredentialManager()
line("browser manager authorizationStateForPlatformCredentials: \(mgr.authorizationStateForPlatformCredentials.rawValue) (0 authorized, 1 denied, 2 not determined)")
if #available(macOS 26.2, *) { line("browser manager isDeviceConfiguredForPasskeys: \(ASAuthorizationWebBrowserPublicKeyCredentialManager.isDeviceConfiguredForPasskeys)") }

// 4. FIDO HID: can this app open security keys directly (usage page 0xF1D0)?
line("== IOHIDManager, FIDO usage page only")
let hid = IOHIDManagerCreate(kCFAllocatorDefault, IOOptionBits(kIOHIDOptionsTypeNone))
IOHIDManagerSetDeviceMatching(hid, [kIOHIDDeviceUsagePageKey: 0xF1D0] as CFDictionary)
let rc = IOHIDManagerOpen(hid, IOOptionBits(kIOHIDOptionsTypeNone))
let devs = (IOHIDManagerCopyDevices(hid) as? Set<IOHIDDevice>)?.count ?? 0
line("IOHIDManagerOpen: 0x\(String(UInt32(bitPattern: rc), radix: 16)) (0 = success), FIDO devices: \(devs)")
IOHIDManagerClose(hid, IOOptionBits(kIOHIDOptionsTypeNone))
line("== done, pid \(getpid())")
exit(0)
