// Iron's password fill (Phase 5 step 4, mac/fill.rs). Rust runs it once, after Ali's click and
// Touch ID, in Iron's private world (the page cannot see or change this script's globals), in the
// main frame only. It fills one visible password field, then the username field before it in the
// same form. It never submits, never presses a key and never reads the password back.
// Answers: "filled:1" (password only), "filled:2" (username too), "origin" (not the top frame or
// another origin), "nofield", "many" (several password fields and none focused), "moved" (the
// password field left the main frame's document or changed type before the fill).
// The DOM is shared with the page, so every DOM call goes through the prototypes of this world:
// a page element named "querySelectorAll" or "elements" cannot shadow them here.
// PIN (Phase 6 step 1, the field menu): the id field.js gave the field Ali clicked. Then only the
// fields pinned at that click are filled (the clicked one and its partner), and only if field.js's
// pin check passes right now; anything else is "moved" and nothing is filled. The password goes in
// first; the page's handlers run inside that write, so the whole pin check runs again before the
// username goes in ("filled:1" if it fails). The pin is used up either way.
// PASS null (Phase 6 step 1b, a lone username field): the pinned field must be a lone username pin
// (no password field pinned); only USER goes in, into it ("filled:u"). A pin with a password field
// never takes PASS null, and a lone pin never takes a password ("moved" both ways).
// PASS and PIN null (29/11/26, the key button on a username-first page): with USER null it only
// answers what the page shows, before any helper request or Touch ID: "pw" (a visible password
// field and no visible username field before it), "pwu" (one before it, or several password
// fields), "user" (no visible password field but one username field: the focused one, else the
// only one; one that reads as a username, field.js's `userish`), "nofield". With USER set,
// that username goes into that field alone ("filled:u"); a password field shown by then: "moved".
// CODE true (Phase 6 step 4): PASS is a verification code for the pinned code field (field.js kind
// "code"). Only 4 to 10 ASCII digits go in, only into that field, only if its pin holds right now
// ("filled:c"), and never more digits than its maxlength; anything else is "moved". Never Enter, never a submit.
// KEY (fix round 2, the key button and Edit > Fill Password): the probe pins the field it would fill
// (the focused or only password field and the username before it, or the username field) in this
// world (window.__ironKey, one slot) and answers "<kind>:<id>". The write takes KEY and fills only
// if the field it would pick now is that same element ("moved" if it is gone, replaced or another
// field took focus); a username that changed is left out ("filled:1"). The slot is used up either way.
// Every field that gets a password or a code goes into window.__ironFilled (this world only, so the
// page cannot see or change it). agent.js hides those fields from Claude whatever type they have later.
(function (ORIGIN, USER, PASS, PIN, CODE, KEY) {
  if (window.top !== window || location.origin !== ORIGIN) return "origin";
  if (!window.__ironFilled) Object.defineProperty(window, "__ironFilled", { value: new WeakSet() });
  if (!window.__ironKey) Object.defineProperty(window, "__ironKey", { value: { k: null } });
  var slot = window.__ironKey;
  var pinKey = function (kind, pwEl, userEl) {
    var id = Array.prototype.map.call(crypto.getRandomValues(new Uint8Array(8)), function (b) { return (b < 16 ? "0" : "") + b.toString(16); }).join("");
    slot.k = { id: id, pw: pwEl ? new WeakRef(pwEl) : null, user: userEl ? new WeakRef(userEl) : null };
    return kind + ":" + id;
  };
  var takeKey = function () {
    var k = slot.k;
    slot.k = null;
    return k && typeof KEY === "string" && k.id === KEY ? { pw: k.pw ? k.pw.deref() : null, user: k.user ? k.user.deref() : null } : null;
  };
  var secret = function (el) { WeakSet.prototype.add.call(window.__ironFilled, el); };
  var get = function (proto, name) { return Object.getOwnPropertyDescriptor(proto, name).get; };
  var qsa = Document.prototype.querySelectorAll;
  var active = get(Document.prototype, "activeElement");
  var formOf = get(HTMLInputElement.prototype, "form");
  var typeOf = get(HTMLInputElement.prototype, "type");
  var maxOf = get(HTMLInputElement.prototype, "maxLength");
  var elements = get(HTMLFormElement.prototype, "elements");
  var setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
  var isInput = function (e) { return e instanceof HTMLInputElement; };
  // Visible: shown by CSS (display, visibility, opacity, content-visibility, on the field and its
  // parents), at least 1 px each way, and inside the window. Unknown counts as not visible.
  var checkVis = Element.prototype.checkVisibility;
  var rectOf = Element.prototype.getBoundingClientRect;
  function shown(el) {
    if (el.disabled || el.readOnly || typeof checkVis !== "function") return false;
    if (!checkVis.call(el, { checkOpacity: true, checkVisibilityCSS: true })) return false;
    var r = rectOf.call(el);
    return r.width >= 1 && r.height >= 1 && r.bottom > 0 && r.right > 0 && r.top < innerHeight && r.left < innerWidth;
  }
  var pw = null, user = null;
  // field.js's answer: both pinned fields, visible to this script too.
  var fit = function (t) { return t && t.pw && isInput(t.pw) && shown(t.pw) && (!t.user || (isInput(t.user) && shown(t.user))); };
  var F = PIN !== null ? window.__ironField : null;
  var connected = get(Node.prototype, "isConnected");
  var ownerOf = get(Node.prototype, "ownerDocument");
  function still(el, types) { return connected.call(el) && ownerOf.call(el) === document && types.test(typeOf.call(el)); }
  var userBefore = function (p) {
    var f = formOf.call(p);
    var l = f ? Array.prototype.slice.call(elements.call(f)) : Array.prototype.filter.call(qsa.call(document, "input"), function (e) { return !formOf.call(e); });
    for (var i = l.indexOf(p) - 1; i >= 0; i--) if (isInput(l[i]) && /^(text|email|tel)$/.test(typeOf.call(l[i])) && shown(l[i])) return l[i];
    return null;
  };
  if (CODE === true) {
    var c = F && typeof F.target === "function" ? F.target(PIN) : null;
    if (USER !== null || typeof PASS !== "string" || !/^[0-9]{4,10}$/.test(PASS) || !c || !c.code || c.pw || !isInput(c.code) || !shown(c.code) || !still(c.code, /^(text|tel|number)$/)) return used("moved");
    // A field with a maxlength shorter than the code would hold a cut code: nothing goes in.
    var ml = maxOf.call(c.code);
    if (ml >= 0 && PASS.length > ml) return used("moved");
    secret(c.code);
    put(c.code, PASS);
    return used("filled:c");
  }
  if (PASS === null && PIN === null) {
    var pws = Array.prototype.filter.call(qsa.call(document, "input"), function (e) { return typeOf.call(e) === "password" && shown(e); });
    var now = active.call(document);
    if (pws.length) {
      if (USER !== null) return "moved";
      var p0 = now && pws.indexOf(now) >= 0 ? now : pws.length === 1 ? pws[0] : null;
      if (!p0) return "many";
      var ub = userBefore(p0);
      return pinKey(ub ? "pwu" : "pw", p0, ub);
    }
    // The field menu's username test (field.js `userish`; 02/12/26), so the key button finds the same
    // username-only fields the field menu does.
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
    // The old test (29/11/26) stays a floor: type=email or a username, webauthn or email autocomplete
    // always counts, whatever words are near it; `userish` only adds fields.
    var attrOf = Element.prototype.getAttribute;
    var users = Array.prototype.filter.call(qsa.call(document, "input"), function (e) {
      var t = typeOf.call(e);
      return /^(text|email|tel)$/.test(t) && shown(e) && (t === "email" || /(^|\s)(username|webauthn|email)(\s|$)/i.test(String(attrOf.call(e, "autocomplete") || "")) || userish(e));
    });
    var u0 = now && users.indexOf(now) >= 0 ? now : users.length === 1 ? users[0] : null;
    if (!u0) return "nofield";
    if (USER === null) return pinKey("user", null, u0);
    var ku = takeKey();
    if (!ku || u0 !== ku.user) return "moved";
    put(u0, USER);
    return "filled:u";
  }
  if (PASS === null) {
    if (PIN === null || USER === null) return "nofield";
    var lone = F && typeof F.target === "function" ? F.target(PIN) : null;
    if (!lone || lone.pw || !lone.user || !isInput(lone.user) || !shown(lone.user) || !still(lone.user, /^(text|email|tel)$/)) return used("moved");
    // Its own look too, right before the write: no rendered password field in the field's form (or
    // among the inputs with no form; field.js's loose test: not display:none or visibility:hidden,
    // wherever it is), else the page is a password form now and nothing goes in.
    var lf = formOf.call(lone.user);
    var near = lf ? Array.prototype.slice.call(elements.call(lf)) : Array.prototype.filter.call(qsa.call(document, "input"), function (e) { return !formOf.call(e); });
    if (near.some(function (e) { return isInput(e) && typeOf.call(e) === "password" && (typeof checkVis !== "function" || checkVis.call(e, { checkVisibilityCSS: true })); })) return used("moved");
    put(lone.user, USER);
    return used("filled:u");
  }
  if (PIN !== null) {
    var t = F && typeof F.target === "function" ? F.target(PIN) : null;
    if (!fit(t)) return used("moved");
    pw = t.pw;
    user = USER !== null ? t.user : null;
  } else {
    var all = Array.prototype.filter.call(qsa.call(document, "input"), function (e) { return typeOf.call(e) === "password" && shown(e); });
    var a = active.call(document);
    pw = a && isInput(a) && typeOf.call(a) === "password" && shown(a) ? a : all.length === 1 ? all[0] : null;
    if (!pw) return all.length ? "many" : "nofield";
    var k = takeKey();
    if (!k || pw !== k.pw) return "moved";
  }
  if (PIN === null && USER !== null) {
    var form = formOf.call(pw);
    var list = form ? Array.prototype.slice.call(elements.call(form)) : Array.prototype.filter.call(qsa.call(document, "input"), function (e) { return !formOf.call(e); });
    for (var i = list.indexOf(pw) - 1; i >= 0; i--) {
      var e = list[i];
      if (isInput(e) && /^(text|email|tel)$/.test(typeOf.call(e)) && shown(e)) {
        user = e;
        break;
      }
    }
    if (!k || user !== k.user) user = null;
  }
  // The native setter, then the events a person's typing sends, so the page's own code sees it.
  function put(el, v) {
    setValue.call(el, v);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  }
  // The page's event handlers run inside put, so before each put the field must still be in this
  // document (not moved into a frame or out of the page) and still of its type (`still`).
  // The password first: no page code has run since it was picked.
  if (!still(pw, /^password$/)) return used("moved");
  secret(pw);
  put(pw, PASS);
  if (!user || !still(user, /^(text|email|tel)$/)) return used("filled:1");
  if (F) {
    // The page's handlers ran inside put: the pin must still hold, on the same two fields.
    var t2 = F.target(PIN);
    if (!fit(t2) || t2.pw !== pw || t2.user !== user) return used("filled:1");
  }
  put(user, USER);
  return used("filled:2");
  function used(r) { if (F) F.done(PIN); return r; }
})
