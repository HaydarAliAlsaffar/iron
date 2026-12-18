// Iron passwords on Windows (winpw.rs): put a strong password Iron made into the page. Runs once, after
// Ali's click on Suggest Strong Password, in Iron's private world (as fill.js), main frame only. It fills
// the focused password field, else the first empty visible one, and the empty password field right
// after it in the same form (the "confirm" box). It never submits. Answers JSON: {r:"ok", n, u}
// (n fields filled, u the username typed before it, if any), {r:"origin"} or {r:"nofield"}.
(function (ORIGIN, PASS) {
  if (window.top !== window || location.origin !== ORIGIN) return JSON.stringify({ r: "origin" });
  if (!window.__ironFilled) Object.defineProperty(window, "__ironFilled", { value: new WeakSet() });
  var get = function (proto, name) { return Object.getOwnPropertyDescriptor(proto, name).get; };
  var valueOf = get(HTMLInputElement.prototype, "value");
  var setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
  var typeOf = get(HTMLInputElement.prototype, "type");
  var formOf = get(HTMLInputElement.prototype, "form");
  var active = get(Document.prototype, "activeElement");
  var qsa = Document.prototype.querySelectorAll;
  var rect = Element.prototype.getBoundingClientRect;
  var shown = function (el) {
    var r = rect.call(el);
    if (r.width < 1 || r.height < 1) return false;
    var cs = getComputedStyle(el);
    return cs.visibility !== "hidden" && cs.display !== "none" && +cs.opacity > 0;
  };
  var isPw = function (el) { return el instanceof HTMLInputElement && typeOf.call(el) === "password" && !el.disabled && !el.readOnly; };
  var all = Array.prototype.slice.call(qsa.call(document, "input")).filter(shown);
  var focus = active.call(document);
  var first = isPw(focus) && shown(focus) ? focus : all.filter(function (el) { return isPw(el) && valueOf.call(el) === ""; })[0];
  if (!first) return JSON.stringify({ r: "nofield" });
  var form = formOf.call(first);
  var mine = all.filter(function (el) { return formOf.call(el) === form; });
  var at = mine.indexOf(first);
  var targets = [first];
  var next = mine.slice(at + 1).filter(isPw)[0];
  if (next && valueOf.call(next) === "") targets.push(next);
  targets.forEach(function (el) {
    WeakSet.prototype.add.call(window.__ironFilled, el);
    setValue.call(el, PASS);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
  var user = "";
  for (var i = at - 1; i >= 0; i--) {
    var t = typeOf.call(mine[i]);
    if ((t === "text" || t === "email" || t === "tel") && valueOf.call(mine[i]) !== "") {
      user = valueOf.call(mine[i]).slice(0, 512);
      break;
    }
  }
  return JSON.stringify({ r: "ok", n: targets.length, u: user });
})
