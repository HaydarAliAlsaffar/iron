// Spike 14e (Phase 6 step 0e): does a snapshot started by the native event monitor at a real Enter or
// click still read the typed username and password on a page that clears the fields and navigates
// on submit? Iron only: no helper, no Apple code, no real passwords (random test values, compared
// in memory, printed as SHA-256 prefixes only).
// Harness from spike 15 (spikes/15-field-binding/main.swift): a UIElement app started with `open -g`,
// one borderless window at alpha 0.01, never activated; events go through NSApp.sendEvent (the local
// monitor runs there) and mouse events then to the WKWebView, the same order as a real click.
// Three timings are recorded on every page in one pass (all read-only, so they do not disturb each other):
//   inline    the monitor sends the snapshot eval before it returns the event (Enter keyDown, mouseDown)
//   after     one main-queue hop after the event, as Iron's names.rs lookup runs (Enter keyDown, mouseUp)
//   listener  a trusted capture listener in Iron's private world posts the values to native (fallback)
import Cocoa
import CryptoKit
import WebKit

let PRIVATE_JS = #"""
(() => {
  if (window.top !== window) return;
  const BTN = (e) => !!e && ((e.tagName === 'BUTTON' && (e.type || 'submit') === 'submit') || (e.tagName === 'INPUT' && (e.type === 'submit' || e.type === 'image')));
  const snap = (from) => {
    let f = from && from.form;
    if (!f) f = [...document.forms].find((x) => x.querySelector('input[type=password]'));
    if (!f) return { u: null, p: null, path: location.pathname, why: 'no-form' };
    const ins = [...f.querySelectorAll('input')];
    const pw = ins.find((e) => e.type === 'password');
    if (!pw) return { u: null, p: null, path: location.pathname, why: 'no-password-field' };
    const user = ins.slice(0, ins.indexOf(pw)).reverse().find((e) => /^(text|email|tel)$/.test(e.type));
    return { u: user ? user.value : null, p: pw.value, path: location.pathname };
  };
  const post = (kind, from) => { try { webkit.messageHandlers.snap.postMessage(JSON.stringify(Object.assign({ kind }, snap(from)))); } catch (_e) {} };
  addEventListener('keydown', (ev) => { if (ev.isTrusted && ev.key === 'Enter' && !ev.isComposing) post('enter', document.activeElement); }, true);
  addEventListener('mousedown', (ev) => { if (ev.isTrusted && ev.button === 0 && BTN(ev.target)) post('click', ev.target); }, true);
  window.__iron = { snap: () => JSON.stringify(snap(document.activeElement)), rectOf: (s) => { const r = document.querySelector(s).getBoundingClientRect(), v = visualViewport; return JSON.stringify({ x: r.left, y: r.top, w: r.width, h: r.height, vw: v.width, vh: v.height }); } };
})();
"""#

func now() -> Double { ProcessInfo.processInfo.systemUptime }
func J(_ v: Any?) -> [String: Any] {
    guard let s = v as? String, let d = s.data(using: .utf8), let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any] else { return [:] }
    return o
}
func h(_ s: String) -> String { SHA256.hash(data: Data(s.utf8)).prefix(6).map { String(format: "%02x", $0) }.joined() }
// Letters and digits with their ANSI key codes, so typed text arrives as real key events.
let KEYS: [(Character, UInt16)] = [("a", 0), ("s", 1), ("d", 2), ("f", 3), ("h", 4), ("g", 5), ("z", 6), ("x", 7), ("c", 8), ("v", 9), ("b", 11), ("q", 12), ("w", 13), ("e", 14), ("r", 15), ("y", 16), ("t", 17), ("1", 18), ("2", 19), ("3", 20), ("4", 21), ("6", 22), ("5", 23), ("9", 25), ("7", 26), ("8", 28), ("0", 29), ("o", 31), ("u", 32), ("i", 34), ("p", 35), ("l", 37), ("j", 38), ("k", 40), ("n", 45), ("m", 46)]
func randomText(_ n: Int) -> String { String((0..<n).map { _ in KEYS.randomElement()!.0 }) }

final class KeyWin: NSWindow { override var canBecomeKey: Bool { true } }

struct Snap { var u: String?; var p: String?; var path = "" }
final class Case { var inline: Snap?; var after: Snap?; var listener: Snap?; var nav = false; var evals = 0 }

final class Spike: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
    let world = WKContentWorld.world(name: "iron-spike14e")
    var win: NSWindow!, web: WKWebView!
    var loaded = false, evNo = 0, frontChanged = false, frontMoves = 0
    var cur = Case()
    var lines: [String] = []

    func say(_ l: String) { lines.append(l); print(l) }
    func spin(_ s: Double, until: () -> Bool = { false }) {
        let end = now() + s
        while now() < end && !until() {
            if let e = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 0.002), inMode: .default, dequeue: true) { NSApp.sendEvent(e) }
        }
    }
    func eval(_ js: String, page: Bool = false) -> Any? {
        var done = false; var res: Any?
        web.evaluateJavaScript(js, in: nil, in: page ? .page : world) { r in
            if case .success(let v) = r { res = v }
            done = true
        }
        spin(3) { done }
        return res
    }
    func snapNow(_ store: @escaping (Snap) -> Void) {
        cur.evals += 1
        let c = cur
        web.evaluateJavaScript("__iron.snap()", in: nil, in: world) { r in
            var s = Snap(u: nil, p: nil, path: "(script error)")
            if case .success(let v) = r { let j = J(v); s = Snap(u: j["u"] as? String, p: j["p"] as? String, path: j["path"] as? String ?? "") }
            if c === self.cur { store(s) }
        }
    }

    func setup() {
        let cfg = WKWebViewConfiguration()
        cfg.userContentController.addUserScript(WKUserScript(source: PRIVATE_JS, injectionTime: .atDocumentStart, forMainFrameOnly: true, in: world))
        cfg.userContentController.add(self, contentWorld: world, name: "snap")
        web = WKWebView(frame: NSRect(x: 0, y: 0, width: 800, height: 600), configuration: cfg)
        web.navigationDelegate = self
        let sf = NSScreen.main!.visibleFrame
        win = KeyWin(contentRect: NSRect(x: sf.midX - 400, y: sf.midY - 300, width: 800, height: 600), styleMask: [.borderless], backing: .buffered, defer: false)
        win.alphaValue = 0.01; win.ignoresMouseEvents = true; win.collectionBehavior = [.stationary, .ignoresCycle]; win.hasShadow = false; win.isReleasedWhenClosed = false
        win.contentView = web
        win.orderFront(nil); win.makeKey(); win.makeFirstResponder(web)
        NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp, .keyDown]) { [self] e in
            guard e.window === win else { return e }
            let enter = e.type == .keyDown && (e.keyCode == 36 || e.keyCode == 76) && e.modifierFlags.intersection(.deviceIndependentFlagsMask).isEmpty
            if enter || e.type == .leftMouseDown { snapNow { self.cur.inline = $0 } } // before WebKit gets the event
            if enter || e.type == .leftMouseUp { DispatchQueue.main.async { self.snapNow { self.cur.after = $0 } } }
            return e
        }
        let startFront = NSWorkspace.shared.frontmostApplication?.processIdentifier
        let t = Timer(timeInterval: 0.1, repeats: true) { [self] _ in
            let p = NSWorkspace.shared.frontmostApplication?.processIdentifier
            // Only this app becoming frontmost counts: the user may switch apps during the run.
            if p == getpid() { frontChanged = true }
            if p != startFront { frontMoves += 1 }
        }
        RunLoop.main.add(t, forMode: .common)
    }
    // The listener's message counts only when the monitor saw a real event in this case (evals > 0).
    func userContentController(_ u: WKUserContentController, didReceive m: WKScriptMessage) {
        guard m.world == world, cur.evals > 0, cur.listener == nil else { return }
        let j = J(m.body)
        cur.listener = Snap(u: j["u"] as? String, p: j["p"] as? String, path: j["path"] as? String ?? "")
    }
    // A submit or script navigation to /done replaces the page, as a real site's next page would.
    func webView(_ w: WKWebView, decidePolicyFor a: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        if a.request.url?.path == "/done" {
            decisionHandler(.cancel); cur.nav = true
            w.loadHTMLString("<!doctype html><p>next page</p>", baseURL: URL(string: "https://spike14e.example/next")) // not /done, or this hook would catch its own load
            return
        }
        decisionHandler(.allow)
    }
    // Only the navigation load() started counts: a cancelled "next page" load also ends with didFail.
    var want: WKNavigation?
    func webView(_ w: WKWebView, didFinish n: WKNavigation!) { if n === want { loaded = true } }
    func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) { if n === want { loaded = true } }
    func webView(_ w: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) { if n === want { loaded = true } }

    func load(_ html: String) {
        loaded = false
        want = web.loadHTMLString(html, baseURL: URL(string: "https://spike14e.example/login"))
        spin(15) { loaded }
        spin(0.1)
    }
    func key(_ ch: String, _ code: UInt16) {
        for t in [NSEvent.EventType.keyDown, .keyUp] {
            let e = NSEvent.keyEvent(with: t, location: .zero, modifierFlags: [], timestamp: now(), windowNumber: win.windowNumber, context: nil, characters: ch, charactersIgnoringModifiers: ch, isARepeat: false, keyCode: code)!
            NSApp.sendEvent(e)
        }
    }
    func type(_ s: String) {
        for c in s { key(String(c), KEYS.first { $0.0 == c }!.1); spin(0.004) }
    }
    func mouse(_ t: NSEvent.EventType, _ p: NSPoint) {
        evNo += 1
        let e = NSEvent.mouseEvent(with: t, location: p, modifierFlags: [], timestamp: now(), windowNumber: win.windowNumber, context: nil, eventNumber: evNo, clickCount: 1, pressure: t == .leftMouseDown ? 1 : 0)!
        NSApp.sendEvent(e) // the monitor runs here; the inactive window then drops it
        if t == .leftMouseDown { web.mouseDown(with: e) } else { web.mouseUp(with: e) }
    }
    func click(_ sel: String) {
        let j = J(eval("__iron.rectOf('\(sel)')"))
        let rx = Double(web.bounds.width) / (j["vw"] as! Double), ry = Double(web.bounds.height) / (j["vh"] as! Double)
        let x = ((j["x"] as! Double) + (j["w"] as! Double) / 2) * rx, y = ((j["y"] as! Double) + (j["h"] as! Double) / 2) * ry
        let p = web.convert(NSPoint(x: x, y: y), to: nil) // WKWebView is flipped: view y down = CSS y down
        mouse(.leftMouseDown, p); spin(0.03); mouse(.leftMouseUp, p)
    }
}

// ---------- pages ----------
let FORM = "<form id=f action='/done' method=post><input id=user name=user type=text autocomplete=username><input id=pass name=pass type=password autocomplete=current-password><button id=go type=submit>Sign in</button></form>"
func page(_ script: String) -> String {
    "<!doctype html><meta name=viewport content='width=device-width'><style>input,button{display:block;margin:20px;width:300px;height:32px}</style>\(FORM)<script>const $=i=>document.getElementById(i);const wipe=()=>{$('user').value='';$('pass').value=''};const next=()=>{location.href='/done'};\(script)</script>"
}
struct Sc { let name: String; let how: String; let html: String }
let cases: [Sc] = [
    Sc(name: "n1 plain form, Enter", how: "enter", html: page("")),
    Sc(name: "n2 plain form, click Sign in", how: "click", html: page("")),
    Sc(name: "n3 submit handler clears and navigates, Enter", how: "enter", html: page("$('f').addEventListener('submit',e=>{e.preventDefault();wipe();next()})")),
    Sc(name: "n4 submit handler clears and navigates, click", how: "click", html: page("$('f').addEventListener('submit',e=>{e.preventDefault();wipe();next()})")),
    Sc(name: "n5 page's window capture keydown clears and navigates, Enter", how: "enter", html: page("addEventListener('keydown',e=>{if(e.key==='Enter'){e.preventDefault();wipe();next()}},true)")),
    Sc(name: "n6 button mousedown clears and navigates, click", how: "click", html: page("$('go').addEventListener('mousedown',e=>{e.preventDefault();wipe();next()})")),
    Sc(name: "n7 button click handler clears and navigates, click", how: "click", html: page("$('go').addEventListener('click',e=>{e.preventDefault();wipe();next()})")),
    Sc(name: "n8 keydown on the field replaces it with an empty one and navigates, Enter", how: "enter", html: page("$('pass').addEventListener('keydown',e=>{if(e.key==='Enter'){e.preventDefault();const o=$('pass'),c=o.cloneNode();c.value='';o.replaceWith(c);$('user').value='';next()}})")),
]

setbuf(stdout, nil)
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
app.finishLaunching()
let sp = Spike()
sp.setup()
let startFrontApp = NSWorkspace.shared.frontmostApplication?.localizedName ?? "none"
var counts = ["inline": 0, "after": 0, "listener": 0], setupFails = 0
func verdict(_ s: Snap?, _ u: String, _ p: String) -> (Bool, String) {
    guard let s = s else { return (false, "no snapshot") }
    if s.u == u && s.p == p { return (true, "read") }
    let what = s.p == nil ? "no password field (\(s.path))" : s.p == "" ? "password empty" : "other values (u sha256:\(h(s.u ?? "")) p sha256:\(h(s.p!)))"
    return (false, "LOST, \(what)")
}
for sc in cases {
    sp.load(sc.html)
    let u = randomText(10), p = randomText(16)
    _ = sp.eval("$('user').focus()", page: true); sp.type(u)
    _ = sp.eval("$('pass').focus()", page: true); sp.type(p)
    sp.spin(0.05)
    let typed = J(sp.eval("__iron.snap()"))
    guard typed["u"] as? String == u, typed["p"] as? String == p else {
        let tu = typed["u"] as? String ?? "", tp = typed["p"] as? String ?? ""
        setupFails += 1; sp.say("FAIL \(sc.name): typing did not land (setup; got \(tu.count) of \(u.count) and \(tp.count) of \(p.count) chars, prefix ok \(u.hasPrefix(tu) || tu.hasPrefix(u)) \(p.hasPrefix(tp)))"); continue
    }
    sp.cur = Case()
    if sc.how == "enter" { sp.key("\r", 36) } else { sp.click("#go") }
    sp.spin(1.5) { sp.cur.nav && sp.cur.inline != nil && sp.cur.after != nil && sp.cur.listener != nil }
    sp.spin(0.2)
    var parts: [String] = []
    for (k, s) in [("inline", sp.cur.inline), ("after", sp.cur.after), ("listener", sp.cur.listener)] {
        let (ok, t) = verdict(s, u, p)
        if ok { counts[k]! += 1 }
        parts.append("\(k) \(t)")
    }
    sp.say("case \(sc.name) [typed u sha256:\(h(u)) p sha256:\(h(p))]: " + parts.joined(separator: "; ") + "; navigated \(sp.cur.nav ? "yes" : "NO")")
}

// Synthetic submit with no native event: the page fires an untrusted Enter, clicks its own button and submits.
sp.load(page(""))
_ = sp.eval("$('user').focus()", page: true); sp.type(randomText(10))
_ = sp.eval("$('pass').focus()", page: true); sp.type(randomText(16))
sp.cur = Case()
_ = sp.eval("$('pass').dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));$('go').dispatchEvent(new MouseEvent('mousedown',{bubbles:true}));$('f').requestSubmit()", page: true)
sp.spin(1.0) { sp.cur.nav }
sp.spin(0.2)
let synthOK = sp.cur.inline == nil && sp.cur.after == nil && sp.cur.listener == nil && sp.cur.evals == 0

let n = cases.count
let inlineOK = counts["inline"] == n && setupFails == 0
sp.say("")
sp.say("\(inlineOK ? "PASS" : "FAIL") e inline: snapshot eval sent from the monitor before WebKit gets the Enter or mouse-down read the typed values on \(counts["inline"]!) of \(n) pages")
sp.say("     after: one main-queue hop after the event (names.rs timing, Enter or mouse-up): \(counts["after"]!) of \(n)")
sp.say("     listener: trusted capture listener in the private world, posted to native: \(counts["listener"]!) of \(n)")
sp.say("\(synthOK ? "PASS" : "FAIL") e synthetic: page-made Enter, mousedown and requestSubmit with no native event: \(synthOK ? "no snapshot in any timing" : "a snapshot was taken") (navigated \(sp.cur.nav ? "yes" : "no"))")
sp.say("\(sp.frontChanged ? "FAIL" : "PASS") e focus: this app never became frontmost (front app was \(startFrontApp); samples on another app, by the user: \(sp.frontMoves))")
let ok = inlineOK && synthOK && !sp.frontChanged
sp.say("e \(ok ? "PASS" : "FAIL")")
exit(ok ? 0 : 1)
