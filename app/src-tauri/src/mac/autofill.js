// Iron's address fill (plan 2026-12-03-autofill, mac/autofill.rs). Rust runs it only after Ali picks
// Edit > AutoFill Address..., in Iron's private world (the page cannot see or change this script's
// globals), main frame only. Nothing of it runs at page load. It never submits and never presses a key.
// OP "scan" (ORIGIN, KEY null): the focused field's section, fixed now. Answers JSON:
//   {r:"ok", key, fields:[{tag,type,ac,name,id,label,ph,max,opts,vis,text}]}, or {r:"origin"|"frame"|"nofield"|"big"}.
//   The section: the focused field's form (fields whose section-*, shipping or billing tokens match
//   the focused one's, plus fields with none), else the nearest parent holding 2 or more fields.
//   More than 60 fields: "big". `vis`: the whole box is in the window and in every clipping parent,
//   at least 8x8, opacity (times every parent's) at least 0.9, visibility visible, not disabled or
//   read-only, and a hit test at the centre and two inner points finds the field. Fix round 2: no
//   mask image and no CSS filter on it or a parent, except drop-shadow, grayscale, sepia, saturate,
//   hue-rotate and opacity (which counts toward the 0.9); and its text colour is not transparent and
//   not the same as what is behind it. Visibility is best effort: the preview is the consent control.
//   `text`: it holds
//   a value already. The elements, their boxes, the document and a MutationObserver on the section
//   are kept in this world (window.__ironAuto) under a random key until "fill" or "drop".
// OP "fill" (KEY, PLAN [{i, v, o, ov, ot}]): every target goes into window.__ironFilled first (agent.js
//   hides those from Claude), then the writes in DOM order. Before each write: same document, the
//   element still in the section, the same identity (tag, type, name, autocomplete, id, placeholder,
//   aria-label, maxlength, the full text of its labels, the same form owner), the same box within
//   1 px, still visible (as above), and no relevant change seen since the scan: a field or label
//   added, removed or moved, a target's identity attribute, a label's text or `for`, a select's
//   options. The observer's callback sets a sticky flag, so a change during the preview that the
//   page undoes still counts. Every target passes this check before the first write, and again
//   before its own write. Any failure stops the fill there.
//   A select gets option `o` only if it still has value `ov` and text `ot`. Answers
//   {r:"done"|"stopped"|"changed", filled:[i...]}. The kept state is dropped either way.
// OP "drop": the kept state and its observer go.
// The DOM is shared with the page, so DOM calls go through this world's prototypes.
(function (OP, ORIGIN, KEY, PLAN) {
  if (!window.__ironAuto) Object.defineProperty(window, "__ironAuto", { value: { s: null } });
  if (!window.__ironFilled) Object.defineProperty(window, "__ironFilled", { value: new WeakSet() });
  var slot = window.__ironAuto;
  var out = function (o) { return JSON.stringify(o); };
  var drop = function () { if (slot.s && slot.s.mo) slot.s.mo.disconnect(); slot.s = null; };
  if (OP === "drop") { drop(); return out({ r: "dropped" }); }
  if (window.top !== window || location.origin !== ORIGIN) { drop(); return out({ r: "origin" }); }
  var get = function (proto, name) { return Object.getOwnPropertyDescriptor(proto, name).get; };
  var I = HTMLInputElement.prototype, S = HTMLSelectElement.prototype, T = HTMLTextAreaElement.prototype, E = Element.prototype, N = Node.prototype;
  var active = get(Document.prototype, "activeElement"), qsa = E.querySelectorAll, attr = E.getAttribute;
  var formOf = function (e) { return get(e instanceof HTMLSelectElement ? S : e instanceof HTMLTextAreaElement ? T : I, "form").call(e); };
  var elements = get(HTMLFormElement.prototype, "elements"), parent = get(N, "parentElement"), connected = get(N, "isConnected"), owner = get(N, "ownerDocument"), contains = N.contains;
  var cL = get(E, "clientLeft"), cT = get(E, "clientTop"), cW = get(E, "clientWidth"), cH = get(E, "clientHeight");
  var rect = E.getBoundingClientRect, checkVis = E.checkVisibility, fromPoint = Document.prototype.elementFromPoint;
  var tagOf = get(E, "localName"), typeOf = get(I, "type"), textOf = get(N, "textContent");
  var style = window.getComputedStyle, prop = CSSStyleDeclaration.prototype.getPropertyValue;
  var isField = function (e) { return e instanceof HTMLInputElement || e instanceof HTMLSelectElement || e instanceof HTMLTextAreaElement; };
  var SKIP = /^(hidden|submit|button|image|reset|checkbox|radio|file)$/;
  var cut = function (s, n) { return String(s == null ? "" : s).slice(0, n || 60); };
  var tag = function (e) { return tagOf.call(e); };
  var type = function (e) { return e instanceof HTMLInputElement ? String(typeOf.call(e)) : ""; };
  var ac = function (e) { return cut(attr.call(e, "autocomplete")); };
  // The section key: section-* and shipping or billing tokens of autocomplete.
  var sec = function (e) { return String(attr.call(e, "autocomplete") || "").toLowerCase().split(/\s+/).filter(function (t) { return t.indexOf("section-") === 0 || t === "shipping" || t === "billing"; }).join(" "); };
  function disabled(e) { return e instanceof HTMLSelectElement ? get(S, "disabled").call(e) : e instanceof HTMLTextAreaElement ? get(T, "disabled").call(e) || get(T, "readOnly").call(e) : get(I, "disabled").call(e) || get(I, "readOnly").call(e); }
  function valueOf(e) { return e instanceof HTMLSelectElement ? get(S, "value").call(e) : e instanceof HTMLTextAreaElement ? get(T, "value").call(e) : get(I, "value").call(e); }
  function box(e) { var r = rect.call(e); return [r.left, r.top, r.width, r.height]; }
  var STYLE = true;
  // A computed `filter`: the opacity it multiplies in, or -1 if it may hide the field (anything not
  // on the short list, or text Iron cannot parse).
  function filterOpacity(f) {
    if (!f || f === "none") return 1;
    var m = 1, i = 0, re = /\s*([a-z-]+)\(/y;
    while (i < f.length) {
      if (/^\s*$/.test(f.slice(i))) break;
      re.lastIndex = i;
      var t = re.exec(f);
      if (!t) return -1;
      var j = re.lastIndex, d = 1;
      for (; j < f.length && d > 0; j++) d += f[j] === "(" ? 1 : f[j] === ")" ? -1 : 0;
      if (d) return -1;
      var arg = f.slice(re.lastIndex, j - 1).trim();
      if (t[1] === "opacity") {
        var v = parseFloat(arg);
        if (!(v >= 0)) return -1;
        m *= /%$/.test(arg) ? v / 100 : v;
      } else if (["drop-shadow", "grayscale", "sepia", "saturate", "hue-rotate"].indexOf(t[1]) < 0) return -1;
      i = j;
    }
    return m;
  }
  // "rgb(1, 2, 3)", "rgba(1, 2, 3, 0.5)" or "rgb(1 2 3 / 0.5)" as [r, g, b, a]; null for other forms.
  function rgba(c) {
    var m = /^rgba?\(([^)]*)\)$/.exec(String(c || "").trim());
    if (!m) return null;
    var p = m[1].split(/[\s,\/]+/).filter(Boolean).map(parseFloat);
    if (p.length < 3 || p.some(function (x) { return !(x >= 0); })) return null;
    return [p[0], p[1], p[2], p.length > 3 ? p[3] : 1];
  }
  // The text would not show: transparent, or the colour of what is behind the field (its own
  // background, else the nearest parent's, else the white page).
  function inkless(e) {
    var cs = style(e), ink = rgba(prop.call(cs, "-webkit-text-fill-color")) || rgba(prop.call(cs, "color"));
    if (!ink) return false;
    if (ink[3] < 0.3) return true;
    var back = [255, 255, 255, 1];
    for (var p = e; p; p = parent.call(p)) {
      var b = rgba(prop.call(style(p), "background-color"));
      if (b && b[3] >= 0.5) { back = b; break; }
    }
    return Math.abs(ink[0] - back[0]) + Math.abs(ink[1] - back[1]) + Math.abs(ink[2] - back[2]) < 40;
  }
  // Step 3's visibility test, at this moment.
  function visible(e) {
    if (disabled(e) || typeof checkVis !== "function" || !checkVis.call(e, { checkOpacity: true, checkVisibilityCSS: true, contentVisibilityAuto: true })) return false;
    var b = box(e), L = b[0], Tp = b[1], R = b[0] + b[2], B = b[1] + b[3];
    if (b[2] < 8 || b[3] < 8 || L < 0 || Tp < 0 || R > innerWidth || B > innerHeight) return false;
    var op = 1;
    for (var p = e; p; p = parent.call(p)) {
      var cs = style(p);
      op *= parseFloat(prop.call(cs, "opacity"));
      if (p === e && prop.call(cs, "visibility") !== "visible") return false;
      if (STYLE) {
        var fo = filterOpacity(prop.call(cs, "filter"));
        if (fo < 0) return false;
        op *= fo;
        var mi = prop.call(cs, "mask-image"), wm = prop.call(cs, "-webkit-mask-image");
        if ((mi && mi !== "none") || (wm && wm !== "none")) return false;
      }
      if (p !== e && (prop.call(cs, "overflow-x") !== "visible" || prop.call(cs, "overflow-y") !== "visible")) {
        var c = rect.call(p), cl = c.left + cL.call(p), ct = c.top + cT.call(p);
        if (L < cl - 0.5 || Tp < ct - 0.5 || R > cl + cW.call(p) + 0.5 || B > ct + cH.call(p) + 0.5) return false;
      }
    }
    if (!(op >= 0.9) || (STYLE && inkless(e))) return false;
    var y = Tp + b[3] / 2, pts = [[L + b[2] / 2, y], [L + b[2] * 0.25, y], [L + b[2] * 0.75, y]];
    for (var k = 0; k < pts.length; k++) {
      var hit = fromPoint.call(document, pts[k][0], pts[k][1]);
      if (!hit || !(hit === e || contains.call(e, hit))) return false;
    }
    return true;
  }
  var labelsOf = function (e) { return get(e instanceof HTMLSelectElement ? S : e instanceof HTMLTextAreaElement ? T : I, "labels").call(e); };
  function labelOf(e) {
    var parts = [], ls = labelsOf(e);
    for (var i = 0; ls && i < ls.length && i < 3; i++) parts.push(String(textOf.call(ls[i]) || "").slice(0, 100));
    parts.push(attr.call(e, "aria-label") || "");
    return cut(parts.join(" ").replace(/\s+/g, " ").trim());
  }
  function describe(e) {
    var d = { tag: tag(e), type: cut(type(e), 20), ac: ac(e), name: cut(attr.call(e, "name")), id: cut(attr.call(e, "id")), label: labelOf(e), ph: cut(attr.call(e, "placeholder")), max: -1, opts: [], vis: visible(e), text: valueOf(e) !== "" };
    if (e instanceof HTMLInputElement) d.max = get(I, "maxLength").call(e);
    if (e instanceof HTMLTextAreaElement) d.max = get(T, "maxLength").call(e);
    if (e instanceof HTMLSelectElement) {
      var os = get(S, "options").call(e);
      for (var i = 0; i < os.length && i < 300; i++) d.opts.push([cut(get(HTMLOptionElement.prototype, "value").call(os[i])), cut(get(HTMLOptionElement.prototype, "text").call(os[i]))]);
    }
    return d;
  }
  // The identity a target is bound to: everything the classifier or the preview uses.
  var BIND = true;
  function ident(e) {
    var k = [tag(e), type(e), attr.call(e, "name"), attr.call(e, "autocomplete")];
    if (!BIND) return k.join("\u0000");
    var ls = labelsOf(e), t = [];
    for (var i = 0; ls && i < ls.length; i++) t.push(textOf.call(ls[i]));
    k.push(attr.call(e, "id"), attr.call(e, "placeholder"), attr.call(e, "aria-label"), attr.call(e, "maxlength"), t.join("\u0001"));
    return k.join("\u0000");
  }
  var ATTRS = BIND ? ["type", "name", "autocomplete", "id", "placeholder", "aria-label", "maxlength", "form", "for"] : ["type", "name", "autocomplete"];
  var hasSel = function (n, sel) { return n instanceof Element && (E.matches.call(n, sel) || qsa.call(n, sel).length > 0); };
  // A record that can change what a target is or how it is labelled.
  function relevant(st, r) {
    var t = r.target, inLabel = BIND && st.labels.some(function (l) { return l === t || contains.call(l, t); });
    if (r.type === "attributes") return st.els.indexOf(t) >= 0 || inLabel || (BIND && r.attributeName === "for");
    if (r.type === "characterData") return inLabel;
    if (st.els.indexOf(t) >= 0 || inLabel) return true;
    var sel = BIND ? "input,select,textarea,label" : "input,select,textarea";
    for (var k = 0; k < r.addedNodes.length; k++) if (hasSel(r.addedNodes[k], sel)) return true;
    for (k = 0; k < r.removedNodes.length; k++) if (hasSel(r.removedNodes[k], sel)) return true;
    return false;
  }
  if (OP === "scan") {
    drop();
    var a = active.call(document);
    if (a && (a instanceof HTMLIFrameElement || a instanceof HTMLFrameElement || a instanceof HTMLObjectElement || a instanceof HTMLEmbedElement)) return out({ r: "frame" });
    if (!a || !isField(a) || (a instanceof HTMLInputElement && SKIP.test(type(a)))) return out({ r: "nofield" });
    var f = formOf(a), root, list;
    if (f) {
      root = f;
      list = Array.prototype.slice.call(elements.call(f));
    } else {
      for (root = parent.call(a); root && qsa.call(root, "input,select,textarea").length < 2; root = parent.call(root)) {}
      if (!root) root = parent.call(a);
      list = root ? Array.prototype.slice.call(qsa.call(root, "input,select,textarea")) : [a];
    }
    var key0 = sec(a);
    list = list.filter(function (e) { return isField(e) && !(e instanceof HTMLInputElement && SKIP.test(type(e))) && (sec(e) === key0 || sec(e) === ""); });
    if (list.length > 60) return out({ r: "big" });
    var id = Array.prototype.map.call(crypto.getRandomValues(new Uint8Array(8)), function (b) { return (b < 16 ? "0" : "") + b.toString(16); }).join("");
    var labels = [];
    list.forEach(function (e) { var ls = labelsOf(e); for (var i = 0; ls && i < ls.length; i++) if (labels.indexOf(ls[i]) < 0) labels.push(ls[i]); });
    var st = { id: id, doc: document, root: root, els: list, boxes: list.map(box), shape: list.map(ident), forms: list.map(formOf), labels: labels, bad: false, mo: null };
    // Sticky: records the callback takes are gone from takeRecords, so the callback keeps the verdict.
    st.mo = new MutationObserver(function (rs) { for (var j = 0; j < rs.length; j++) if (relevant(st, rs[j])) st.bad = true; });
    var how = { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ATTRS };
    st.mo.observe(root, how);
    labels.forEach(function (l) { if (!contains.call(root, l)) st.mo.observe(l, how); });
    // Fields tied to the form by form= but placed outside it.
    list.forEach(function (e) { if (!contains.call(root, e)) st.mo.observe(e, how); });
    slot.s = st;
    return out({ r: "ok", key: id, fields: list.map(describe) });
  }
  if (OP !== "fill") return out({ r: "origin" });
  var s = slot.s;
  if (!s || s.id !== KEY || typeof KEY !== "string" || s.doc !== document || !Array.isArray(PLAN)) { drop(); return out({ r: "changed", filled: [] }); }
  // A relevant change since the scan (sticky: once seen, always seen).
  function changed() {
    var rs = s.mo.takeRecords();
    for (var j = 0; j < rs.length; j++) if (relevant(s, rs[j])) s.bad = true;
    return s.bad;
  }
  function still(i) {
    var e = s.els[i], b = box(e), b0 = s.boxes[i];
    var inside = contains.call(s.root, e) || (s.root instanceof HTMLFormElement && formOf(e) === s.root);
    return connected.call(e) && owner.call(e) === s.doc && inside && ident(e) === s.shape[i] && (!BIND || formOf(e) === s.forms[i]) && b.every(function (v, k) { return Math.abs(v - b0[k]) <= 1; }) && visible(e);
  }
  var done = [];
  var plan = PLAN.filter(function (p) { return p && typeof p.i === "number" && p.i >= 0 && p.i < s.els.length && typeof p.v === "string"; }).sort(function (x, y) { return x.i - y.i; });
  if (plan.length !== PLAN.length || changed() || !plan.every(function (p) { return still(p.i); })) { drop(); return out({ r: "changed", filled: [] }); }
  // Marks first: from here on, Claude's reads hide these fields whatever the page does.
  plan.forEach(function (p) { WeakSet.prototype.add.call(window.__ironFilled, s.els[p.i]); });
  var stop = false;
  for (var q = 0; q < plan.length && !stop; q++) {
    var p = plan[q], e = s.els[p.i];
    if (changed() || !still(p.i) || valueOf(e) !== "") { stop = true; break; }
    if (e instanceof HTMLSelectElement) {
      var os = get(S, "options").call(e), o = os[p.o];
      if (!o || get(HTMLOptionElement.prototype, "value").call(o) !== p.ov || get(HTMLOptionElement.prototype, "text").call(o).slice(0, 60) !== p.ot) { stop = true; break; }
      Object.getOwnPropertyDescriptor(S, "selectedIndex").set.call(e, p.o);
    } else if (e instanceof HTMLTextAreaElement) {
      Object.getOwnPropertyDescriptor(T, "value").set.call(e, p.v);
    } else {
      Object.getOwnPropertyDescriptor(I, "value").set.call(e, p.v);
    }
    e.dispatchEvent(new Event("input", { bubbles: true }));
    e.dispatchEvent(new Event("change", { bubbles: true }));
    done.push(p.i);
  }
  drop();
  return out({ r: stop ? "stopped" : "done", filled: done });
})
