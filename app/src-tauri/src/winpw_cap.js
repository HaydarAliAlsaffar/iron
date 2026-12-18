// Iron passwords on Windows (winpw.rs): the save capture. Runs at document start in Iron's private
// world "iron-pw" (the page cannot see or change it), on https top frames only. On a real Enter in a
// form field, or a real left press on a button, it reads the typed username and password once, before
// any page handler can clear them, and hands them to Iron through a binding only this world has.
// Iron keeps a snapshot only if its own input hook saw that same real press in that tab (winpw.rs).
// It never writes to the page, never submits and keeps nothing.
(function () {
  if (window.top !== window || location.protocol !== "https:") return;
  var send = globalThis.__ironPwSnap;
  if (typeof send !== "function") return;
  var get = function (proto, name) { return Object.getOwnPropertyDescriptor(proto, name).get; };
  var valueOf = get(HTMLInputElement.prototype, "value");
  var typeOf = get(HTMLInputElement.prototype, "type");
  var formOf = get(HTMLInputElement.prototype, "form");
  var qsa = Document.prototype.querySelectorAll;
  var closest = Element.prototype.closest;
  var rect = Element.prototype.getBoundingClientRect;
  var shown = function (el) {
    var r = rect.call(el);
    if (r.width < 1 || r.height < 1) return false;
    var cs = getComputedStyle(el);
    return cs.visibility !== "hidden" && cs.display !== "none" && +cs.opacity > 0;
  };
  var userish = function (el) {
    var t = typeOf.call(el);
    return t === "text" || t === "email" || t === "tel" || t === "";
  };
  // The fields of `form` (or of the page, outside any form), in page order.
  var fields = function (form) {
    var all = Array.prototype.slice.call(qsa.call(document, "input"));
    return all.filter(function (el) { return formOf.call(el) === form && shown(el); });
  };
  var grab = function (form) {
    var list = fields(form || null);
    var pws = list.filter(function (el) { return typeOf.call(el) === "password" && valueOf.call(el) !== ""; });
    var pw = "";
    var at = -1;
    if (pws.length) {
      // New and confirm boxes: the last one, when the last two match (a change form's new password).
      var last = pws[pws.length - 1];
      pw = valueOf.call(last);
      at = list.indexOf(pws[0]);
    }
    var user = "";
    var before = at >= 0 ? list.slice(0, at) : list;
    for (var i = before.length - 1; i >= 0; i--) {
      var el = before[i];
      if (userish(el) && valueOf.call(el) !== "") {
        user = valueOf.call(el);
        break;
      }
    }
    if (!pw && !user) return null;
    if (pw.length > 4096 || user.length > 512) return null;
    return { u: user, p: pw };
  };
  var post = function (form) {
    try {
      var r = grab(form);
      if (r) send(JSON.stringify({ o: location.origin, u: r.u, p: r.p }));
    } catch (e) { /* never break a page */ }
  };
  addEventListener("keydown", function (e) {
    if (!e.isTrusted || e.key !== "Enter") return;
    var t = e.target;
    if (!(t instanceof HTMLInputElement)) return;
    post(formOf.call(t));
  }, true);
  addEventListener("pointerdown", function (e) {
    if (!e.isTrusted || e.button !== 0 || !(e.target instanceof Element)) return;
    var b = closest.call(e.target, "button,input[type=submit],input[type=button],input[type=image],[role=button]");
    if (!b) return;
    var form = b instanceof HTMLButtonElement || b instanceof HTMLInputElement ? b.form : closest.call(b, "form");
    post(form || null);
  }, true);
})();
