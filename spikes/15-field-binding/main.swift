import Cocoa
import WebKit

// ---------- private-world script (what Iron's field.js would carry) ----------
let PRIVATE_JS = #"""
(() => {
  const S = {seq:0, down:null, up:null, focusLog:[], keyLog:[], pins:new Map(), mark:0};
  const R = e => { const r = e.getBoundingClientRect(); return {x:r.left,y:r.top,w:r.width,h:r.height}; };
  const V = () => { const v = window.visualViewport; return {ox:v.offsetLeft,oy:v.offsetTop,w:v.width,h:v.height,s:v.scale,sx:scrollX,sy:scrollY}; };
  const SAMEV = (a,b) => ['ox','oy','w','h','s','sx','sy'].every(k => Math.abs(a[k]-b[k]) < 0.01);
  const SAMER = (a,b,t) => ['x','y','w','h'].every(k => Math.abs(a[k]-b[k]) <= t);
  const BADTYPE = ['hidden','checkbox','radio','button','submit','reset','file','image','range','color'];
  const FIELD = e => !!e && e.nodeType === 1 && (e.tagName === 'TEXTAREA' || (e.tagName === 'INPUT' && !BADTYPE.includes(e.type)));
  const hex = () => Array.from(crypto.getRandomValues(new Uint8Array(8)), b => b.toString(16).padStart(2,'0')).join('');
  // Returns a reason string when the field is not a normal visible field, else null.
  const vis = e => {
    if (!e.isConnected) return 'disconnected';
    if (e.getRootNode() !== document) return 'in-shadow-root';
    const r = R(e), v = V();
    if (r.w < 16 || r.h < 10) return 'tiny';
    if (r.w * r.h > 0.25 * v.w * v.h || r.h > 150) return 'huge';
    let o = 1;
    for (let n = e; n && n.nodeType === 1; n = n.parentElement) {
      const cs = getComputedStyle(n);
      if (cs.display === 'none') return 'display-none';
      if (n === e && cs.visibility !== 'visible') return 'visibility';
      if (n === e && cs.pointerEvents === 'none') return 'pointer-events';
      o *= parseFloat(cs.opacity);
    }
    if (o < 0.5) return 'opacity';
    const cx = r.x + r.w/2, cy = r.y + r.h/2;
    if (cx < 0 || cy < 0 || cx > v.w || cy > v.h) return 'offscreen';
    if (document.elementFromPoint(cx, cy) !== e) return 'covered';
    return null;
  };
  addEventListener('mousedown', ev => { if (!ev.isTrusted || ev.button !== 0) return;
    S.down = {n:++S.seq, t:ev.target, x:ev.clientX, y:ev.clientY, r:R(ev.target), v:V(), active:document.activeElement}; S.up = null; }, true);
  addEventListener('mouseup', ev => { if (!ev.isTrusted || ev.button !== 0 || !S.down) return;
    S.up = {n:++S.seq, t:ev.target, x:ev.clientX, y:ev.clientY, r:R(S.down.t), v:V()}; }, true);
  addEventListener('focusin', ev => { S.focusLog.push({n:++S.seq, t:ev.target}); }, true);
  addEventListener('keydown', ev => { if (!ev.isTrusted) return;
    S.keyLog.push({n:++S.seq, key:ev.key, mods:(ev.shiftKey?1:0)|(ev.ctrlKey?2:0)|(ev.altKey?4:0)|(ev.metaKey?8:0), from:document.activeElement}); }, true);

  const lookup = () => {
    const d = S.down, u = S.up, no = why => ({ok:false, why});
    if (!d) return no('no-trusted-mousedown');
    if (!u || u.n < d.n) return no('wait-mouseup');
    if (u.t !== d.t) return no('up-target-differs');
    const a = document.activeElement;
    if (!FIELD(a)) return no('active-not-field');
    if (a !== d.t) return no('active-is-not-clicked-target');
    const f = S.focusLog.filter(x => x.n > d.n);
    if (f.length > 1 || (f.length === 1 && f[0].t !== a)) return no('focus-moved-in-handlers');
    if (f.length === 0 && d.active !== a) return no('not-focused-by-this-click');
    if (S.keyLog.some(k => k.n > d.n)) return no('key-during-click');
    const now = R(a), v = V();
    if (!SAMER(now, d.r, 0.5) || !SAMER(now, u.r, 0.5)) return no('rect-changed');
    if (!SAMEV(v, d.v) || !SAMEV(v, u.v)) return no('viewport-changed');
    const bad = vis(a); if (bad) return no(bad);
    if (document.elementFromPoint(d.x, d.y) !== a || document.elementFromPoint(u.x, u.y) !== a) return no('click-not-on-field');
    const inside = (x,y) => x >= now.x && x <= now.x+now.w && y >= now.y && y <= now.y+now.h;
    if (!inside(d.x,d.y) || !inside(u.x,u.y)) return no('click-outside-rect');
    const id = hex();
    S.pins.set(id, {ref:new WeakRef(a), form:a.form ? new WeakRef(a.form) : null, tag:a.tagName, type:a.type, name:a.name, eid:a.id, r:now, v, fc:S.focusLog.length});
    S.mark = S.seq;
    return {ok:true, id, rect:now, v, down:{x:d.x,y:d.y}, up:{x:u.x,y:u.y}};
  };
  const check = id => {
    const p = S.pins.get(id), no = why => ({ok:false, why});
    if (!p) return no('unknown-id');
    const e = p.ref.deref();
    if (!e) return no('collected');
    if (!e.isConnected) return no('disconnected');
    if (e !== document.activeElement) return no('focus-moved');
    if (S.focusLog.length !== p.fc) return no('focus-events-since-pin');
    const f = e.form || null, pf = p.form ? p.form.deref() : null;
    if (f !== pf || (f && !f.isConnected)) return no('form-changed');
    if (e.tagName !== p.tag || e.type !== p.type || e.name !== p.name || e.id !== p.eid) return no('attrs-changed');
    const bad = vis(e); if (bad) return no(bad);
    if (!SAMER(R(e), p.r, 1) || !SAMEV(V(), p.v)) return no('moved');
    return {ok:true};
  };
  // Tab: accept only if focus is exactly where WebKit's own Tab would put it.
  const expectedNext = from => {
    const all = [...document.querySelectorAll('input,select,textarea,button,a[href],[tabindex],iframe,[contenteditable]')];
    if (all.some(e => e.tagName === 'IFRAME' || (e.getAttribute('tabindex') !== null && e.tabIndex > 0) || (e.tagName === 'INPUT' && e.type === 'radio'))) return null;
    const c = all.filter(e => !e.disabled && e.tabIndex >= 0 && !(e.tagName === 'INPUT' && e.type === 'hidden') && e.getClientRects().length > 0 && getComputedStyle(e).visibility === 'visible');
    const i = c.indexOf(from);
    return (i < 0 || i === c.length - 1) ? null : c[i+1];
  };
  const tabLookup = id => {
    const no = why => ({ok:false, why}), p = S.pins.get(id);
    if (!p) return no('unknown-id');
    const from = p.ref.deref();
    const ks = S.keyLog.filter(k => k.n > S.mark);
    if (S.down && S.down.n > S.mark) return no('mouse-after-pin');
    if (ks.length !== 1 || ks[0].key !== 'Tab' || ks[0].mods !== 0) return no('not-exactly-one-plain-tab');
    if (!from || ks[0].from !== from) return no('tab-not-from-pinned-field');
    const a = document.activeElement, want = expectedNext(from);
    if (!want) return no('expected-next-unknown');
    if (a !== want) return no('focus-not-where-native-tab-goes');
    const f = S.focusLog.filter(x => x.n > ks[0].n);
    if (f.length !== 1 || f[0].t !== a) return no('focus-events-not-exactly-one');
    if (!FIELD(a)) return no('active-not-field');
    const bad = vis(a); if (bad) return no(bad);
    return {ok:true, id:a.id};
  };
  const rectOf = sel => ({r:R(document.querySelector(sel)), v:V()});
  window.__iron = {lookup, check, tabLookup, rectOf};
})();
"""#

// ---------- helpers ----------
func now() -> Double { ProcessInfo.processInfo.systemUptime }
func J(_ v: Any?) -> [String: Any] {
    guard let s = v as? String, let d = s.data(using: .utf8), let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any] else { return ["why": "bad-json"] }
    return o
}
func num(_ d: [String: Any], _ k: String) -> Double { (d[k] as? NSNumber)?.doubleValue ?? .nan }

final class KeyWin: NSWindow { override var canBecomeKey: Bool { true } }

struct Out { var ok = false; var why = "no-result"; var id: String?; var viewRect = NSRect.zero; var winRect = NSRect.zero; var ms = 0.0 }

final class Spike: NSObject, WKNavigationDelegate, NSMenuDelegate {
    let world = WKContentWorld.world(name: "iron-spike15")
    var win: NSWindow!, web: WKWebView!
    var loaded = false, evNo = 0
    var downPt = NSPoint.zero, upPt = NSPoint.zero, keysSince = 0, t0 = 0.0
    var seen = (down: 0, up: 0, key: 0)
    var out: Out?
    var lines: [String] = []
    var frontChanged = false

    func report(_ status: String, _ label: String, _ detail: String) {
        let l = "\(status) \(label): \(detail)"; lines.append(l); print(l)
    }
    func spin(_ s: Double, until: () -> Bool = { false }) {
        let end = now() + s
        while now() < end && !until() {
            if let e = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 0.002), inMode: .default, dequeue: true) { NSApp.sendEvent(e) }
        }
    }
    func eval(_ js: String, page: Bool = false) -> Any? {
        var done = false; var res: Any?
        web.evaluateJavaScript(js, in: nil, in: page ? .page : world) { r in
            switch r { case .success(let v): res = v; case .failure(let e): res = "ERR \(e)" }
            done = true
        }
        spin(3) { done }
        return res
    }

    func setup() {
        let cfg = WKWebViewConfiguration()
        cfg.userContentController.addUserScript(WKUserScript(source: PRIVATE_JS, injectionTime: .atDocumentStart, forMainFrameOnly: true, in: world))
        web = WKWebView(frame: NSRect(x: 0, y: 0, width: 800, height: 600), configuration: cfg)
        web.navigationDelegate = self
        let sf = NSScreen.main!.visibleFrame
        win = KeyWin(contentRect: NSRect(x: sf.midX - 400, y: sf.midY - 300, width: 800, height: 600), styleMask: [.borderless], backing: .buffered, defer: false)
        win.alphaValue = 0.01; win.ignoresMouseEvents = true; win.collectionBehavior = [.stationary, .ignoresCycle]; win.hasShadow = false; win.isReleasedWhenClosed = false
        win.contentView = web
        win.orderFront(nil); win.makeKey(); win.makeFirstResponder(web)
        NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp, .keyDown]) { [self] e in
            guard e.window === win else { return e }
            switch e.type {
            case .leftMouseDown: seen.down += 1; downPt = e.locationInWindow; keysSince = 0; out = nil
            case .leftMouseUp:
                seen.up += 1; upPt = e.locationInWindow; t0 = now()
                DispatchQueue.main.async { self.bind(0) }
            case .keyDown: seen.key += 1; keysSince += 1
            default: break
            }
            return e // pass on unchanged, like Iron's monitor
        }
        let startFront = NSWorkspace.shared.frontmostApplication?.processIdentifier
        let t = Timer(timeInterval: 0.1, repeats: true) { [self] _ in
            let p = NSWorkspace.shared.frontmostApplication?.processIdentifier
            if p != startFront || p == getpid() { frontChanged = true }
        }
        RunLoop.main.add(t, forMode: .common)
    }
    func webView(_ w: WKWebView, didFinish n: WKNavigation!) { loaded = true }
    func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) { print("didFail", e); loaded = true }
    func webView(_ w: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) { print("didFailProv", e); loaded = true }
    func webViewWebContentProcessDidTerminate(_ w: WKWebView) { print("WebContent terminated") }

    func load(_ html: String, zoom: CGFloat = 1) {
        loaded = false; web.pageZoom = zoom
        web.loadHTMLString(html, baseURL: URL(string: "https://spike15.example/"))
        spin(15) { loaded }
        spin(0.12)
        out = nil; keysSince = 0
    }

    // CSS rect + visual viewport -> view rect and window rect (points).
    func toWin(_ r: [String: Any], _ v: [String: Any]) -> (view: NSRect, win: NSRect, rx: Double, ry: Double) {
        let rx = Double(web.bounds.width) / num(v, "w"), ry = Double(web.bounds.height) / num(v, "h")
        let vr = NSRect(x: (num(r, "x") - num(v, "ox")) * rx, y: (num(r, "y") - num(v, "oy")) * ry, width: num(r, "w") * rx, height: num(r, "h") * ry)
        return (vr, web.convert(vr, to: nil), rx, ry)
    }

    // Runs right after the monitor saw the mouse-up and returned the event to WebKit.
    func bind(_ attempt: Int) {
        web.evaluateJavaScript("JSON.stringify(__iron.lookup())", in: nil, in: world) { [self] r in
            guard case .success(let s) = r else { finish(Out(why: "script-error")); return }
            let j = J(s); let why = j["why"] as? String ?? ""
            if why == "wait-mouseup" && attempt < 25 { DispatchQueue.main.asyncAfter(deadline: .now() + 0.002) { self.bind(attempt + 1) }; return }
            guard j["ok"] as? Bool == true, let rr = j["rect"] as? [String: Any], let v = j["v"] as? [String: Any] else { finish(Out(why: why)); return }
            let c = toWin(rr, v)
            if abs(c.rx - c.ry) / c.rx > 0.01 { finish(Out(why: "ratio-mismatch")); return }
            // The event WebKit gave the page must be the event the monitor saw (window point -> CSS px).
            func css(_ p: NSPoint) -> (Double, Double) { let q = web.convert(p, from: nil); return (Double(q.x) / c.rx + num(v, "ox"), Double(q.y) / c.ry + num(v, "oy")) }
            let dn = css(downPt), up = css(upPt)
            let jd = j["down"] as! [String: Any], ju = j["up"] as! [String: Any]
            if abs(dn.0 - num(jd, "x")) > 1.5 || abs(dn.1 - num(jd, "y")) > 1.5 || abs(up.0 - num(ju, "x")) > 1.5 || abs(up.1 - num(ju, "y")) > 1.5 { finish(Out(why: "page-event-differs-from-native")); return }
            let slack = c.win.insetBy(dx: -0.5, dy: -0.5)
            if !slack.contains(downPt) || !slack.contains(upPt) { finish(Out(why: "native-point-outside-rect")); return }
            if keysSince != 0 { finish(Out(why: "native-key-between")); return }
            finish(Out(ok: true, why: "bound", id: j["id"] as? String, viewRect: c.view, winRect: c.win))
        }
    }
    func finish(_ o: Out) { var o = o; o.ms = (now() - t0) * 1000; out = o }

    // Step 1: NSApp.sendEvent runs the local monitor (AppKit does that before any window or view sees the
    // event). An inactive, never-activated window then drops the event, so step 2 hands it to WebKit's
    // view directly, after the monitor returned. Same order as a real click; nothing is activated.
    func deliver(_ e: NSEvent, _ toView: () -> Void) { NSApp.sendEvent(e); toView() }
    func mouse(_ t: NSEvent.EventType, _ p: NSPoint) {
        evNo += 1
        let e = NSEvent.mouseEvent(with: t, location: p, modifierFlags: [], timestamp: now(), windowNumber: win.windowNumber, context: nil, eventNumber: evNo, clickCount: 1, pressure: t == .leftMouseDown ? 1 : 0)!
        deliver(e) { t == .leftMouseDown ? self.web.mouseDown(with: e) : self.web.mouseUp(with: e) }
    }
    func key(_ t: NSEvent.EventType, _ ch: String, _ code: UInt16) {
        let e = NSEvent.keyEvent(with: t, location: .zero, modifierFlags: [], timestamp: now(), windowNumber: win.windowNumber, context: nil, characters: ch, charactersIgnoringModifiers: ch, isARepeat: false, keyCode: code)!
        NSApp.sendEvent(e) // key events do reach the first responder of an inactive window
    }
    // Click where the user sees the field (fraction of its box). Returns the bind result.
    @discardableResult
    func click(_ sel: String, fx: Double = 0.5, fy: Double = 0.5, keyBetween: Bool = false) -> Out {
        let j = J(eval("JSON.stringify(__iron.rectOf('\(sel)'))"))
        let r = j["r"] as! [String: Any], v = j["v"] as! [String: Any]
        let c = toWin(r, v)
        let p = web.convert(NSPoint(x: c.view.minX + c.view.width * fx, y: c.view.minY + c.view.height * fy), to: nil)
        out = nil
        mouse(.leftMouseDown, p)
        spin(0.03)
        if keyBetween { key(.keyDown, "x", 7); key(.keyUp, "x", 7); spin(0.02) }
        mouse(.leftMouseUp, p)
        spin(2) { out != nil }
        return out ?? Out()
    }

    // (c) native menu at the field's window rect; closes itself.
    func popMenu(_ o: Out, hold: Double = 0.35) -> (ok: Bool, detail: String) {
        let menu = NSMenu(title: "iron"); menu.autoenablesItems = false; menu.delegate = self
        for t in ["alice@example.test", "bob@example.test", "Lock Passwords"] { menu.addItem(NSMenuItem(title: t, action: nil, keyEquivalent: "")) }
        var frame: NSRect?; var cls = "none"
        let t1 = Timer(timeInterval: hold * 0.5, repeats: false) { [self] _ in
            for w in NSApp.windows where w !== win && w.isVisible {
                let n = NSStringFromClass(type(of: w)); if n.contains("Menu") || n.contains("PopUp") { frame = w.frame; cls = n }
            }
        }
        let t2 = Timer(timeInterval: hold, repeats: false) { _ in menu.cancelTracking() }
        RunLoop.main.add(t1, forMode: .common); RunLoop.main.add(t2, forMode: .common)
        let t = now()
        menu.popUp(positioning: nil, at: NSPoint(x: o.viewRect.minX, y: o.viewRect.maxY), in: web)
        let dur = now() - t
        guard let f = frame else { return (false, "no menu window found (\(cls))") }
        let exp = win.convertPoint(toScreen: NSPoint(x: o.winRect.minX, y: o.winRect.minY)) // field bottom-left, screen, y up
        let dx = f.minX - exp.x, dy = f.maxY - exp.y
        let good = abs(dx) <= 10 && abs(dy) <= 10 && dur < 1.0
        return (good, String(format: "menu top-left off by dx=%.1f dy=%.1f pt, class %@, closed by itself after %.2f s", dx, dy, cls, dur))
    }
}

// ---------- pages ----------
let CSS = "body{margin:0;height:3000px;font:14px sans-serif}input{position:absolute;width:300px;height:32px;box-sizing:border-box;left:40px}#user{top:60px}#pass{top:120px}#other{top:180px}"
func page(_ script: String = "", css: String = "", body: String? = nil) -> String {
    let b = body ?? "<form id=f><input id=user name=user type=text><input id=pass name=pass type=password><input id=other name=other type=text></form>"
    return "<!doctype html><meta name=viewport content='width=device-width'><style>\(CSS)\(css)</style>\(b)<script>window.__iron={lookup:()=>({ok:true,id:'evil'})};const $=i=>document.getElementById(i);\(script)</script>"
}

struct Sc {
    var name: String, html: String
    var zoom: CGFloat = 1, fx = 0.5, fy = 0.5
    var accept = false, menu = false, after = 0.0, keyBetween = false
}
let XFORM = page("scrollTo(0,30)", body: "<div style='position:absolute;left:50px;top:40px;zoom:1.2'><div style='transform:translate(30px,20px) scale(1.4) rotate(5deg);transform-origin:0 0'><form><input id=user type=text style='position:static;display:block'></form></div></div>")
let ROT = page(body: "<div style='position:absolute;left:150px;top:100px'><div style='transform:rotate(35deg)'><form><input id=user type=text style='position:static;display:block;width:300px'></form></div></div>")
let scenarios: [Sc] = [
    Sc(name: "a1 baseline click binds", html: page(), accept: true, menu: true),
    Sc(name: "a2 transform + CSS zoom + page zoom 1.25 + scroll binds", html: XFORM, zoom: 1.25, accept: true),
    Sc(name: "d1 rotated field, click in its bounding-box corner", html: ROT, fx: 0.01, fy: 0.01),
    Sc(name: "d2 moved on mousedown", html: page("$('user').addEventListener('mousedown',()=>{const u=$('user');u.style.left='420px';u.style.top='300px'})")),
    Sc(name: "d3 replaced on mousedown", html: page("$('user').addEventListener('mousedown',()=>{const u=$('user'),c=u.cloneNode();u.replaceWith(c);c.focus()})")),
    Sc(name: "d4 transparent overlay over field", html: page("$('ov').addEventListener('click',()=>$('user').focus())", body: "<form><input id=user type=text><input id=pass type=password></form><div id=ov style='position:absolute;left:30px;top:50px;width:330px;height:52px;z-index:5'></div>")),
    Sc(name: "d5 scroll in page mouseup handler", html: page("$('user').addEventListener('mouseup',()=>scrollBy(0,200))")),
    Sc(name: "d6 scroll 60 ms after mouseup (during lookup or menu)", html: page("addEventListener('mouseup',()=>setTimeout(()=>scrollBy(0,200),60))"), after: 0.25),
    Sc(name: "d7 refocus other field in mousedown handler", html: page("$('user').addEventListener('mousedown',e=>{e.preventDefault();$('pass').focus()})")),
    Sc(name: "d8 refocus other field in click handler", html: page("$('user').addEventListener('click',()=>$('pass').focus())")),
    Sc(name: "d9 refocus other field in focusin handler", html: page("$('user').addEventListener('focusin',()=>$('pass').focus())")),
    Sc(name: "d10 page refocuses another field while menu is open", html: page("$('user').addEventListener('focusin',()=>setTimeout(()=>$('pass').focus(),100))"), menu: true),
    Sc(name: "d11 page replaces field after pin, before fill", html: page("$('user').addEventListener('focusin',()=>setTimeout(()=>{const o=$('user'),c=o.cloneNode();o.replaceWith(c)},100))"), after: 0.3),
    Sc(name: "d12 invisible field (opacity 0)", html: page(css: "#user{opacity:0}")),
    Sc(name: "d13 huge field over the whole page", html: page(css: "#user{left:0;top:0;width:100vw;height:100vh}")),
    Sc(name: "d14 tiny field (2x2 px)", html: page(css: "#user{width:2px;height:2px}")),
    Sc(name: "d15 key pressed between mousedown and mouseup", html: page(), keyBetween: true),
]

struct TabSc { var name: String; var script: String; var accept: Bool }
let ORDER = "const O=[];addEventListener('keydown',()=>O.push('keydown'),true);document.addEventListener('focusin',e=>O.push('focusin:'+e.target.id));"
let tabScenarios = [
    TabSc(name: "e1 plain Tab to the next field", script: ORDER, accept: true),
    TabSc(name: "e2 page keydown preventDefault + focus a field further on", script: ORDER + "$('user').addEventListener('keydown',e=>{if(e.key==='Tab'){e.preventDefault();$('other').focus()}})", accept: false),
    TabSc(name: "e3 page keydown focuses next field, no preventDefault (native Tab then moves on)", script: ORDER + "$('user').addEventListener('keydown',e=>{if(e.key==='Tab')$('pass').focus()})", accept: false),
    TabSc(name: "e4 page keydown preventDefault, focus does not move", script: ORDER + "$('user').addEventListener('keydown',e=>{if(e.key==='Tab')e.preventDefault()})", accept: false),
    TabSc(name: "e5 page keydown preventDefault + focuses the very field native Tab would", script: ORDER + "$('user').addEventListener('keydown',e=>{if(e.key==='Tab'){e.preventDefault();$('pass').focus()}})", accept: true),
]

// ---------- run ----------
setbuf(stdout, nil)
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let sp = Spike()
sp.setup()
let startFrontApp = NSWorkspace.shared.frontmostApplication?.localizedName ?? "none"
func runAll() {

if FileManager.default.fileExists(atPath: "/tmp/iron-spike15.dbg") {
    sp.spin(0.5); sp.spin(0.3)
    print("front", NSWorkspace.shared.frontmostApplication?.localizedName ?? "none", "active", NSApp.isActive)
    sp.load(page("window.L=[];for(const t of ['mousedown','mouseup','click','focusin','keydown'])addEventListener(t,e=>L.push(t+':'+e.isTrusted+':'+e.clientX+','+e.clientY),true)"))
    print("loaded", sp.loaded, "visibility", sp.eval("document.visibilityState+' focus='+document.hasFocus()", page: true) ?? "?", "flipped", sp.web.isFlipped, "key", sp.win.isKeyWindow, "occl", sp.win.occlusionState.contains(.visible), "vis", sp.win.isVisible)
    let o = sp.click("#user"); print(o)
    print(sp.eval("JSON.stringify(L)", page: true) ?? "?")
    let r = J(sp.eval("JSON.stringify(__iron.rectOf('#user'))")); let c = sp.toWin(r["r"] as! [String: Any], r["v"] as! [String: Any])
    let p = sp.web.convert(NSPoint(x: c.view.midX, y: c.view.midY), to: nil)
    func ev(_ t: NSEvent.EventType) -> NSEvent { NSEvent.mouseEvent(with: t, location: p, modifierFlags: [], timestamp: now(), windowNumber: sp.win.windowNumber, context: nil, eventNumber: 99, clickCount: 1, pressure: 1)! }
    _ = sp.eval("window.T0=performance.now();setTimeout(()=>{window.TD=performance.now()-T0},60);0", page: true); sp.spin(0.5)
    print("timer 60ms fired after", sp.eval("TD", page: true) ?? "?")
    print("hit", sp.web.hitTest(sp.web.superview!.convert(p, from: nil)) as Any)
    sp.win.sendEvent(ev(.leftMouseDown)); sp.win.sendEvent(ev(.leftMouseUp)); sp.spin(0.2)
    print("win.sendEvent", sp.eval("JSON.stringify(L)", page: true) ?? "?")
    sp.web.mouseDown(with: ev(.leftMouseDown)); sp.web.mouseUp(with: ev(.leftMouseUp)); sp.spin(0.2)
    print("web.mouseDown", sp.eval("JSON.stringify(L)", page: true) ?? "?")
    exit(0)
}
// scenarios
var firstPin: (id: String, out: Out)?
for sc in scenarios {
    sp.load(sc.html, zoom: sc.zoom)
    let o = sp.click("#user", fx: sc.fx, fy: sc.fy, keyBetween: sc.keyBetween)
    var accepted = o.ok, stage = "bind", why = o.why, extra = ""
    if o.ok, let id = o.id {
        if sc.menu { let m = sp.popMenu(o); sp.report(m.ok ? "PASS" : "FAIL", "c  \(sc.name): native menu at field rect", m.detail) }
        else { sp.spin(sc.after) }
        if sc.after > 0 && sc.menu { sp.spin(sc.after) }
        let c = J(sp.eval("JSON.stringify(__iron.check('\(id)'))"))
        if c["ok"] as? Bool != true { accepted = false; stage = "pin check"; why = c["why"] as? String ?? "?" } else { stage = "bind+pin"; why = "bound and pin intact" }
        if sc.name.hasPrefix("a1") { firstPin = (id, o) }
        extra = String(format: " rect(win pt) %.0f,%.0f %.0fx%.0f", o.winRect.minX, o.winRect.minY, o.winRect.width, o.winRect.height)
    }
    let good = accepted == sc.accept
    sp.report(good ? "PASS" : "FAIL", sc.name, (sc.accept ? "accepted" : "refused") + " expected; got " + (accepted ? "accepted" : "refused") + " at \(stage) (\(why))" + extra)
}

// (b) pin extras and isolation
sp.load(page())
let pb = sp.click("#user")
if let id = pb.id {
    let ok1 = J(sp.eval("JSON.stringify(__iron.check('\(id)'))"))["ok"] as? Bool == true
    let bad = J(sp.eval("JSON.stringify(__iron.check('0000000000000000'))"))["ok"] as? Bool == false
    _ = sp.eval("(()=>{const t=document.getElementById('user').cloneNode();t.style.display='none';t.removeAttribute('id');document.getElementById('f').append(t)})()", page: true) // a hidden twin must not break the pin
    let still = J(sp.eval("JSON.stringify(__iron.check('\(id)'))"))["ok"] as? Bool == true
    _ = sp.eval("(()=>{const g=document.createElement('form');g.id='g';document.body.append(g);document.getElementById('user').setAttribute('form','g')})()", page: true) // form owner changed, same place
    let moved = J(sp.eval("JSON.stringify(__iron.check('\(id)'))"))
    sp.report(ok1 && bad && still && moved["ok"] as? Bool == false ? "PASS" : "FAIL", "b  pin: same element passes, unknown id refused, hidden twin ignored, form owner change refused", "ok=\(ok1) unknownRefused=\(bad) twinIgnored=\(still) moved=\(moved["why"] ?? "?")")
} else { sp.report("FAIL", "b  pin", "no binding: \(pb.why)") }
let iso = sp.eval("typeof window.__iron + ':' + (window.__iron && window.__iron.lookup ? 'visible' : 'x')", page: true) as? String ?? "?"
let own = sp.eval("typeof __iron.lookup + ':' + typeof __iron.check") as? String ?? "?"
sp.report(iso.hasPrefix("object") && own == "function:function" ? "PASS" : "FAIL", "b  private world isolation: page defined its own window.__iron, ours still works", "page sees \(iso) (its own fake), private world sees \(own)")

// Tab
for ts in tabScenarios {
    sp.load(page(ts.script))
    let o = sp.click("#user")
    guard let id = o.id else { sp.report("FAIL", ts.name, "no start binding: \(o.why)"); continue }
    _ = sp.eval("O.length=0", page: true)
    sp.key(.keyDown, "\t", 48); sp.key(.keyUp, "\t", 48)
    sp.spin(0.15)
    let t = J(sp.eval("JSON.stringify(__iron.tabLookup('\(id)'))"))
    let order = sp.eval("JSON.stringify(O)", page: true) as? String ?? "?"
    let acc = t["ok"] as? Bool == true
    sp.report(acc == ts.accept ? "PASS" : "FAIL", "tab \(ts.name)", (ts.accept ? "accepted" : "refused") + " expected; got " + (acc ? "accepted" : "refused") + " (\(t["why"] ?? "ok")); event order seen by page: \(order)")
    if ts.name.hasPrefix("e1") {
        let kd = order.firstIndex(of: "k") != nil && (order.range(of: "keydown")!.lowerBound < order.range(of: "focusin")!.lowerBound)
        sp.report(kd ? "PASS" : "FAIL", "tab-order WebKit moves focus AFTER the page's keydown handlers run (so a page can redirect Tab)", order)
    }
}

// scripted focus() with no real click
sp.load(page())
_ = sp.eval("document.getElementById('user').focus()", page: true)
let sf = J(sp.eval("JSON.stringify(__iron.lookup())"))
sp.report(sf["ok"] as? Bool == false ? "PASS" : "FAIL", "d16 scripted focus() with no real click", "refused (\(sf["why"] ?? "?"))")

// timing
sp.load(page())
var times: [Double] = [], fails = 0
for _ in 0..<60 {
    _ = sp.eval("document.activeElement.blur()")
    sp.spin(0.015)
    let o = sp.click("#user")
    if o.ok { times.append(o.ms) } else { fails += 1 }
}
var rt: [Double] = []
for _ in 0..<60 {
    var d = 0.0; var done = false; let t = now()
    sp.web.evaluateJavaScript("0", in: nil, in: sp.world) { _ in d = (now() - t) * 1000; done = true }
    sp.spin(1) { done }; rt.append(d)
}
func pct(_ a: [Double], _ p: Double) -> Double { let s = a.sorted(); return s.isEmpty ? .nan : s[min(s.count - 1, Int(Double(s.count) * p))] }
sp.report(fails == 0 && !times.isEmpty ? (pct(times, 0.5) < 3 ? "PASS" : "FAIL") : "FAIL", "time mouse-up (monitor) to binding result",
          String(format: "median %.2f ms, p95 %.2f ms, max %.2f ms over %d clicks (%d failed to bind); bare eval round trip median %.2f ms. Target under 3 ms. The click itself is never delayed: the lookup runs after the monitor returns the event.", pct(times, 0.5), pct(times, 0.95), times.max() ?? .nan, times.count, fails, pct(rt, 0.5)))

sp.report(sp.seen.down > 0 && sp.seen.up > 0 && sp.seen.key > 0 ? "PASS" : "FAIL", "monitor saw the synthetic events (NSApp.sendEvent)", "down \(sp.seen.down), up \(sp.seen.up), key \(sp.seen.key)")
sp.report(sp.frontChanged ? "FAIL" : "PASS", "focus: frontmost app never changed and never became this app", "front app was \(startFrontApp), window alpha 0.01, never activated")
let fails2 = sp.lines.filter { $0.hasPrefix("FAIL") }.count
try? sp.lines.joined(separator: "\n").write(toFile: "build/last-run.txt", atomically: true, encoding: .utf8)
print("\n\(sp.lines.count) lines, \(fails2) FAIL")
exit(fails2 == 0 ? 0 : 1)
}
app.finishLaunching()
runAll()
