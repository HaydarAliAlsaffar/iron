import Cocoa
import WebKit

let BASE = "http://127.0.0.1:8716"
setbuf(stdout, nil)
let app = NSApplication.shared
app.setActivationPolicy(.accessory)

func now() -> Double { CFAbsoluteTimeGetCurrent() }
func spin(_ s: Double, until: () -> Bool = { false }) { let end = now() + s; while now() < end && !until() { RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.01)) } }
var fails = 0
func report(_ ok: Bool, _ name: String, _ detail: String = "") { if !ok { fails += 1 }; print("\(ok ? "PASS" : "FAIL") \(name)\(detail.isEmpty ? "" : " (\(detail))")") }

func hits() -> [String: Int] {
    var out: [String: Int] = [:]
    let sem = DispatchSemaphore(value: 0)
    URLSession.shared.dataTask(with: URL(string: BASE + "/__hits")!) { d, _, _ in
        if let d, let j = try? JSONSerialization.jsonObject(with: d) as? [String: Int] { out = j }; sem.signal() }.resume()
    while sem.wait(timeout: .now()) == .timedOut { spin(0.01) }
    return out
}
func delta(_ a: [String: Int], _ b: [String: Int]) -> [String: Int] { var d: [String: Int] = [:]; for (k, v) in b where v != a[k, default: 0] { d[k] = v - a[k, default: 0] }; return d }

final class Nav: NSObject, WKNavigationDelegate {
    var commits = 0, finishes = 0, fails = 0
    func webView(_ w: WKWebView, didCommit n: WKNavigation!) { commits += 1 }
    func webView(_ w: WKWebView, didFinish n: WKNavigation!) { finishes += 1 }
    func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) { fails += 1 }
    func webView(_ w: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) { fails += 1 }
}

let win = NSWindow(contentRect: NSRect(x: -5000, y: -5000, width: 400, height: 300), styleMask: [.borderless], backing: .buffered, defer: false)
win.alphaValue = 0.01
func makeView(_ nav: Nav) -> WKWebView {
    let v = WKWebView(frame: NSRect(x: 0, y: 0, width: 400, height: 300), configuration: WKWebViewConfiguration())
    v.navigationDelegate = nav
    win.contentView?.addSubview(v)
    return v
}
func wait(_ nav: Nav, _ n: Int, _ s: Double = 8) -> Bool { spin(s) { nav.finishes >= n }; return nav.finishes >= n }
func js(_ v: WKWebView, _ s: String) -> Any? { var r: Any?; var done = false; v.evaluateJavaScript(s) { x, _ in r = x; done = true }; spin(5) { done }; return r }
func entries(_ v: WKWebView) -> [String] { (v.backForwardList.backList + [v.backForwardList.currentItem].compactMap { $0 } + v.backForwardList.forwardList).map { $0.url.absoluteString.replacingOccurrences(of: BASE, with: "") } }

win.orderFront(nil)
let h0 = hits()

// 1. Build a history in view 1: a, b, r1 (redirects to c), h, h#x, pushState /h2, h2#y.
let nav1 = Nav(); var v1: WKWebView? = makeView(nav1)
for p in ["/a", "/b", "/r1", "/h"] { let f = nav1.finishes; v1!.load(URLRequest(url: URL(string: BASE + p)!)); _ = wait(nav1, f + 1); spin(0.3) }
_ = js(v1!, "location.hash='#x'"); spin(0.3)
_ = js(v1!, "history.pushState({k:1},'','/h2')"); spin(0.3)
_ = js(v1!, "location.hash='#y'"); spin(0.3)
let original = entries(v1!)
print("history in view 1:", original, "title:", v1!.title ?? "")
report(original.count == 7 && original.contains("/c") && !original.contains("/r1"), "history built with a redirect, a hash entry and a pushState entry", "\(original.count) entries, redirect recorded as /c")

// 2. Save the state, close the view.
let t0 = now()
let state = v1!.interactionState
let saveMs = (now() - t0) * 1000
report(state != nil, "interactionState is available", String(format: "%.1f ms to read", saveMs))
let title1 = v1!.title ?? ""
if let s = state, let data = try? NSKeyedArchiver.archivedData(withRootObject: s, requiringSecureCoding: false) { print("info: state archives to \(data.count) bytes") }
v1!.removeFromSuperview(); v1 = nil
spin(0.5)

func wake(_ label: String, blankFirst: Bool) -> WKWebView? {
    let nav = Nav(); let v = makeView(nav)
    if blankFirst { v.load(URLRequest(url: URL(string: "about:blank")!)); _ = wait(nav, 1) }
    let before = hits(); let finishes0 = nav.finishes, commits0 = nav.commits
    let t = now()
    v.interactionState = state
    let ok = wait(nav, finishes0 + 1)
    let ms = (now() - t) * 1000
    let after = hits(); let d = delta(before, after)
    let ents = entries(v)
    print("\(label): entries \(ents)")
    report(ok, "\(label): the restored page finished loading", String(format: "%.0f ms", ms))
    report(d == ["/h2": 1], "\(label): one load, not two", "server saw \(d), commits \(nav.commits - commits0), finishes \(nav.finishes - finishes0)")
    let expect = blankFirst ? ["/h2#y"] : []
    _ = expect
    let same = blankFirst ? Array(ents.suffix(original.count)) : ents
    report(same == original, "\(label): same entries as before", "\(ents.count) entries; before \(original.count)")
    report(v.url?.absoluteString == BASE + "/h2#y", "\(label): current address", v.url?.absoluteString ?? "nil")
    report((v.title ?? "") == title1, "\(label): title", v.title ?? "nil")
    // Back, all the way, then Forward, all the way.
    var backs = 0, urls: [String] = []
    while v.canGoBack && backs < 12 {
        let f = nav.finishes; v.goBack(); spin(4) { nav.finishes > f || v.url?.absoluteString != nil && false }
        spin(0.4); backs += 1; urls.append((v.url?.absoluteString ?? "").replacingOccurrences(of: BASE, with: ""))
        if blankFirst && urls.count == original.count - 1 { break }
    }
    report(urls == Array(original.dropLast().reversed()), "\(label): Back walks every earlier entry", "\(urls)")
    var fwd: [String] = []
    while v.canGoForward && fwd.count < 12 {
        let f = nav.finishes; v.goForward(); spin(4) { nav.finishes > f }; spin(0.4)
        fwd.append((v.url?.absoluteString ?? "").replacingOccurrences(of: BASE, with: ""))
    }
    report(fwd.last == "/h2#y" && fwd.count >= original.count - 1, "\(label): Forward returns to the page", "\(fwd)")
    // Reload after wake.
    let b2 = hits(); let f2 = nav.finishes
    v.reload(); spin(6) { nav.finishes > f2 }
    let d2 = delta(b2, hits())
    report(d2 == ["/h2": 1] && v.url?.absoluteString == BASE + "/h2#y", "\(label): reload loads the page once", "server saw \(d2)")
    return v
}

let w1 = wake("A fresh view, no load", blankFirst: false)
w1?.removeFromSuperview()
spin(0.5)
let w2 = wake("B view that loaded about:blank first", blankFirst: true)
w2?.removeFromSuperview()

// 3. Restore into a view whose process is gone from memory: a cookie-less second restore (state reused).
let w3 = wake("C second restore from the same state", blankFirst: false)
_ = w3
print(fails == 0 ? "ALL PASS" : "\(fails) FAIL")
exit(fails == 0 ? 0 : 1)
