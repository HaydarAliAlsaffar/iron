// Iron's login field watch (Phase 6 step 1, mac/names.rs). Rules measured in spike 15.
// WebKit adds it at document start, main frame only, in Iron's private world (the page cannot see
// or change anything here), on https pages only, and only on pages that start loading while a
// helper is paired (mac/blocker.rs; the world alone costs about 0.7 MB per page, DECISIONS
// 27/11/26). At document start it makes only its state, twelve tiny passive capture listeners (they
// note trusted presses and releases, focus changes, key presses, paste, drop, IME commits, typed
// input and leaving the page) and the
// answer object. The rest (DOM getters, checks, pins, watch: `make`) is made the first time a
// trusted mouse press lands on an input, inside that press's first listener, or when Rust asks.
// On a press of a login-type field it picks that field's partner. It answers only when Rust asks,
// after a real click seen by Iron's event monitor:
// - lookup(): (single use: it ends the press record) the field this click focused, if it is a visible password field, the username field
//   right before one, or a lone username field (step 1b, widened 02/12/26: a field that reads as a
//   username, `userish`, and no rendered password field in its form), with its box; pins it under a
//   random id. Whether a menu shows is then up to the helper's saved logins for the site.
//   Step 4: or a verification code field (autocomplete one-time-code, or the heuristic in `otp`).
// - Step 2 (save, mac/save.rs): at a real Enter in a login-type field, or a real press on a submit
//   control, the typed username and password are posted once ("save"), before any page handler,
//   with where they came from: a value no trusted input left there is not Ali's (fix round 1).
// - final(id, long): the pin still holds (strict), nothing was typed, and this load may show a menu
//   for this field (once per field, 3 per load); marks it shown. long: the "Unlock Passwords" menu.
// - target(id): for fill.js, the pinned fields if the pin still holds ({code} for a code pin). holds(id): the same check,
//   answered as "ok" or "no" (the fill asks it before Touch ID and the helper). done(id): the fill
//   used the pin; it never holds again.
// Every fact that ends a click or a pin is a flag that, once set, stays set (no bounded logs). While
// a pin lives (from the click to the fill, at most 5 s before its menu and 60 s after, 180 s for
// "Unlock Passwords"), a watch
// re-checks it on every DOM change, scroll, resize and painted frame; one failed check ends the pin
// for good. With no live pin nothing watches.
// Every DOM read goes through this world's own prototypes: a page element named "activeElement"
// or "elements" cannot shadow them here.
(function () {
  // https pages only (the menu never serves another scheme); elsewhere nothing is set up.
  if (window.top !== window || location.protocol !== "https:") return;
  var S = { seq: 0, pd: null, pdn: 0, down: null, up: null, pins: new Map(), shown: new WeakSet(), menus: 0, watch: null, runs: 0, ms: 0, pms: 0 };
  var CAP = { capture: true, passive: true };
  // Step 2: each input's value right after its last typed input (kept here only, never posted; made
  // at the first one). A trusted input event alone is not enough: a page's execCommand("insertText")
  // makes one too. Only the first input after a trusted keydown, paste, drop or IME commit aimed at
  // that same element counts (armed), and it uses the arm up. WebKit makes a key's input before its
  // keyup, and a paste's, drop's or IME commit's in the same task, so keyup and the next task end
  // an unused arm (a page cannot slip its own insert in after an arrow key or Shift).
  // Fix round 3: the value right before the edit (trusted beforeinput) must be the last typed one, or
  // "" for a field with none, else the field is tainted (no typed value) until it is cleared and
  // typed again: a page's prefill plus Ali's keys is not his. The edit may add at most the typed
  // text, so a page's own beforeinput handler cannot slip text in either.
  var typed = null, armed = null, pre = null;
  var arm = function (ev) {
    if (!ev.isTrusted) return;
    var t = armed = ev.target;
    setTimeout(function () { if (armed === t) armed = null; }, 0);
  };
  // The rest of the script, made once (null until a press on an input or a question from Rust).
  var F = null;
  var boot = function () { return F || (F = make()); };
  var make = function () {
    var D = Document.prototype, N = Node.prototype, I = HTMLInputElement.prototype;
    var get = function (p, n) { return Object.getOwnPropertyDescriptor(p, n).get; };
    var activeOf = get(D, "activeElement"), fromPoint = D.elementFromPoint, connOf = get(N, "isConnected");
    var formOf = get(I, "form"), typeOf = get(I, "type"), elemsOf = get(HTMLFormElement.prototype, "elements");
    var qsa = D.querySelectorAll, rootOf = N.getRootNode, rectOf = Element.prototype.getBoundingClientRect;
    var parentOf = get(N, "parentElement"), typeOfNode = get(N, "nodeType"), tagOf = get(Element.prototype, "tagName"), nameOf = get(I, "name"), idOf = get(Element.prototype, "id");
    var attrOf = Element.prototype.getAttribute, checkVis = Element.prototype.checkVisibility;
    var active = function () { return activeOf.call(document); };
    var R = function (e) { var r = rectOf.call(e); return { x: r.left, y: r.top, w: r.width, h: r.height }; };
    // iw, ih: the layout viewport with its scroll bars (Rust's scale needs them: the visual
    // viewport leaves classic scroll bars out).
    var V = function () { var v = visualViewport; return { ox: v.offsetLeft, oy: v.offsetTop, w: v.width, h: v.height, s: v.scale, sx: scrollX, sy: scrollY, iw: innerWidth, ih: innerHeight }; };
    var sameV = function (a, b) { return ["ox", "oy", "w", "h", "s", "sx", "sy", "iw", "ih"].every(function (k) { return Math.abs(a[k] - b[k]) < 0.01; }); };
    var sameR = function (a, b, t) { return ["x", "y", "w", "h"].every(function (k) { return Math.abs(a[k] - b[k]) <= t; }); };
    var isInput = function (e) { return e instanceof HTMLInputElement; };
    var isPw = function (e) { return isInput(e) && typeOf.call(e) === "password"; };
    var isUser = function (e) { return isInput(e) && /^(text|email|tel)$/.test(typeOf.call(e)); };
    // Why the field is not a normal visible field, or null (spike 15 rule 6).
    var vis = function (e) {
      if (!connOf.call(e)) return "disconnected";
      if (rootOf.call(e) !== document) return "in-shadow-root";
      var r = R(e), v = V();
      if (r.w < 16 || r.h < 10) return "tiny";
      if (r.w * r.h > 0.25 * v.w * v.h || r.h > 150) return "huge";
      var o = 1;
      // nodeType through Node's own getter: a form with an input named "nodeType" would shadow it.
      for (var n = e; n && typeOfNode.call(n) === 1; n = parentOf.call(n)) {
        var cs = getComputedStyle(n);
        if (cs.display === "none") return "display-none";
        if (n === e && cs.visibility !== "visible") return "visibility";
        if (n === e && cs.pointerEvents === "none") return "pointer-events";
        o *= parseFloat(cs.opacity);
      }
      if (!(o >= 0.5)) return "opacity";
      var cx = r.x + r.w / 2, cy = r.y + r.h / 2;
      if (cx < 0 || cy < 0 || cx > v.w || cy > v.h) return "offscreen";
      if (fromPoint.call(document, cx, cy) !== e) return "covered";
      return null;
    };
    // The inputs of e's form, or the inputs with no form (as fill.js reads them).
    var siblings = function (e) { return inputsOf(formOf.call(e)); };
    var inputsOf = function (f) {
      return f ? Array.prototype.slice.call(elemsOf.call(f)) : Array.prototype.filter.call(qsa.call(document, "input"), function (x) { return !formOf.call(x); });
    };
    // A login autocomplete token (step 1b), read as an attribute (the IDL value drops tokens). Not
    // "email": newsletter, checkout and contact fields use it. Step 2's save of a lone username and
    // step 4's code test still use this strict one.
    var hint = function (e) { return /(^|\s)(username|webauthn)(\s|$)/i.test(String(attrOf.call(e, "autocomplete") || "")); };
    // The field menu's lone field (02/12/26, Ali: "show me the accounts like Brave"): a text, email or
    // tel field that reads as a username. The helper's saved logins for the site then decide (no
    // names, no menu), so a newsletter box on a site with no login shows nothing. Reads as a
    // username: autocomplete username or webauthn; or, unless the field or its form reads as a
    // newsletter, search, promo or invite box: autocomplete email, type email, or user, login,
    // sign-in, email, account, phone or identifier in its name, id, placeholder, aria-label or label.
    // The same block is in fill.js (names.rs's test checks they match).
    // userish:begin
    var userish = (function () {
      var I = HTMLInputElement.prototype, A = Element.prototype.getAttribute, g = function (p, n) { return Object.getOwnPropertyDescriptor(p, n).get; };
      var typ = g(I, "type"), frm = g(I, "form"), lbs = g(I, "labels"), txt = g(Node.prototype, "textContent"), len = g(NodeList.prototype, "length"), item = NodeList.prototype.item;
      var W = /user|login|log[-_ ]?in|sign[-_ ]?in|e-?mail|account|phone|mobile|identifier/i;
      var NOT = /(^|[^a-z])(newsletter|subscribe(?!r)|subscription|search|coupon|promo|voucher|gift|referral|invite|recipient|friend)/i;
      var at = function (e, k) { return String(A.call(e, k) || "").slice(0, 200); };
      return function (e) {
        if (!(e instanceof HTMLInputElement) || !/^(text|email|tel)$/.test(typ.call(e))) return false;
        var ac = at(e, "autocomplete");
        if (/(^|\s)(username|webauthn)(\s|$)/i.test(ac)) return true;
        var said = [at(e, "name"), at(e, "id"), at(e, "placeholder"), at(e, "aria-label")].join(" ");
        var ls = lbs.call(e), n = ls ? Math.min(len.call(ls), 3) : 0;
        for (var i = 0; i < n; i++) said += " " + String(txt.call(item.call(ls, i)) || "").slice(0, 200);
        var f = frm.call(e);
        var near = said + " " + at(e, "class") + (f ? " " + [at(f, "id"), at(f, "name"), at(f, "class"), at(f, "action").split("?")[0]].join(" ") : "");
        if (NOT.test(near)) return false;
        return /(^|\s)email(\s|$)/i.test(ac) || typ.call(e) === "email" || W.test(said);
      };
    })();
    // userish:end
    // Step 3: a password field whose autocomplete has new-password (Rust offers Apple's strong password there).
    // Also a sign-up page that marks its field current-password (ElevenLabs, 30/11/26): sign-up words in
    // the page path, the form action or the field's name, id or test id, or two password fields in one
    // form. A wrong guess only adds the strong password item to the menu.
    var SIGNUP = /sign[-_ ]?up|register|registration|create[-_ ]?account|new[-_ ]?account|join|enrol/i;
    var newpw = function (e) {
      if (!isPw(e)) return false;
      if (/(^|\s)new-password(\s|$)/i.test(String(attrOf.call(e, "autocomplete") || ""))) return true;
      var f = formOf.call(e);
      if (SIGNUP.test(location.pathname) || (f && SIGNUP.test(String(attrOf.call(f, "action") || "")))) return true;
      if (["name", "id", "data-testid"].some(function (k) { return SIGNUP.test(String(attrOf.call(e, k) || "")); })) return true;
      return !!f && siblings(e).filter(isPw).length >= 2;
    };
    // Step 4: a verification code field: a text, tel or number input whose autocomplete has
    // one-time-code, or (the common markup without it) inputmode=numeric, a maxlength of 4 to 8 and a
    // name or id with otp, totp or code in it (not a zip, postal, promo, coupon, country, area,
    // phone, PIN, card, security, gift, voucher, referral or dial code), and only if it is not a
    // login field (a username with a password partner, or a lone one). Rust lists Apple's codes there
    // only if its helper has some for this origin.
    var otp = function (e) {
      if (!isInput(e) || !/^(text|tel|number)$/.test(typeOf.call(e))) return false;
      if (/(^|\s)one-time-code(\s|$)/i.test(String(attrOf.call(e, "autocomplete") || ""))) return true;
      var ml = Number(attrOf.call(e, "maxlength")), w = String(nameOf.call(e)) + " " + String(idOf.call(e));
      if (!(String(attrOf.call(e, "inputmode") || "").toLowerCase() === "numeric" && ml >= 4 && ml <= 8 && /otp|code/i.test(w))) return false;
      if (/zip|post|promo|coupon|country|area|phone|pin|cvc|cvv|card|security|gift|voucher|referral|dial/i.test(w)) return false;
      return !(isUser(e) && partner(e, true) !== undefined);
    };
    // Loose: rendered at all (not display:none or visibility:hidden, here or above). Position,
    // cover, size, opacity and disabled do not matter. Unknown counts as rendered. This decides
    // "the form has a password field"; picking a partner keeps the strict test (vis).
    var rendered = function (e) { return typeof checkVis !== "function" || checkVis.call(e, { checkVisibilityCSS: true }); };
    // The clicked field's partner: a password field gets the visible username field right before it
    // (or null); a username field gets the next visible password field, and only if no other visible
    // username field comes between (so it is the one fill.js would pair). Step 1b: a username field
    // with no such password gets null (alone) if it reads as a username (`userish`) and its form has
    // no rendered password field at all (below the fold, covered or faint still counts); a pick then
    // fills it alone. undefined: does not count. `old`: the step 1b hint only (step 4's code test, so
    // a code field whose label says "phone" stays a code field).
    var partner = function (e, old) {
      var l = siblings(e), i = l.indexOf(e), j;
      if (i < 0) return undefined;
      if (isPw(e)) {
        for (j = i - 1; j >= 0; j--) if (isUser(l[j]) && !vis(l[j])) return l[j];
        return null;
      }
      for (j = i + 1; j < l.length; j++) {
        if (isUser(l[j]) && !vis(l[j])) break;
        if (isPw(l[j]) && !vis(l[j])) return l[j];
      }
      for (j = 0; j < l.length; j++) if (isPw(l[j]) && rendered(l[j])) return undefined;
      return (old ? hint(e) : userish(e)) ? null : undefined;
    };
    var info = function (e) { return { form: formOf.call(e), tag: tagOf.call(e), type: typeOf.call(e), name: nameOf.call(e), id: idOf.call(e), r: R(e) }; };
    var sameInfo = function (e, i) { return connOf.call(e) && formOf.call(e) === i.form && tagOf.call(e) === i.tag && typeOf.call(e) === i.type && nameOf.call(e) === i.name && idOf.call(e) === i.id && sameR(R(e), i.r, 0.5); };
    // A code field counts alone (no partner): code true, part null.
    var pick = function (t) { var part, code = otp(t); if (code) part = null; else if (isPw(t) || isUser(t)) part = partner(t); return { t: t, f: formOf.call(t), part: part, pi: part ? info(part) : null, code: code }; };
    var no = function (why) { return { ok: false, why: why }; };
    var hex = function () { return Array.prototype.map.call(crypto.getRandomValues(new Uint8Array(8)), function (b) { return (b < 16 ? "0" : "") + b.toString(16); }).join(""); };
    // Spike 15 rules 1 to 7 (rule 8, the native cross-check, is Rust's).
    var lookup = function () {
      var d = S.down, u = S.up;
      if (!d) return no("no-trusted-mousedown");
      if (d.bad) return no(d.bad);
      if (!u || u.n < d.n) return { ok: false, why: "wait-mouseup", n: d.n };
      if (u.t !== d.t) return no("up-target-differs");
      var a = active();
      if (!isPw(a) && !isUser(a) && !otp(a)) return no("active-not-field");
      if (a !== d.t) return no("active-is-not-clicked-target");
      if (d.fx || d.fo > 1) return no("focus-moved-in-handlers");
      if (d.fo === 0 && d.a !== a) return no("not-focused-by-this-click");
      if (d.k) return no("key-during-click");
      var now = R(a), v = V();
      if (!sameR(now, d.r, 0.5) || !sameR(now, u.r, 0.5)) return no("rect-changed");
      if (!sameV(v, d.v) || !sameV(v, u.v)) return no("viewport-changed");
      var bad = vis(a);
      if (bad) return no(bad);
      if (fromPoint.call(document, d.x, d.y) !== a || fromPoint.call(document, u.x, u.y) !== a) return no("click-not-on-field");
      var inside = function (x, y) { return x >= now.x && x <= now.x + now.w && y >= now.y && y <= now.y + now.h; };
      if (!inside(d.x, d.y) || !inside(u.x, u.y)) return no("click-outside-rect");
      // The partner chosen at the press, still the one fill.js would pair, unchanged and visible.
      var p = d.part;
      if (p === undefined) return no("not-a-login-field");
      // A code field that cannot show its menu (final would refuse) asks Apple for no list.
      if (d.code && S.shown.has(a)) return no("field-already-shown");
      if (d.code && S.menus >= 3) return no("menu-limit");
      if (formOf.call(a) !== d.f) return no("form-changed");
      if (d.code ? !otp(a) : otp(a) || partner(a) !== p || (p && (!sameInfo(p, d.pi) || vis(p)))) return no("partner-changed");
      if (S.pins.size >= 16) S.pins.clear(); // a cleared pin is unknown: it fails closed
      var id = hex(), form = formOf.call(a);
      // fa: any focus event since the pin, fx: one on another element, k: a key, dead: why it ended.
      S.pins.set(id, {
        id: id, shown: false,
        ref: new WeakRef(a), form: form ? new WeakRef(form) : null, tag: tagOf.call(a), type: typeOf.call(a), name: nameOf.call(a), eid: idOf.call(a), r: now, v: v,
        code: d.code, lone: !p && !isPw(a) && !d.code, part: p ? new WeakRef(p) : null, ptype: p ? typeOf.call(p) : "", pname: p ? nameOf.call(p) : "", pid: p ? idOf.call(p) : "", pr: p ? R(p) : null,
        fa: false, fx: false, k: false, dead: "", until: performance.now() + 5000,
      });
      watch(5000);
      return { ok: true, id: id, kind: d.code ? "code" : isPw(a) ? "password" : p ? "username" : "lone", np: newpw(a), rect: now, v: v, down: { x: d.x, y: d.y }, up: { x: u.x, y: u.y }, age: performance.now() - d.ts };
    };
    // Spike 15 rule 9, the pin check. shape: the field, its form, attributes, box and partner are
    // what was pinned. Strict (before the menu): also no focus event and no key since the pin. Loose
    // (right before the fill): focus events since the pin only on the pinned field itself (WebKit
    // sends blur and focus to it when the window loses and gets back the key status, as around a
    // Touch ID sheet); one on another element fails. A failed check ends the pin for good.
    // A pin whose menu is open tells Rust once, so the menu closes (the page cannot send this: it
    // has no way into this world).
    var die = function (p, why) {
      if (!p.dead) {
        p.dead = why;
        if (p.shown && why !== "used") try { webkit.messageHandlers.iron.postMessage(JSON.stringify({ kind: "dead", id: p.id })); } catch (e) {}
      }
      return no(p.dead);
    };
    var shape = function (p) {
      if (p.dead) return no(p.dead);
      if (performance.now() > p.until) return die(p, "expired");
      var e = p.ref.deref();
      if (!e) return die(p, "collected");
      if (!connOf.call(e)) return die(p, "disconnected");
      var f = formOf.call(e) || null, pf = p.form ? p.form.deref() : null;
      if (f !== pf || (f && !connOf.call(f))) return die(p, "form-changed");
      if (tagOf.call(e) !== p.tag || typeOf.call(e) !== p.type || nameOf.call(e) !== p.name || idOf.call(e) !== p.eid) return die(p, "attrs-changed");
      var bad = vis(e);
      if (bad) return die(p, bad);
      if (!sameR(R(e), p.r, 1) || !sameV(V(), p.v)) return die(p, "moved");
      var q = p.part ? p.part.deref() : null;
      if (p.part) {
        if (!q || !connOf.call(q) || (formOf.call(q) || null) !== f || typeOf.call(q) !== p.ptype || nameOf.call(q) !== p.pname || idOf.call(q) !== p.pid || vis(q) || !sameR(R(q), p.pr, 1)) return die(p, "partner-changed");
      }
      // Step 1b: a lone username pin must stay lone (hint still there, no rendered password field
      // shown or added in its form), or the page has become a password form: the pin ends.
      if (p.lone && partner(e) !== null) return die(p, "not-lone");
      // Step 4: a code pin must stay a code field (its autocomplete or the heuristic's attributes).
      if (p.code && !otp(e)) return die(p, "not-code");
      return { ok: true, e: e, q: q };
    };
    var check = function (id, strict) {
      var p = S.pins.get(id);
      if (!p) return no("unknown-id");
      var c = shape(p);
      if (!c.ok) return c;
      if (c.e !== active()) return die(p, "focus-moved");
      if (strict ? p.fa : p.fx) return die(p, "focus-events-since-pin");
      if (strict && p.k) return die(p, "key-since-pin");
      return c;
    };
    // The watch: one MutationObserver on the whole document, scroll and resize listeners and a
    // per-frame check, only while a pin lives. Every run checks each live pin's shape.
    var sweep = function () {
      var t0 = performance.now(), live = 0;
      S.pins.forEach(function (p) { if (!p.dead && shape(p).ok) live++; });
      S.runs++;
      S.ms += performance.now() - t0;
      if (!live) unwatch();
    };
    var frame = function () { if (!S.watch) return; sweep(); if (S.watch) S.watch.raf = requestAnimationFrame(frame); };
    var watch = function (ms) {
      setTimeout(sweep, ms + 10); // ends an expired pin even on a page that never changes
      if (S.watch) return;
      var mo = new MutationObserver(sweep);
      mo.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      S.watch = { mo: mo, raf: requestAnimationFrame(frame) };
      addEventListener("scroll", sweep, CAP);
      addEventListener("resize", sweep, CAP);
      visualViewport.addEventListener("scroll", sweep, CAP);
      visualViewport.addEventListener("resize", sweep, CAP);
    };
    var unwatch = function () {
      var w = S.watch;
      if (!w) return;
      S.watch = null;
      w.mo.disconnect();
      cancelAnimationFrame(w.raf);
      removeEventListener("scroll", sweep, CAP);
      removeEventListener("resize", sweep, CAP);
      visualViewport.removeEventListener("scroll", sweep, CAP);
      visualViewport.removeEventListener("resize", sweep, CAP);
    };
    // long: the "Unlock Passwords" menu (no paired helper): its pick starts and pairs the helper (the
    // code bar, up to 2 minutes) before the fill, so its pin lives 3 minutes, not 1.
    var final = function (id, long) {
      var c = check(id, true);
      if (!c.ok) return c;
      if (S.shown.has(c.e)) return no("field-already-shown");
      if (S.menus >= 3) return no("menu-limit");
      S.shown.add(c.e);
      S.menus++;
      var p = S.pins.get(id);
      var life = long ? 180000 : 60000; // the menu, the pick, Touch ID (and the code bar)
      p.until = performance.now() + life;
      p.shown = true;
      watch(life);
      return { ok: true };
    };
    var target = function (id) {
      var c = check(id, false);
      if (!c.ok) return null;
      if (S.pins.get(id).code) return { code: c.e };
      return isPw(c.e) ? { pw: c.e, user: c.q } : { pw: c.q, user: c.e };
    };
    // Step 2 (save, mac/save.rs): what a real Enter in a login-type field, or a real press on a submit
    // control, is about to send, read in this first listener before any page handler can clear it
    // (spike 14e). Posted once to Rust, which keeps it only if its event monitor saw that same real
    // event on this tab. The page cannot see or fake it: no page script reaches this world, and a
    // page-made event is not trusted. Lone: a username alone (two-step page 1), no password.
    var valOf = get(I, "value"), btnForm = get(HTMLButtonElement.prototype, "form");
    var save = function (how, t) {
      if (how === "enter" && !isPw(t) && !isUser(t)) return;
      var l = inputsOf(isInput(t) ? formOf.call(t) : btnForm.call(t)), j;
      var filled = function (e) { return rendered(e) && valOf.call(e) !== ""; };
      var pws = l.filter(function (e) { return isPw(e) && filled(e); });
      // Provenance: the field still holds what its last trusted input left. A username whose case or
      // outer spaces the page changed (on blur) still counts as typed.
      var mine = function (e) { return typed !== null && typed.has(e) && typed.get(e) === valOf.call(e); };
      var ut = function (e) {
        if (!e || typed === null || !typed.has(e)) return "none";
        var a = typed.get(e), b = valOf.call(e);
        return a === b || a.trim().toLowerCase() === b.trim().toLowerCase() ? "typed" : "set";
      };
      var post = function (user, pw, lone, pt, u) {
        if (user.length > 512 || pw.length > 4096) return;
        try { webkit.messageHandlers.iron.postMessage(JSON.stringify({ kind: "save", how: how, user: user, pw: pw, lone: lone, pt: pt, ut: u })); } catch (e) {}
      };
      if (!pws.length) {
        // A password form with an empty password saves nothing; a lone username field is page 1.
        if (l.some(function (e) { return isPw(e) && rendered(e); })) return;
        var u = how === "enter" ? t : l.filter(function (e) { return isUser(e) && filled(e); })[0];
        if (u && isUser(u) && filled(u) && hint(u)) post(valOf.call(u), "", true, true, ut(u));
        return;
      }
      // Which password: the new-password ones if marked, else all; one value, or the last two equal
      // (new and confirm after the current one). Anything else is unclear: nothing is saved.
      var np = pws.filter(newpw), c = np.length ? np : pws, v = valOf.call(c[c.length - 1]);
      var used = c.every(function (e) { return valOf.call(e) === v; }) ? c : c.length >= 2 && valOf.call(c[c.length - 2]) === v ? c.slice(-2) : null;
      if (!used) return;
      // The username: the nearest filled username-type field before the first password, else a
      // filled field with a login hint (a hidden one too, as on a two-step page 2), else none.
      var i = l.indexOf(pws[0]), user = null;
      for (j = i - 1; j >= 0 && !user; j--) if (isUser(l[j]) && filled(l[j])) user = l[j];
      for (j = 0; j < l.length && !user; j++) if (isInput(l[j]) && hint(l[j]) && valOf.call(l[j]) !== "") user = l[j];
      post(user ? valOf.call(user) : "", v, false, used.every(mine), ut(user));
    };
    // Step 2, after a submit's page settles: does this page show a password field at all (loose)?
    var pwShown = function () { return Array.prototype.some.call(qsa.call(document, "input"), function (e) { return isPw(e) && rendered(e); }); };
    return { pick: pick, sameInfo: sameInfo, R: R, V: V, active: active, die: die, lookup: lookup, final: final, target: target, check: check, sweep: sweep, save: save, pwShown: pwShown };
  };
  // WebKit sends pointerdown first, then mousedown. These listeners were added at document start,
  // so they run before any page handler of the press. The partner (the pressed field's username or
  // password) is chosen at the pointerdown; the mousedown must follow exactly one pointerdown on the
  // same element, with the same partner. Only an input can be a login field: a press on anything
  // else makes nothing and is refused at the lookup (as before, when pick threw on it).
  // Step 2: a submit control (the save snapshot is taken at its trusted pointerdown, the first event
  // of a press, before any page handler).
  var closest = Element.prototype.closest, SUBMIT = "button[type=submit i], button:not([type]), input[type=submit i], input[type=image i]";
  addEventListener("pointerdown", function (ev) {
    if (!ev.isTrusted || ev.button !== 0 || ev.pointerType !== "mouse") return;
    S.pdn++;
    S.pd = null; // a throw below leaves no pointerdown: the press is refused
    var t = ev.target;
    var b = t instanceof Element ? closest.call(t, SUBMIT) : null;
    if (b) try { boot().save("press", b); } catch (e) {}
    if (!(t instanceof HTMLInputElement)) return;
    var t0 = performance.now();
    S.pd = boot().pick(t);
    S.pms += performance.now() - t0;
  }, CAP);
  addEventListener("mousedown", function (ev) {
    if (!ev.isTrusted || ev.button !== 0) return;
    S.down = S.up = null; // a throw below must not leave an older press in place
    var t = ev.target, pd = S.pd, pn = S.pdn, t0 = performance.now(), bad = "";
    S.pd = null;
    S.pdn = 0;
    if (!pd || pn !== 1 || pd.t !== t) bad = "pointerdown-mismatch";
    // Nothing made yet: no press on an input so far, so this one is refused too (pd is null).
    if (!F) {
      S.down = { n: ++S.seq, t: t, fo: 0, fx: false, k: false, bad: bad || "pointerdown-mismatch" };
      return;
    }
    if (!bad && pd.part !== undefined) {
      var now = F.pick(t);
      if (now.f !== pd.f || now.part !== pd.part || now.code !== pd.code || (pd.part && !F.sameInfo(pd.part, pd.pi))) bad = "partner-changed-at-press";
    }
    // fo: focus events on the pressed element, fx: on any other, k: a key (all since this press).
    S.down = { n: ++S.seq, ts: ev.timeStamp, t: t, x: ev.clientX, y: ev.clientY, r: F.R(t), v: F.V(), a: F.active(), fo: 0, fx: false, k: false, bad: bad, f: pd ? pd.f : null, part: pd ? pd.part : undefined, pi: pd ? pd.pi : null, code: pd ? pd.code : false };
    S.pms += performance.now() - t0;
  }, CAP);
  addEventListener("mouseup", function (ev) {
    if (!ev.isTrusted || ev.button !== 0 || !S.down) return;
    // A refused press (bad) needs no box: the lookup stops at it first.
    S.up = { n: ++S.seq, t: ev.target, x: ev.clientX, y: ev.clientY, r: S.down.bad ? null : F.R(S.down.t), v: S.down.bad ? null : F.V() };
  }, CAP);
  // Sticky flags on the latest press and on every pin: nothing is ever forgotten while they live.
  addEventListener("focusin", function (ev) {
    var t = ev.target, d = S.down;
    if (d) { if (t === d.t) d.fo++; else d.fx = true; }
    // Focus on another element ends a pin at once (every check would refuse it), so an open menu
    // closes. Pins exist only once the rest is made.
    S.pins.forEach(function (p) { p.fa = true; if (t !== p.ref.deref()) { p.fx = true; F.die(p, "focus-events-since-pin"); } });
  }, CAP);
  addEventListener("keydown", function (ev) {
    if (!ev.isTrusted) return;
    armed = ev.target;
    if (S.down) S.down.k = true;
    S.pins.forEach(function (p) { p.k = true; });
    // Step 2: a real Enter (not typing in an input method, not held down, no Command, Control or Option).
    if (ev.key === "Enter" && !ev.isComposing && !ev.repeat && !ev.metaKey && !ev.ctrlKey && !ev.altKey) try { boot().save("enter", ev.target); } catch (e) {}
  }, CAP);
  addEventListener("keyup", function (ev) { if (ev.isTrusted) armed = null; }, CAP);
  addEventListener("paste", arm, CAP);
  addEventListener("drop", arm, CAP);
  addEventListener("compositionend", arm, CAP);
  addEventListener("beforeinput", function (ev) {
    var t = ev.target;
    if (!ev.isTrusted || !(t instanceof HTMLInputElement)) return;
    var add = typeof ev.data === "string" ? ev.data.length : ev.dataTransfer ? ev.dataTransfer.getData("text/plain").length : 0;
    pre = { t: t, ok: (typed !== null && typed.has(t) ? typed.get(t) : "") === t.value, max: t.value.length + add };
  }, CAP);
  addEventListener("input", function (ev) {
    var t = ev.target, p = pre, ok = ev.isTrusted && t === armed && p !== null && p.t === t && p.ok;
    armed = pre = null;
    if (!ev.isTrusted || !(t instanceof HTMLInputElement)) return;
    if (ok && t.value.length <= p.max) (typed || (typed = new WeakMap())).set(t, t.value);
    else if (typed !== null) typed.delete(t);
  }, CAP);
  // Leaving the page ends every pin (an open menu closes).
  addEventListener("pagehide", function () { S.pins.forEach(function (p) { F.die(p, "pagehide"); }); }, CAP);

  var api = Object.freeze({
    // A press record answers one lookup only, refused or not (fix round 2: a refused press must not
    // stand in for a later click that never reached this frame, such as one into an iframe). Rust
    // also checks its age against the native press (`age`).
    lookup: function () {
      var r = boot().lookup();
      if (r.why !== "wait-mouseup") S.down = S.up = null;
      return JSON.stringify(r);
    },
    final: function (id, long) { return JSON.stringify(boot().final(String(id), long === true)); },
    target: function (id) { return boot().target(id); },
    holds: function (id) { return boot().check(String(id), false).ok ? "ok" : "no"; },
    pw: function () { return boot().pwShown() ? "1" : "0"; },
    // back: the menu never showed (Rust refused it), so it does not count against this load.
    done: function (id, back) {
      var p = S.pins.get(String(id)), e = p && p.ref.deref();
      if (!p) { if (F) F.sweep(); return; }
      if (back === true && p.shown && e && S.shown.has(e)) { S.shown.delete(e); S.menus = Math.max(0, S.menus - 1); p.shown = false; }
      F.die(p, "used");
      F.sweep();
    },
    // The watch's cost so far and whether it runs (selftest; numbers only).
    // made: the rest of the script was made on this page.
    cost: function () { return JSON.stringify({ runs: S.runs, ms: S.ms, watching: !!S.watch, press: S.pms, made: !!F, pending: !!S.down }); },
    // Rust stopped waiting for press n's release (fix round 3): a later release must not complete it.
    expire: function (n) { if (S.down && S.down.n === n) S.down = S.up = null; },
  });
  Object.defineProperty(window, "__ironField", { value: api });
})();
