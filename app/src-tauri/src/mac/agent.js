// Iron's agent script (Phase 3 step 4). It runs only in the private world "iron-bridge", and only
// when Claude calls a page tool (read_page, find, get_page_text, scroll, the actions; mac/channel.rs `agent_run`). Normal page loads never run
// it. The page cannot see this world: the ids below live in a WeakMap here, never in the page's
// DOM or window. Rust treats every string in the answer as untrusted page content.
// NAV is the page's navigation number. OP is "read" or "scroll". A is the arguments object.
// The answer is one JSON string (Rust's cap is on its length).
(function (NAV, OP, A) {
  // State of this page in this world. A new page (new NAV) starts fresh, so old ids are gone.
  var S = window.__ironAgent;
  if (!S || S.nav !== NAV) S = window.__ironAgent = { nav: NAV, ids: new WeakMap(), refs: new Map(), next: 1 };
  if (window.__ironUp && OP !== "upchunk" && OP !== "fire") window.__ironUp.parts = {};
  var LIMIT = 3000, t0 = performance.now(); // ms. The walks stop on their own, well under Rust's 5 s.
  function late() { return performance.now() - t0 > LIMIT; }
  // Strings are cut, then made well formed (a lone surrogate would break Rust's JSON parser).
  function W(s, n) { return String(s == null ? "" : s).slice(0, n).toWellFormed(); }
  // checkVisibility drops text and controls hidden by CSS (display, visibility, opacity, content-visibility).
  function shown(el) {
    try { return typeof el.checkVisibility !== "function" || el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }); } catch (e) { return true; }
  }
  // CSS-hidden, hidden and aria-hidden text never reaches Claude (a page can hide orders there):
  // script and the like, the hidden attribute, aria-hidden, and CSS (display, visibility, opacity).
  // A display:contents element has no box, so checkVisibility says no; it counts as shown when it
  // is visible and its nearest boxed parent is shown, so the real content under it is kept. A.nocontents: selftest control (the old rule).
  var TSKIP = { script: 1, style: 1, noscript: 1, template: 1, svg: 1, object: 1, head: 1, meta: 1, link: 1 };
  function gone(n) {
    if (TSKIP[n.localName] || n.hidden || n.getAttribute("aria-hidden") === "true") return true;
    if (shown(n)) return suppressed(n);
    if (A.nocontents) return true;
    var cs = getComputedStyle(n);
    return cs.display !== "contents" || cs.visibility !== "visible" || (!!n.parentElement && gone(n.parentElement));
  }
  // Text that checkVisibility calls shown but nobody can see: clipped to nothing (clip-path inset of
  // 50% or more, a circle of 0, clip: rect with no area on a positioned box), font-size 0, or a box
  // of zero width or height that clips what overflows (not the body or the root: a page whose content
  // is all positioned can have a zero-height body). Opacity 0 is checkVisibility's own. Not done:
  // transparent colour (gradient headings use it with background-clip: text). A guard, not a
  // boundary: visible page text is untrusted too. A.nosupp: selftest control (no check).
  // The inline-block gap trick: font-size 0 on a row whose children set their own size (shown).
  function sizedKid(n) {
    for (var c = n.firstElementChild, k = 0; c && k < 50; c = c.nextElementSibling, k++) if (parseFloat(getComputedStyle(c).fontSize) > 0) return true;
    return false;
  }
  function suppressed(n) {
    if (A.nosupp) return false;
    var cs = getComputedStyle(n);
    if (parseFloat(cs.fontSize) === 0 && !sizedKid(n)) return true;
    var cp = cs.clipPath || "";
    var ins = /^inset\(\s*([\d.]+)%/.exec(cp);
    if ((ins && parseFloat(ins[1]) >= 50) || /^circle\(\s*0(px|%)?[\s)]/.test(cp)) return true;
    if (cs.position === "absolute" || cs.position === "fixed") {
      var m = /^rect\(([^)]*)\)/.exec(cs.clip || "");
      if (m) {
        var r = m[1].split(/[\s,]+/).map(parseFloat);
        if (r.length === 4 && r.every(function (x) { return x === x; }) && (r[2] <= r[0] || r[1] <= r[3])) return true;
      }
    }
    if (n !== document.body && n !== document.documentElement && (cs.overflowX !== "visible" || cs.overflowY !== "visible")) {
      var b = n.getBoundingClientRect();
      if (b.width === 0 || b.height === 0) return true;
    }
    return false;
  }

  // The same, for an element a walk starts at (a label, a ref_id): a hidden or aria-hidden parent
  // hides it too (CSS parents are already in checkVisibility). A.nohide: selftest control (no check).
  function hiddenAt(el) {
    if (A.nohide) return false;
    var p = el.parentElement;
    return gone(el) || (!!p && !!p.closest('[hidden],[aria-hidden="true"]'));
  }

  // The secret-field rule, the same as agent_tools.rs `is_secret_field` (Rust sends its word lists in
  // A.sw and A.sp, so there is one list). Used here only to keep secret controls out of the text,
  // the names and the screenshot; Rust still hides their values.
  var SW = A.sw || [], SP = A.sp || [];
  // Marked fields stay secret whatever type the page gives them later ("show password", a button):
  // the fields Iron filled a password or a code into (mac/fill.js), and the inputs this world has seen
  // as type=password on this page (a sweep at every run, then a watch on type changes). Both sets
  // live in this world only. A.nomark, A.noseen, A.nobutton, A.noframes: selftest controls only.
  var FILLED = A.nomark ? null : window.__ironFilled;
  if (!window.__ironSeen) Object.defineProperty(window, "__ironSeen", { value: { els: new WeakSet(), docs: new WeakSet() } });
  var SEEN = A.noseen ? null : window.__ironSeen;
  function marked(el) { return (!!FILLED && WeakSet.prototype.has.call(FILLED, el)) || (!!SEEN && WeakSet.prototype.has.call(SEEN.els, el)); }
  // Every input that is type=password now is marked, and from now on one that stops being one is
  // marked as it changes (a password typed by hand, then shown by the site's eye button). A page
  // that switches before Iron's first run on it is not caught: a known limit.
  function sweep(doc) {
    if (!SEEN || !doc) return;
    var add = function (e) { WeakSet.prototype.add.call(SEEN.els, e); };
    var p = doc.querySelectorAll("input[type=password]");
    for (var i = 0; i < p.length && i < 2000; i++) add(p[i]);
    if (WeakSet.prototype.has.call(SEEN.docs, doc)) return;
    WeakSet.prototype.add.call(SEEN.docs, doc);
    new MutationObserver(function (rs) {
      for (var j = 0; j < rs.length; j++) if (String(rs[j].oldValue || "").toLowerCase() === "password") add(rs[j].target);
    }).observe(doc, { subtree: true, attributes: true, attributeFilter: ["type"], attributeOldValue: true });
  }
  sweep(document);
  // An input's type as the secret rules see it: "password" for a marked field.
  function typeOf(el) { return marked(el) ? "password" : W(String(el.type).toLowerCase(), 20); }
  // The same split as risk.rs `words`: humps, and between letters and digits ("CVC2" is cvc, 2).
  function words(s) { return String(s || "").replace(/([a-z0-9])([A-Z])/g, "$1 $2").replace(/([a-zA-Z])([0-9])/g, "$1 $2").replace(/([0-9])([a-zA-Z])/g, "$1 $2").toLowerCase().split(/[^a-z0-9]+/).filter(Boolean); }
  function secretRule(type, ac, name, id) {
    if (/^password$/i.test(type)) return true;
    if (String(ac || "").toLowerCase().split(/\s+/).some(function (t) { return t.indexOf("cc-") === 0 || t === "one-time-code" || /-password$/.test(t); })) return true;
    return [name, id].some(function (n) {
      var w = words(n), j = w.join("");
      return w.some(function (x) { return SW.indexOf(x) >= 0; }) || SP.some(function (p) { return j.indexOf(p) >= 0; });
    });
  }
  // A form control (field, select, editable box) that looks secret. Its whole subtree is kept out of
  // the page text and out of every name, so a card number in an editable box or a selected option
  // of an expiry select never reaches Claude.
  function secretCtl(el) {
    if (marked(el)) return true;
    var t = el.localName;
    if (t !== "input" && t !== "textarea" && t !== "select" && !el.hasAttribute("contenteditable") && !/^(textbox|combobox|searchbox|spinbutton)$/.test(el.getAttribute("role") || "")) return false;
    return secretRule(t === "input" ? el.type : "", el.getAttribute("autocomplete"), el.getAttribute("name"), el.id);
  }

  // Is this element, or anything above it, a secret control? (An option in a secret select, a
  // button or label text inside a secret editable box.)
  function inSecret(el) {
    for (var e = el; e; e = e.parentElement) if (secretCtl(e)) return true;
    return false;
  }

  // The same bounded walk as channel.js "text" (not innerText, which builds the whole text first),
  // plus the CSS-hidden skip. Stops at max characters, 50,000 visited nodes, or the time limit.
  // `from`: the element to read (get_page_text's article), else the whole body.
  function pageText(max, from) {
    var BUDGET = 50000, seen = 0, out = "", STOP = {};
    var SKIP = { script: 1, style: 1, noscript: 1, template: 1, svg: 1, iframe: 1, object: 1, head: 1, textarea: 1 };
    var BLOCK = { p: 1, div: 1, li: 1, tr: 1, br: 1, h1: 1, h2: 1, h3: 1, h4: 1, h5: 1, h6: 1, section: 1, article: 1, blockquote: 1, pre: 1, table: 1, ul: 1, ol: 1 };
    var root = from || document.body || document.documentElement;
    if (!root) return { text: "", trunc: false };
    var tw = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
      acceptNode: function (n) {
        if (++seen > BUDGET || ((seen & 255) === 0 && late())) throw STOP;
        if (n.nodeType !== 1) return NodeFilter.FILTER_ACCEPT;
        return SKIP[n.localName] || gone(n) || secretCtl(n) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
      },
    });
    var trunc = false;
    try {
      for (var n = tw.nextNode(); n; n = tw.nextNode()) {
        if (out.length >= max) { trunc = true; break; }
        // Only the part we can use is read, so a 50 MB text node is never copied whole.
        if (n.nodeType === 3) out += n.substringData(0, Math.min(n.length, 3 * (max - out.length))).replace(/\s+/g, " ");
        else if (BLOCK[n.localName]) out += "\n";
      }
    } catch (e) {
      if (e !== STOP) throw e;
      trunc = true;
    }
    return { text: W(out, max), trunc: trunc };
  }

  // A short text of an element (labels, button text): at most 120 nodes, max characters, never from
  // a secret control (nor from one inside it), never hidden text (`gone`, `hiddenAt`).
  function textOf(el, max) {
    var at = el.nodeType === 1 ? el : el.parentElement;
    if (!at || inSecret(at) || hiddenAt(at)) return "";
    var tw = document.createTreeWalker(el, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
      acceptNode: function (n) { return n.nodeType === 1 && (secretCtl(n) || (!A.nohide && gone(n))) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT; },
    }), out = "", k = 0;
    for (var n = tw.nextNode(); n && k++ < 120 && out.length < max; n = tw.nextNode()) if (n.nodeType === 3) out += n.substringData(0, 400) + " ";
    return out.replace(/\s+/g, " ").trim().slice(0, max);
  }

  var ROLES = { button: 1, link: 1, checkbox: 1, radio: 1, tab: 1, menuitem: 1, switch: 1, option: 1, combobox: 1, textbox: 1, searchbox: 1, slider: 1, spinbutton: 1 };
  var INPUT = { checkbox: "checkbox", radio: "radio", range: "slider", number: "spinbutton", search: "searchbox", button: "button", submit: "button", reset: "button", image: "button", file: "button" };
  var SEL = "a[href],button,input:not([type=hidden]),select,textarea,summary,[role],[contenteditable]";

  function roleOf(el) {
    var r = (el.getAttribute("role") || "").trim().toLowerCase().split(/\s+/)[0];
    if (ROLES[r]) return r;
    switch (el.localName) {
      case "a": return el.hasAttribute("href") ? "link" : "";
      case "button": case "summary": return "button";
      case "select": return "combobox";
      case "textarea": return "textbox";
      case "input": return INPUT[el.type] || "textbox";
    }
    var ce = el.getAttribute("contenteditable");
    return ce !== null && ce.toLowerCase() !== "false" ? "textbox" : "";
  }

  function nameOf(el) {
    var s = el.getAttribute("aria-label");
    if (!s) {
      var by = el.getAttribute("aria-labelledby");
      if (by) s = by.split(/\s+/).slice(0, 5).map(function (id) { var e = document.getElementById(id); return e ? textOf(e, 100) : ""; }).join(" ");
    }
    if (!s && el.labels && el.labels.length) s = textOf(el.labels[0], 100);
    // A marked field never names itself by its value, whatever its type now.
    if (!s && el.localName === "input") s = marked(el) && !A.nobutton ? "" : /^(button|submit|reset)$/.test(el.type) ? el.value : el.type === "image" ? el.alt : "";
    // Never the text of a field (a textarea's text, a select's options, an editable box): that is its value.
    if (!s && !/^(textarea|select|input)$/.test(el.localName) && !el.isContentEditable) s = textOf(el, 100);
    if (!s) s = el.getAttribute("title") || el.getAttribute("placeholder") || el.getAttribute("alt") || "";
    return W(String(s).trim(), 100);
  }

  // The raw value of a field. Rust decides if it is secret and hides it; it never reaches Claude as is.
  function valueOf(el) {
    var t = el.localName;
    if (t === "textarea") return W(el.value, 200);
    if (t === "select") return el.selectedOptions && el.selectedOptions[0] ? W(el.selectedOptions[0].text, 200) : "";
    // A marked field's value goes to Rust whatever its type (Rust shows "[hidden]" or "").
    if (t === "input") return /^(checkbox|radio|button|submit|reset|image|file)$/.test(el.type) && !marked(el) ? "" : W(el.value, 200);
    return el.isContentEditable ? W(textOf(el, 200), 200) : "";
  }

  // A list's first 20 option texts (form_input picks one by its text or value). Never for a secret
  // list. A hidden option (the hidden attribute, aria-hidden, or display none or visibility hidden,
  // on it or its group) is left out, as for any text. Options of a closed list have no box, so
  // checkVisibility (and `gone`) cannot judge them.
  function optHidden(o) {
    for (var e = o; e && e.localName !== "select"; e = e.parentElement) {
      if (e.hidden || e.getAttribute("aria-hidden") === "true") return true;
      var cs = getComputedStyle(e);
      if (cs.display === "none" || cs.visibility !== "visible") return true;
    }
    return false;
  }
  function optionsOf(el) {
    var o = el.options, out = [];
    for (var i = 0; o && i < o.length && out.length < 20 && i < 5000; i++) if (A.nohide || !optHidden(o[i])) out.push(W(String(o[i].text).replace(/\s+/g, " ").trim(), 60));
    return out;
  }
  // The option form_input asked for: its value exactly, else its text (spaces folded, any case).
  function optionIndex(el, want) {
    var o = el.options, w = String(want), lw = w.replace(/\s+/g, " ").trim().toLowerCase();
    for (var i = 0; o && i < o.length && i < 5000; i++) if (!o[i].disabled && o[i].value === w) return i;
    for (var j = 0; o && j < o.length && j < 5000; j++) if (!o[j].disabled && String(o[j].text).replace(/\s+/g, " ").trim().toLowerCase() === lw) return j;
    return -1;
  }

  // Ids are numbers that are never reused on a page. At most about 20,000 are alive: past 15,000, a
  // read starts the maps over (old ids then say "gone"), with no scan. A read makes at most 4,000, so
  // the ids in one answer always stay good.
  function fresh() { if (S.refs.size > 15000) { S.ids = new WeakMap(); S.refs = new Map(); } }
  function idOf(el) {
    var id = S.ids.get(el);
    if (!id) {
      id = S.next++;
      S.ids.set(el, id);
      S.refs.set(id, new WeakRef(el));
    }
    return id;
  }

  // Controls in document order. `view`: only those on screen. A tree walk with hard limits: 50,000
  // nodes visited, 5,000 candidates, `limit` results, 3 seconds. Nothing is collected up front.
  function controls(limit, view) {
    var root = document.body || document.documentElement, out = [], vw = innerWidth, vh = innerHeight, memo = new Map();
    if (!root) return out;
    fresh();
    t0 = performance.now();
    var tw = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT), seen = 0, cand = 0, secretRoot = null;
    for (var el = tw.nextNode(); el && out.length < limit && seen++ < 50000 && cand < 5000; el = tw.nextNode()) {
      if ((seen & 255) === 0 && late()) break;
      // Everything inside a secret control is skipped (the control itself is listed, its value hidden).
      if (secretRoot && secretRoot.contains(el)) continue;
      secretRoot = null;
      if (secretCtl(el)) secretRoot = el;
      if (!el.matches(SEL)) continue;
      cand++;
      var role = roleOf(el);
      // A file field is listed even when hidden: upload widgets hide it behind a styled button.
      var fileField = el.localName === "input" && el.type === "file";
      if (!role || (!shown(el) && !fileField)) continue;
      var b = el.getBoundingClientRect();
      if (b.width <= 0 && b.height <= 0 && !fileField) continue;
      var inView = A.oldinview ? b.bottom > 0 && b.right > 0 && b.top < vh && b.left < vw : onScreen(el, b, memo);
      if (view && !inView && !fileField) continue;
      out.push(ctl(el, role, inView));
    }
    return out;
  }
  // One control as Rust reads it (agent_tools.rs `RawEl`). Its value is raw: Rust hides secret ones.
  function ctl(el, role, inView) {
    var t = el.localName, checked = null;
    if (t === "input" && (el.type === "checkbox" || el.type === "radio")) checked = !!el.checked;
    else if (el.hasAttribute("aria-checked")) checked = el.getAttribute("aria-checked") === "true";
    return {
      i: idOf(el), r: role, n: nameOf(el), v: valueOf(el),
      t: t === "input" ? typeOf(el) : "", a: W(el.getAttribute("autocomplete"), 40),
      nm: W(el.getAttribute("name"), 60), d: W(el.id, 60), s: marked(el),
      h: t === "a" && typeof el.href === "string" ? W(el.href, 2000) : "",
      x: el.disabled === true || el.getAttribute("aria-disabled") === "true", c: checked, w: inView,
      o: t === "select" && !secretCtl(el) ? optionsOf(el) : [],
    };
  }

  // ---- CiC round 3: read_page's tree and find ----
  // A node is a control (`ctl`, with its role) or a part of the page: a landmark, heading, list,
  // table, paragraph, image or frame, or a bit of text no node above already names. Other elements
  // (plain divs, spans) are not shown, but what is inside them is. CSS-hidden elements are skipped
  // with everything inside them (a file field is kept: upload widgets hide it), and so is the inside
  // of a secret control (the control is listed; Rust hides its value).
  var PART = { h1: "heading", h2: "heading", h3: "heading", h4: "heading", h5: "heading", h6: "heading", img: "img", nav: "navigation", main: "main", header: "banner", footer: "contentinfo", aside: "complementary", form: "form", dialog: "dialog", section: "region", article: "article", ul: "list", ol: "list", li: "listitem", table: "table", tr: "row", td: "cell", th: "columnheader", p: "paragraph", iframe: "iframe", frame: "iframe" };
  var AROLE = { heading: 1, img: 1, navigation: 1, main: 1, banner: 1, contentinfo: 1, complementary: 1, form: 1, dialog: 1, alertdialog: 1, region: 1, article: 1, list: 1, listitem: 1, table: 1, row: 1, cell: 1, columnheader: 1, rowheader: 1, paragraph: 1, alert: 1, status: 1, menu: 1, menubar: 1, tablist: 1, tabpanel: 1, toolbar: 1, group: 1, grid: 1, gridcell: 1, tree: 1, treeitem: 1, search: 1, figure: 1 };
  // Parts named by their content: the text inside them is their name, not listed again below them.
  var NAMED = { heading: 1, paragraph: 1, listitem: 1, cell: 1, columnheader: 1, rowheader: 1, gridcell: 1, treeitem: 1, img: 1 };
  function partOf(el) {
    var r = (el.getAttribute("role") || "").trim().toLowerCase().split(/\s+/)[0];
    return AROLE[r] ? r : PART[el.localName] || "";
  }
  function partName(el, r) {
    if (r === "iframe") { try { var u = new URL(el.getAttribute("src") || "", location.href); return /^https?:$/.test(u.protocol) ? W(u.host, 100) : ""; } catch (e) { return ""; } }
    if (NAMED[r]) return nameOf(el);
    var s = el.getAttribute("aria-label") || "", by = el.getAttribute("aria-labelledby");
    if (!s && by) s = by.split(/\s+/).slice(0, 5).map(function (id) { var e = document.getElementById(id); return e ? textOf(e, 100) : ""; }).join(" ");
    return W(String(s || el.getAttribute("title") || "").trim(), 100);
  }
  // The text directly in an element (not in its children), for a bit of text.
  function ownText(el) {
    var s = "";
    for (var n = el.firstChild; n && s.length < 400; n = n.nextSibling) if (n.nodeType === 3) s += n.substringData(0, 400) + " ";
    return W(s.replace(/\s+/g, " ").trim(), 200);
  }
  // The nodes from `root` down, depth first, in page order. `all` false: controls only, flat. A node
  // at depth `depth` or more is not shown, nor anything inside it. Limits: 50,000 elements visited,
  // 4,000 nodes, about 200,000 characters of answer, 3 s; past one, `more` is set. The walk keeps one
  // frame per level (the next sibling to look at), so a node with a million children costs nothing extra.
  function tree(root, all, depth) {
    var out = [], size = 0, seen = 0, more = false, memo = new Map();
    fresh();
    t0 = performance.now();
    var stack = [], el = root, k = 0, named = false;
    for (;;) {
      if (el) {
        if (++seen > 50000 || ((seen & 255) === 0 && late()) || out.length >= 4000 || size > 200000) { more = true; break; }
        var go = visit(el, k, named);
        if (go && el.firstElementChild) stack.push({ n: el.firstElementChild, k: go.k, named: go.named });
      }
      var f = stack[stack.length - 1];
      if (!f) break;
      el = f.n;
      if (!el) { stack.pop(); continue; }
      f.n = el.nextElementSibling;
      k = f.k;
      named = f.named;
    }
    return { els: out, more: more };
    // One element: its node if it is one, and how its children are walked (null: not at all).
    function visit(el, k, named) {
      var t = el.localName;
      if (TSKIP[t] || k >= depth) return null;
      var role = roleOf(el), file = t === "input" && el.type === "file";
      // A ref_id root is checked too, with its parents (the body as root is not: it is the page).
      if (!file && (el !== root ? gone(el) : !!A.root && hiddenAt(el))) return null;
      var node = null;
      if (role) {
        var b = el.getBoundingClientRect();
        node = ctl(el, role, onScreen(el, b, memo));
      } else if (all) {
        var part = partOf(el), own = part || named ? "" : ownText(el);
        if (part) node = { i: idOf(el), r: part, n: partName(el, part) };
        else if (own) node = { i: idOf(el), r: "generic", n: own };
      }
      if (node) {
        node.k = all ? k : 0;
        out.push(node);
        size += JSON.stringify(node).length;
      }
      // Nothing inside a secret control, a frame (another document), a text box or a list.
      if (secretCtl(el) || t === "iframe" || t === "frame" || t === "textarea" || t === "select") return null;
      return { k: node && all ? k + 1 : k, named: named || (!!node && (!!role || !!NAMED[node.r])) };
    }
  }

  // The on-screen boxes of secret fields that hold something, for the screenshot (Rust paints them
  // over). ok is false if there are too many to be sure (the screenshot is then refused). A marked
  // field is masked whatever its type. Frames: a same-origin frame is walked the same way (its
  // fields' boxes moved to the top page's place); another site's frame is not walked.
  function rects() {
    var out = [], ok = true, vw = innerWidth, vh = innerHeight, seen = 0, hits = 0;
    t0 = performance.now();
    function push(x, y, w, h) {
      if (w <= 0 || h <= 0 || y + h <= 0 || x + w <= 0 || y >= vh || x >= vw) return;
      if (out.length >= 200) { ok = false; return; }
      out.push([x, y, w, h]);
    }
    // One bounded walk over every element of `doc` (and of the frames in it, at most 3 deep), with
    // the same classifier as the text and the names. Over 300,000 elements, or over time: not sure.
    function walk(doc, dx, dy, depth) {
      var tw = doc.createTreeWalker(doc.documentElement, NodeFilter.SHOW_ELEMENT);
      for (var el = tw.currentNode; el && ok; el = tw.nextNode()) {
        if (++seen > 300000 || ((seen & 255) === 0 && late())) { ok = false; break; }
        var t = el.localName;
        if ((t === "iframe" || t === "frame") && !A.noframes) {
          // Another site's frame is not walked: Iron fills only the top frame, and a field there
          // that Iron never saw is the accepted limit (masking it would hide every embed).
          var inner = null;
          try { inner = el.contentDocument; } catch (e) { inner = null; }
          if (!inner || !inner.documentElement || !shown(el)) continue;
          var fb = el.getBoundingClientRect(), n0 = out.length, h0 = hits;
          sweep(inner);
          if (depth < 3) walk(inner, dx + fb.left + el.clientLeft, dy + fb.top + el.clientTop, depth + 1);
          // A frame drawn at another size than its content (a transform, zoom or padding, on it or
          // above it) would move the boxes off the fields: it is masked whole if it holds one. Too
          // deep to walk: masked whole.
          if (depth >= 3 || (hits > h0 && !plainBox(el, fb) && !A.nooffset)) {
            out.length = n0;
            push(dx + fb.left, dy + fb.top, fb.width, fb.height);
          }
          continue;
        }
        if (!secretCtl(el)) continue;
        var has = marked(el) && !A.nobutton ? true : t === "select" || (t === "input" ? !/^(button|submit|reset|image|checkbox|radio|file|hidden)$/.test(el.type) && el.value !== "" : t === "textarea" ? el.value !== "" : !!el.firstChild);
        if (!has || !shown(el)) continue;
        hits++; // counted before the screen check: a box mapped wrong may fall off screen
        var b = el.getBoundingClientRect();
        push(dx + b.left, dy + b.top, b.width, b.height);
      }
    }
    // Is the frame drawn at its own size (rendered box = content plus borders, within 1 px, and
    // no padding)? Then its content's boxes map by a plain shift.
    function plainBox(el, fb) {
      var cs = getComputedStyle(el), px = function (v) { return parseFloat(v) || 0; };
      var w = el.clientWidth + px(cs.borderLeftWidth) + px(cs.borderRightWidth), h = el.clientHeight + px(cs.borderTopWidth) + px(cs.borderBottomWidth);
      var pad = px(cs.paddingLeft) + px(cs.paddingTop) + px(cs.paddingRight) + px(cs.paddingBottom);
      if (pad !== 0 || Math.abs(fb.width - w) > 1 || Math.abs(fb.height - h) > 1) return false;
      // Same size is no proof (rotate(180deg) keeps it): any transform on the frame or above it is not plain.
      for (var a = el; a && a.nodeType === 1; a = a.parentElement) {
        var s = a === el ? cs : getComputedStyle(a);
        if ((s.transform && s.transform !== "none") || (s.rotate && s.rotate !== "none") || (s.scale && s.scale !== "none") || (s.zoom && s.zoom !== "1" && s.zoom !== "normal")) return false;
      }
      return true;
    }
    walk(document, 0, 0, 0);
    return { ok: ok, w: vw, h: vh, r: out };
  }

  function focus() {
    var f = document.activeElement;
    return (f && S.ids.get(f)) || null;
  }

  var scroll = function () { return { y: Math.round(scrollY), h: document.documentElement.scrollHeight, vh: innerHeight }; };

  // ---- step 5: risk facts for click and type, and the state after ----
  // Rust decides from these (risk.rs); nothing here goes to Claude except the name in "covered".
  // Form properties can be clobbered by the page (<input name="action"> replaces form.action), so
  // forms are read only through Element.prototype methods, which are this world's own.
  var EP = Element.prototype;
  // An element of a frame's document has its own realm's prototype; a call through this world's can
  // answer null there (seen in a headless browser), so it reads its own (payLook walks frames).
  function attr(el, n) { var v = EP.getAttribute.call(el, n); if (v == null && el.ownerDocument !== document) v = el.getAttribute(n); return v || ""; }
  function inForm(f, sel) { return EP.querySelectorAll.call(f, sel); }
  function abs(u) { try { var x = new URL(u, location.href); return /^https?:$/.test(x.protocol) ? W(x.href, 2000) : ""; } catch (e) { return ""; } }
  function hostOf(u) { try { var x = new URL(u, location.href); return /^https?:$/.test(x.protocol) ? x.hostname : ""; } catch (e) { return ""; } }
  // The payment provider hosts (Rust's list in A.pay) among the page's frames, scripts and loaded
  // resources. Only matches come back, so a page with many hosts cannot push one out.
  function pageHosts() {
    var pay = A.pay || [], seen = {}, out = [];
    function add(h) {
      if (!h || seen[h]) return;
      seen[h] = 1;
      for (var k = 0; k < pay.length; k++) if (h === pay[k] || h.slice(-pay[k].length - 1) === "." + pay[k]) { out.push(W(h, 100)); return; }
    }
    var f = document.querySelectorAll("iframe[src],frame[src],script[src]");
    for (var i = 0; i < f.length && i < 5000 && out.length < 20; i++) add(hostOf(f[i].getAttribute("src")));
    var r = performance.getEntriesByType("resource");
    for (var j = 0; j < r.length && j < 5000 && out.length < 20; j++) add(hostOf(r[j].name));
    return out;
  }
  // The payment provider hosts (A.pay) of the page's visible frames (round 3): a card or wallet box
  // the user can see. Rust keeps only card-box providers.
  function payFrames() {
    var pay = A.pay || [], out = [];
    var f = document.querySelectorAll("iframe[src],frame[src]");
    for (var i = 0; i < f.length && i < 500 && out.length < 10; i++) {
      var h = hostOf(f[i].getAttribute("src")), r = f[i].getBoundingClientRect();
      if (!h || r.width < 20 || r.height < 10) continue;
      for (var k = 0; k < pay.length; k++) if (h === pay[k] || h.slice(-pay[k].length - 1) === "." + pay[k]) { out.push(W(h, 100)); break; }
    }
    return out;
  }
  function filled(el) {
    var t = el.localName;
    if (t === "input") return /^(checkbox|radio)$/.test(el.type) ? el.checked : !/^(button|submit|reset|image|hidden|file)$/.test(el.type) && el.value !== "";
    if (t === "textarea") return el.value !== "";
    if (t === "select") return el.selectedIndex > 0;
    return el.isContentEditable && !!(el.textContent || "").trim();
  }
  // What a field is labelled: its label elements, aria-label, aria-labelledby, placeholder, title,
  // and the text just before it when there is no label element.
  function labelOf(el) {
    var out = [attr(el, "aria-label"), attr(el, "placeholder"), attr(el, "title")];
    var by = attr(el, "aria-labelledby");
    if (by) by.split(/\s+/).slice(0, 5).forEach(function (id) { var e = document.getElementById(id); if (e) out.push(textOf(e, 100)); });
    var ls = el.labels;
    for (var i = 0; ls && i < ls.length && i < 3; i++) out.push(textOf(ls[i], 100));
    var p = el.previousElementSibling;
    if (p && !(ls && ls.length)) out.push(textOf(p, 60));
    return W(out.filter(Boolean).join(" "), 200);
  }
  // A field as Rust's rules see it: never its value, only whether it holds something. `l`: its label
  // (the target and its form's fields only).
  function fieldOf(el, l) {
    return { t: el.localName === "input" ? typeOf(el) : el.localName, a: W(attr(el, "autocomplete"), 60), nm: W(attr(el, "name"), 60), d: W(el.id, 60), im: W(attr(el, "inputmode"), 20), l: l ? labelOf(el) : "", f: filled(el) };
  }
  // Form properties through this world's own HTMLFormElement getters: a page's <input name=method>
  // cannot stand in for them.
  var FP = HTMLFormElement.prototype;
  function formGet(f, n) { try { var d = Object.getOwnPropertyDescriptor(FP, n); return d && d.get ? d.get.call(f) : null; } catch (e) { return null; } }
  function submitter(e) {
    var t = e.localName, ty = String(e.type || "").toLowerCase();
    return (t === "button" && ty === "submit") || (t === "input" && (ty === "submit" || ty === "image"));
  }
  // The button Enter presses: the form's first submit button, in the form's own order.
  function defaultButton(f) {
    var els = formGet(f, "elements");
    for (var i = 0; els && i < els.length && i < 1000; i++) if (submitter(els[i])) return els[i];
    return null;
  }
  function tokensOf(el) {
    var out = [el.id, attr(el, "class"), attr(el, "name")];
    for (var i = 0; i < el.attributes.length && i < 40; i++) {
      var a = el.attributes[i];
      if (a.name.indexOf("data-") === 0) out.push(a.name.slice(5), String(a.value).slice(0, 100));
    }
    return W(out.filter(Boolean).join(" "), 600);
  }
  // tokensOf without what a page restyles on focus, hover and press (class, data-state and the
  // like, 11/12/26): a handler may read any other data-* (a recipient), so those stay bound.
  var UI_STATE = /^data-(state|focus|focused|focus-visible|focus-within|hover|hovered|pressed|active|highlighted)$/;
  function bindOf(el) {
    var out = [el.id, attr(el, "name")];
    for (var i = 0; i < el.attributes.length && i < 40; i++) {
      var a = el.attributes[i];
      if (a.name.indexOf("data-") === 0 && !UI_STATE.test(a.name)) out.push(a.name.slice(5), String(a.value).slice(0, 100));
    }
    return W(out.filter(Boolean).join(" "), 600);
  }
  function iconsOf(el) {
    var out = [attr(el, "title")], q = inForm(el, "img[alt],svg title,[aria-label],[title]");
    for (var i = 0; i < q.length && i < 10; i++) {
      var e = q[i];
      out.push(e.localName === "title" ? e.textContent : e.getAttribute("aria-label") || e.getAttribute("alt") || e.getAttribute("title"));
    }
    return W(out.filter(Boolean).join(" "), 200);
  }
  function isText(el) {
    var t = el.localName;
    // A read-only field takes no typing, and its keys act on the page (Backspace may go back).
    if (el.readOnly === true) return false;
    if (t === "input") return !/^(checkbox|radio|button|submit|reset|image|file|hidden|range|color)$/.test(el.type);
    return t === "textarea" || el.isContentEditable;
  }
  // The box of an element, its center (or the point `pt` Claude named), and what is on top there.
  function where(el, pt) {
    var b = el.getBoundingClientRect(), vw = innerWidth, vh = innerHeight;
    var cx = pt ? pt[0] : b.left + b.width / 2, cy = pt ? pt[1] : b.top + b.height / 2;
    var o = { x: b.left, y: b.top, w: b.width, h: b.height, cx: cx, cy: cy, vw: vw, vh: vh };
    if (!shown(el) || b.width <= 0 || b.height <= 0) { o.hidden = true; return o; }
    if (cx < 0 || cy < 0 || cx >= vw || cy >= vh) { o.hidden = true; return o; }
    var hit = deepAt(cx, cy);
    if (!hit || (hit !== el && !within(el, hit) && hit.control !== el)) {
      // The hit test decides; the clip only names why it missed: a box that cuts the element off
      // (its own scroller) is "not on screen", anything else drawn there covers it.
      var c = clipFor(el, new Map(), 0);
      if (cx < c[0] || cy < c[1] || cx >= c[2] || cy >= c[3]) o.hidden = true;
      else o.covered = hit ? (nameOf(hit) || hit.localName) : "";
    }
    return o;
  }
  // The rectangle [left, top, right, bottom] an element is cut to: the viewport, cut by every
  // ancestor box that clips (overflow other than visible). An absolute box is cut only from its
  // containing block up; a fixed one only by the viewport. Body and root are left out (their
  // overflow can belong to the viewport). `memo`: one Map per walk, ancestor to the rectangle it cuts
  // its children to. shortcut: transforms and contain that change a containing block are not
  // followed (the answer is then the larger rectangle); the hit test stays the authority for clicks.
  function clipFor(el, memo, d) {
    var pos = getComputedStyle(el).position;
    var a = pos === "fixed" || d > 200 ? null : pos === "absolute" ? el.offsetParent : up(el);
    if (!a || a === document.body || a === document.documentElement) return [0, 0, innerWidth, innerHeight];
    var m = memo.get(a);
    if (m) return m;
    var out = clipFor(a, memo, d + 1), cs = getComputedStyle(a);
    // Each axis on its own: hidden, clip, auto and scroll cut; visible does not.
    var cx = cs.overflowX !== "visible", cy = cs.overflowY !== "visible";
    if (cs.display !== "contents" && (cx || cy)) {
      var r = a.getBoundingClientRect();
      out = [cx ? Math.max(out[0], r.left) : out[0], cy ? Math.max(out[1], r.top) : out[1], cx ? Math.min(out[2], r.right) : out[2], cy ? Math.min(out[3], r.bottom) : out[3]];
    }
    memo.set(a, out);
    return out;
  }
  // Is any of box `b` (el's own) inside the part of the screen el can be drawn in?
  function onScreen(el, b, memo) {
    // Off the viewport is off screen: no style reads for the long tail of a page.
    if (!(b.bottom > 0 && b.right > 0 && b.top < innerHeight && b.left < innerWidth)) return false;
    var c = clipFor(el, memo, 0);
    return b.bottom > c[1] && b.right > c[0] && b.top < c[3] && b.left < c[2];
  }
  // What is drawn at a point, inside open shadow roots too (a click lands there, not on the host).
  function deepAt(x, y) {
    var hit = document.elementFromPoint(x, y);
    for (var i = 0; hit && hit.shadowRoot && i < 20; i++) {
      var inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    return hit;
  }
  // Is `n` el or inside it, across shadow roots?
  function within(el, n) {
    for (var i = 0; n && i < 2000; i++) { if (n === el) return true; n = n.parentNode || n.host; }
    return false;
  }
  function up(e) { return e.parentElement || (e.parentNode && e.parentNode.host) || null; }
  // An element that may draw itself from a closed shadow root, which no script can read: a custom
  // element with no open root, or a box that can hold a shadow root and has no children of its own
  // (so what is drawn there is not its own text). shortcut: a guess, WebKit gives no way to see a
  // closed root from outside; an empty styled box asks too.
  var HOSTS = /^(article|aside|blockquote|body|div|footer|h[1-6]|header|main|nav|p|section|span)$/;
  function opaque(el, pt) {
    if (el.shadowRoot || el.isContentEditable) return false;
    var custom = el.localName.indexOf("-") > 0;
    var bare = A.oldopaque ? el.childNodes.length === 0 : !lightDrawn(el);
    if (!custom && !(HOSTS.test(el.localName) && bare && el.getBoundingClientRect().width > 0)) return false;
    if (!pt) return true;
    var at = deepAt(pt[0], pt[1]);
    return at === el || (custom && within(el, at));
  }
  // Is any of el's own children drawn? A closed root with no slot draws none of them, hidden or not.
  // Past 200 children it says no, so a box that big asks.
  function lightDrawn(el) {
    if (el.childNodes.length > 200) return false;
    for (var n = el.firstChild; n; n = n.nextSibling) {
      if (n.nodeType === 1 && n.getClientRects().length) return true;
      if (n.nodeType === 3 && /\S/.test(n.data)) {
        var rg = document.createRange();
        rg.selectNodeContents(n);
        if (rg.getClientRects().length) return true;
      }
    }
    return false;
  }
  // The focused element, inside open shadow roots and same-origin frames. `inFrame` is set when it
  // is inside a frame (frame rules apply), and each frame's keydown and mouseup are counted too.
  var inFrame = false;
  function deepActive() {
    var f = document.activeElement || document.body;
    inFrame = false;
    for (var i = 0; f && i < 20; i++) {
      if (f.shadowRoot && f.shadowRoot.activeElement) { f = f.shadowRoot.activeElement; continue; }
      var d = null;
      try { d = (f.localName === "iframe" || f.localName === "frame") ? f.contentDocument : null; } catch (e) { d = null; }
      if (d && d.activeElement) { count(d.defaultView); inFrame = true; f = d.activeElement; continue; }
      break;
    }
    return f;
  }
  // Count trusted keydowns and mouseups in a window of this page (once per window).
  function count(win) {
    if (!win) return;
    if (!window.__ironKeys) Object.defineProperty(window, "__ironKeys", { value: { n: 0, m: 0, wins: new WeakSet() } });
    var K = window.__ironKeys;
    if (WeakSet.prototype.has.call(K.wins, win)) return;
    WeakSet.prototype.add.call(K.wins, win);
    win.addEventListener("keydown", function (e) { if (e.isTrusted) K.n++; }, true);
    win.addEventListener("mouseup", function (e) { if (e.isTrusted) K.m++; }, true);
  }
  // What is drawn at a page point, through open shadow roots and same-origin frames (at most 10
  // frames, 20 roots each). `blind`: "limit" if a limit stopped the walk, "frame" if it stopped at a
  // frame Iron cannot look into (another site's), else "".
  function pierce(x, y) {
    var d = document, h = null;
    for (var i = 0; i < 10; i++) {
      h = d.elementFromPoint(x, y);
      var j = 0;
      for (; h && h.shadowRoot && j < 20; j++) {
        var n = h.shadowRoot.elementFromPoint(x, y);
        if (!n || n === h) break;
        h = n;
      }
      if (j >= 20) return { el: h, blind: "limit" };
      if (!h || (h.localName !== "iframe" && h.localName !== "frame")) return { el: h, blind: "" };
      var cd = null;
      try { cd = h.contentDocument; } catch (er) { cd = null; }
      if (!cd) return { el: h, blind: "frame" };
      var r = h.getBoundingClientRect();
      x -= r.left + h.clientLeft;
      y -= r.top + h.clientTop;
      d = cd;
    }
    return { el: h, blind: "limit" };
  }
  // Is a list drawn at this page point? Its native click opens a menu that waits for the real
  // mouse. Past the limits Iron cannot tell, so it counts as one.
  function listAt(x, y) {
    var p = pierce(x, y);
    if (p.blind === "limit") return true;
    for (var e = p.el, k = 0; e && e.nodeType === 1 && k < 2000; e = up(e), k++) if (e.localName === "select") return true;
    return false;
  }
  // A file field as upload's bar shows it: its facts (name, label) and what it accepts. Taken at the
  // ask and compared again at the set, so a change to any of them while Ali reads the bar refuses.
  function upFp(el) {
    return JSON.stringify([facts(el), A.noaccept ? "" : String(el.accept)]);
  }
  function facts(el) {
    var t = el.localName, form = el.form || el.closest("form");
    var submit = !!form && submitter(el);
    var action = "", method = "", over = "", fields = [], hid = [], more = false, compose = false, sub = "";
    if (form) {
      // A submit button's formaction and formmethod win; Enter uses the default button's.
      var src = submit ? el : defaultButton(form);
      if (src && !submit) sub = W([nameOf(src), src.localName === "input" && !marked(src) ? src.value : "", tokensOf(src)].join(" "), 300);
      action = abs((src && attr(src, "formaction").trim()) || formGet(form, "action") || location.href);
      method = String((src && attr(src, "formmethod").trim()) || formGet(form, "method") || "get").trim().toLowerCase();
      // The form's own controls, from this world's getter: fields outside it with form="id" count.
      // Past a cap, `more` tells Rust the form was not read whole (with the switch on, a submit asks).
      var ctl = formGet(form, "elements") || [];
      more = ctl.length > 1000;
      for (var i = 0; i < ctl.length && i < 1000; i++) {
        var c = ctl[i], cn = c.localName, ct = String(c.type || "").toLowerCase();
        if (cn === "input" && ct === "hidden") {
          if (attr(c, "name") === "_method") { if (!over && !marked(c)) over = String(c.value).trim().toLowerCase(); continue; }
          // Hidden inputs too: a script can put a code there for the submit to carry.
          if (hid.length < 50) { var h = fieldOf(c); h.f = String(c.value) !== ""; hid.push(h); } else more = true;
          continue;
        }
        if (c !== el && (cn === "textarea" || cn === "select" || (cn === "input" && !/^(button|submit|reset|image)$/.test(ct)))) { if (fields.length < 50) fields.push(fieldOf(c, true)); else more = true; }
      }
      // Editable boxes are not form controls: the ones inside it.
      var eb = inForm(form, "[contenteditable]");
      for (var q = 0; q < eb.length; q++) if (eb[q] !== el) { if (fields.length < 50) fields.push(fieldOf(eb[q], true)); else { more = true; break; } }
    }
    // The target's form, dialog or section: its text (an amount near a total) and a filled text box.
    var box = form || el.closest("dialog,[role=dialog],section,article,aside,main") || el.parentElement;
    if (box) {
      var eds = inForm(box, "textarea,[contenteditable]");
      for (var j = 0; j < eds.length && j < 50 && !compose; j++) compose = eds[j] !== el && filled(eds[j]);
    }
    var pf = pageFields().f;
    var ce = el.isContentEditable === true;
    return {
      tag: t, me: fieldOf(el, true), role: roleOf(el), name: nameOf(el), icons: iconsOf(el),
      // The visible text too: an aria-label ("Details") can hide what the button shows ("Pay $40").
      // Never a field's text (that is its value).
      text: !/^(textarea|select|input)$/.test(t) && !ce ? textOf(el, 100) : "",
      value: t === "input" && /^(button|submit|reset)$/.test(el.type) && !marked(el) ? W(el.value, 100) : "",
      tokens: tokensOf(el), bind: bindOf(el), href: t === "a" ? abs(attr(el, "href")) : (t === "iframe" || t === "frame") ? abs(attr(el, "src")) : "",
      editable: t === "textarea" || ce, field: t === "select" || (t === "input" && !/^(button|submit|reset|image)$/.test(el.type)) || t === "textarea" || ce,
      submit: submit, in_form: !!form, action: action, method: method, override_method: W(over, 20), submitter: sub,
      fields: fields, hidden: hid, more: more, compose: compose, nearby: box ? textOf(box, 2000) : "",
      hosts: pageHosts(), pay_frames: payFrames(), apple_pay: applePay(), page_fields: pf,
    };
  }
  var APPLE_PAY = "apple-pay-button,.apple-pay-button,[class*=apple-pay],[data-apple-pay]";
  function applePay() { return !!document.querySelector(APPLE_PAY); }
  // The page's inputs (at most 300), to find card fields; `more` if it has more.
  function pageFields() {
    var pf = [], ins = document.getElementsByTagName("input"), more = false;
    for (var k = 0; k < ins.length; k++) if (ins[k].type !== "hidden") { if (pf.length >= 300) { more = true; break; } pf.push(fieldOf(ins[k])); }
    return { f: pf, more: more };
  }
  // Lower case, Arabic letters made comparable as risk.rs `ar` does, and only letters and digits kept.
  function plain(s) {
    return String(s).toLowerCase().replace(/[\u064B-\u0652\u0640\u0670]/g, "").replace(/[\u0623\u0625\u0622\u0671]/g, "\u0627").replace(/\u0649/g, "\u064A").replace(/\u0629/g, "\u0647").replace(/[^\p{L}\p{N}]/gu, "");
  }
  // A script's payment look (Rust's risk.rs `PayLook`, `script_pays`): payment provider hosts (A.pay)
  // of frames, scripts and loaded resources, Apple Pay, the inputs, and the labels of buttons, links
  // and submit inputs that hold a purchase word piece (A.buy; Rust checks them by whole words). It
  // walks the document, its open shadow roots and its same-origin frames, 3 deep. `opaque`: a frame
  // it could not look into that a page script could still reach (`unseen`). `more`: a list was cut or
  // time ran out.
  function payLook() {
    var pay = A.pay || [], hints = (A.buy || []).map(plain).filter(Boolean), seenH = {}, seenB = {}, n = 0;
    var out = { ok: true, more: false, opaque: false, f: { hosts: [], apple_pay: false, page_fields: [] }, buy: [] };
    function host(h) {
      if (!h || seenH[h]) return;
      seenH[h] = 1;
      for (var k = 0; k < pay.length; k++) if (h === pay[k] || h.slice(-pay[k].length - 1) === "." + pay[k]) { if (out.f.hosts.length < 20) out.f.hosts.push(W(h, 100)); return; }
    }
    // Where a frame, object or embed points: `src`, or an object's `data`.
    function addrOf(el) { return el.getAttribute(el.localName === "object" ? "data" : "src"); }
    // A frame this look cannot open. A page script cannot reach into another site's http(s) frame
    // either, so that one counts only by its host (a payment provider, through `host`). A same-origin
    // one, or one with no address of its own (none, about:, srcdoc, data:, blob:), counts as unknown.
    function unseen(el, doc) {
      if (el.hasAttribute("srcdoc")) return true;
      try {
        var x = new URL(addrOf(el) || "about:blank", doc.baseURI);
        return !/^https?:$/.test(x.protocol) || x.origin === new URL(doc.URL).origin;
      } catch (e) { return true; }
    }
    function srcHost(el, base) { try { var x = new URL(addrOf(el) || "", base); return /^https?:$/.test(x.protocol) ? x.hostname : ""; } catch (e) { return ""; } }
    // What a click can act on: buttons, links, submit inputs, elements with a click role or an
    // onclick attribute, and focusable divs and spans. At most 20,000 of them, else the look is partial.
    var nControls = 0;
    function control(el, t) {
      var role = el.getAttribute("role") || "";
      var yes = t === "button" || t === "a" || /^(button|link|menuitem|tab|option)$/.test(role) || el.hasAttribute("onclick") || ((t === "div" || t === "span") && el.hasAttribute("tabindex")) || (t === "input" && /^(submit|button|image)$/.test(String(el.type).toLowerCase()));
      if (yes && ++nControls > 20000) out.more = true;
      return yes;
    }
    // The label exactly as scanned (each part at most 300 characters) goes to Rust whole, so the word
    // that matched is always in what Rust checks.
    function label(el, t) {
      var parts = [el.getAttribute("aria-label"), el.getAttribute("title"), t === "input" ? el.value || el.getAttribute("alt") : el.textContent];
      var l = parts.map(function (x) { return String(x == null ? "" : x).slice(0, 300); }).join(" ").replace(/\s+/g, " ").trim();
      var p = plain(l);
      for (var k = 0; k < hints.length; k++) if (p.indexOf(hints[k]) >= 0) {
        var w = W(l, 1000);
        if (seenB[w]) return;
        seenB[w] = 1;
        if (out.buy.length >= 50) out.more = true; else out.buy.push(w);
        return;
      }
    }
    function walk(root, doc, depth) {
      if (root.querySelector(APPLE_PAY)) out.f.apple_pay = true;
      var win = root === doc ? doc.defaultView : null;
      if (win && win.performance) {
        var r = win.performance.getEntriesByType("resource");
        if (r.length > 5000) out.more = true;
        for (var j = 0; j < r.length && j < 5000; j++) { try { host(new URL(r[j].name).hostname); } catch (e) {} }
      }
      var tw = doc.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
      for (var el = tw.nextNode(); el; el = tw.nextNode()) {
        if (out.more) return;
        if (++n > 300000 || ((n & 255) === 0 && late())) { out.more = true; return; }
        var t = el.localName;
        if (el.shadowRoot) walk(el.shadowRoot, doc, depth);
        var framed = t === "iframe" || t === "frame" || t === "object" || t === "embed";
        if (t === "script" || framed) host(srcHost(el, doc.baseURI));
        if (framed) {
          var d = null;
          try { d = t === "embed" ? (el.getSVGDocument ? el.getSVGDocument() : null) : el.contentDocument; } catch (e) { d = null; }
          // Still the first about:blank while its address loads: judged by that address.
          var src = addrOf(el);
          if (d && d.URL === "about:blank" && src && !/^about:/i.test(src.trim()) && !el.hasAttribute("srcdoc")) d = null;
          if (d && d.documentElement && depth < 3) walk(d, d, depth + 1);
          else if (d || unseen(el, doc)) out.opaque = true;
          continue;
        }
        if (t === "input" && el.type !== "hidden") { if (out.f.page_fields.length >= 300) out.more = true; else out.f.page_fields.push(fieldOf(el)); }
        if (control(el, t)) label(el, t);
      }
    }
    walk(document, document, 0);
    out.href = W(location.href, 4000);
    return out;
  }
  // Watch the page for changes from now on (the "changed: dom" in the state after an action).
  function watch() {
    if (S.mo) S.mo.disconnect();
    S.dirty = false;
    S.last = performance.now();
    S.mo = new MutationObserver(function () { S.dirty = true; S.last = performance.now(); });
    S.mo.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
    // A busy page must not pay for this for long: it stops on its own after 15 s.
    var mo = S.mo;
    setTimeout(function () { mo.disconnect(); }, 15000);
  }

  // A point Claude named, in screenshot pixels (A.iw wide, taken at A.cw CSS pixels), as a CSS point
  // in the viewport. null if the page is another width now (the picture is stale) or it is off the page.
  function cssPoint(p) {
    if (!(A.iw > 0 && A.cw > 0) || Math.abs(innerWidth - A.cw) > 0.5) return null;
    var k = A.cw / A.iw, x = p[0] * k, y = p[1] * k;
    return x >= 0 && y >= 0 && x < innerWidth && y < innerHeight ? [x, y] : null;
  }
  // The control at a point: the nearest one with a role above what is drawn there, else that element.
  function controlAt(pt) {
    var hit = deepAt(pt[0], pt[1]);
    for (var e = hit, i = 0; e && e.nodeType === 1 && i < 2000; e = up(e), i++) if (roleOf(e)) return e;
    return hit;
  }

  // The page's size only, for the wait before the last look: no focus, no hit test, nothing changed.
  if (OP === "size") return JSON.stringify({ vw: innerWidth, vh: innerHeight });
  if (OP === "facts") {
    // The target: an id from read_page (A.id), a point (A.at), or the focused element (A.focus).
    // A point or the focus gets an id here, so the last look can insist on the same element (A.want).
    var fel = null, pt = null;
    if (A.at) {
      pt = cssPoint(A.at);
      if (!pt) return JSON.stringify(A.iw > 0 && Math.abs(innerWidth - A.cw) > 0.5 ? { shot: true } : { hidden: true });
      fel = controlAt(pt);
    } else if (A.focus) {
      fel = deepActive();
    } else {
      var fref = S.refs.get(A.id);
      fel = fref && fref.deref();
    }
    if (!fel || !fel.isConnected) return JSON.stringify({ gone: true });
    // Count the page's keydowns and mouseups from here on: the next key or the next click of a
    // double click waits until the one before landed (WebKit queues input events).
    count(window);
    var mine = idOf(fel);
    if (A.want && mine !== A.want) return JSON.stringify({ gone: true });
    if (A.scroll && !pt && !A.focus) fel.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
    var w = where(fel, pt), text = isText(fel);
    // The keyboard does not care where the focused element is drawn.
    if (A.focus) { delete w.hidden; delete w.covered; }
    if (A.prep === "keep") w.focused = deepActive() === fel;
    // Right before typing: the cursor goes into the field, with its old text selected (it is replaced).
    else if (A.prep && !w.hidden && w.covered === undefined && (text || A.prep === "refocus")) {
      fel.focus({ preventScroll: true });
      if (A.prep === "focus") {
        if (typeof fel.select === "function") fel.select();
        else { var rg = document.createRange(); rg.selectNodeContents(fel); var sel = getSelection(); sel.removeAllRanges(); sel.addRange(rg); }
      }
      var focused = deepActive() === fel;
      // Looked at again after the focus, which page script may answer by changing things.
      w = where(fel, pt);
      w.focused = focused;
    }
    w.id = mine;
    w.sx = scrollX;
    w.sy = scrollY;
    w.text = text;
    // By id, the click lands on what is drawn at the center: a control inside the element's open
    // shadow root is the one whose words count.
    var real = fel;
    if (!pt && !A.focus && !w.hidden) {
      var deep = controlAt([w.cx, w.cy]);
      if (deep && deep !== fel && within(fel, deep) && !fel.contains(deep)) real = deep;
    }
    w.facts = facts(real);
    w.facts.opaque = opaque(real, A.focus ? null : [w.cx, w.cy]) || (!!A.focus && inFrame);
    w.keys = window.__ironKeys.n;
    w.ups = window.__ironKeys.m;
    if (fel.disabled) w.disabled = true;
    // A file field: what it accepts (for the bar), and what the bar shows of it now, for upload's set.
    // The bar names this field (fel, the one that gets the file), never an element drawn over it.
    if (fel.localName === "input" && fel.type === "file") { w.accept = W(fel.accept, 100); w.uname = nameOf(fel); w.unm = fieldOf(fel).nm; w.ufp = upFp(fel); }
    if (fel.localName === "input" && (fel.type === "checkbox" || fel.type === "radio")) w.checked = !!fel.checked;
    else if (fel.hasAttribute("aria-checked")) w.checked = fel.getAttribute("aria-checked") === "true";
    // Where the press really lands: the point, or the center of an element given by id.
    var hp = pt || (A.focus || w.hidden ? null : [w.cx, w.cy]);
    var ph = hp && !A.shallowdrag ? pierce(hp[0], hp[1]) : null;
    var hit = (ph && ph.el) || fel;
    // A press Iron cannot see into (another site's frame, or past the limits) may drag: refused.
    if (ph && ph.blind) w.draggable = true;
    // A press on a link or an image (or inside a draggable box) starts a system drag session: the
    // element under the press and everything around it, across shadow roots.
    for (var de = hit; de && de.nodeType === 1; de = up(de)) {
      if (de.draggable || getComputedStyle(de).webkitUserDrag === "element") { w.draggable = true; break; }
    }
    // Pressing on selected text drags the text.
    var gs = getSelection();
    if (gs && !gs.isCollapsed && (gs.containsNode(hit, true) || gs.containsNode(fel, true))) w.draggable = true;
    // A list under the press (in a same-origin frame or an open web component): no native click.
    if (hp && listAt(hp[0], hp[1])) w.inlist = true;
    // form_input on a list: the option, and its text in place of the value (the risk rules read it).
    if (A.option != null) {
      var oi = fel.localName === "select" && !secretCtl(fel) ? optionIndex(fel, A.option) : -1;
      if (oi < 0) w.nooption = true;
      else { w.facts.value = W(String(fel.options[oi].text).replace(/\s+/g, " ").trim(), 100); w.option = oi; }
    }
    // A drag: what is at the drop point.
    if (A.to) {
      var tp = cssPoint(A.to);
      if (!tp) w.drop_off = true;
      else { var dl = controlAt(tp); w.tx = tp[0]; w.ty = tp[1]; if (dl) { w.drop = facts(dl); w.drop.opaque = opaque(dl, tp); } }
    }
    if (A.watch) watch();
    return JSON.stringify(w);
  }
  // An action that has no native event: a right click (the context menu events, so WebKit's own menu
  // never opens) and choosing a list's option. Rust has done every check; the element must be the one
  // it checked (A.want).
  if (OP === "fire") {
    var xr = S.refs.get(A.want), xe = xr && xr.deref();
    if (!xe || !xe.isConnected) return JSON.stringify({ gone: true });
    if (A.fire === "context") {
      var mo = { bubbles: true, cancelable: true, composed: true, clientX: A.x, clientY: A.y, button: 2, buttons: 2 };
      xe.dispatchEvent(new PointerEvent("pointerdown", mo));
      xe.dispatchEvent(new MouseEvent("mousedown", mo));
      mo.buttons = 0;
      xe.dispatchEvent(new PointerEvent("pointerup", mo));
      xe.dispatchEvent(new MouseEvent("mouseup", mo));
      xe.dispatchEvent(new MouseEvent("contextmenu", mo));
    } else if (A.fire === "upload") {
      // The pieces Rust sent, as one File in a DataTransfer: the field gets it as if picked.
      // The last look and the set in this one evaluation: the same field with the same facts (its
      // form's address and method too), still a file field, not disabled.
      var UP = window.__ironUp, parts = UP && UP.parts[A.key];
      if (!parts || parts.length !== A.n || xe.localName !== "input" || xe.type !== "file" || xe.disabled || upFp(xe) !== A.ufp) return JSON.stringify({ gone: true });
      var file = new File(parts, A.name, { type: A.type, lastModified: A.modified });
      if (file.size !== A.size) return JSON.stringify({ gone: true });
      var dt = new DataTransfer();
      dt.items.add(file);
      // This world's own setter: a page cannot swap it out.
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "files").set.call(xe, dt.files);
      delete UP.parts[A.key];
      xe.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
      xe.dispatchEvent(new Event("change", { bubbles: true }));
      return JSON.stringify({ took: file.size });
    } else if (A.fire === "choose") {
      var ci = xe.localName === "select" ? optionIndex(xe, A.option) : -1;
      if (ci < 0 || ci !== A.index) return JSON.stringify({ gone: true });
      // This world's own setter: a page cannot swap it out.
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "selectedIndex").set.call(xe, ci);
      xe.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
      xe.dispatchEvent(new Event("change", { bubbles: true }));
    }
    return JSON.stringify({ ok: true });
  }
  // upload_file: one piece of the file (base64), kept in Iron's world. A new transfer's first piece
  // drops any older one, so at most one file waits on a page.
  if (OP === "upchunk") {
    if (!window.__ironUp) Object.defineProperty(window, "__ironUp", { value: { parts: {} } });
    var UPC = window.__ironUp;
    if (A.i === 0) { UPC.parts = {}; UPC.parts[A.key] = []; }
    var list = UPC.parts[A.key];
    if (!list || list.length !== A.i) return JSON.stringify({ ok: false });
    var bin = atob(A.b64), arr = new Uint8Array(bin.length);
    for (var bi = 0; bi < bin.length; bi++) arr[bi] = bin.charCodeAt(bi);
    list.push(arr);
    return JSON.stringify({ ok: true });
  }
  // upload_file's end: free the pieces (the preamble above already dropped them on this page).
  if (OP === "upclear") return JSON.stringify({ ok: true });
  if (OP === "keycount") return JSON.stringify(window.__ironKeys ? { n: window.__ironKeys.n, m: window.__ironKeys.m } : { n: 0, m: 0 });
  // computer scroll at a point: the nearest box that scrolls under it, else the page.
  if (OP === "wheel") {
    var wp = cssPoint(A.at);
    if (!wp) return JSON.stringify(A.iw > 0 && Math.abs(innerWidth - A.cw) > 0.5 ? { shot: true } : { gone: true });
    var box = null;
    for (var se = deepAt(wp[0], wp[1]); se && se.nodeType === 1 && se !== document.body && se !== document.documentElement; se = up(se)) {
      var cs = getComputedStyle(se);
      if ((A.dy && /(auto|scroll)/.test(cs.overflowY) && se.scrollHeight > se.clientHeight) || (A.dx && /(auto|scroll)/.test(cs.overflowX) && se.scrollWidth > se.clientWidth)) { box = se; break; }
    }
    (box || window).scrollBy({ top: A.dy, left: A.dx, behavior: "instant" });
    return JSON.stringify({ els: controls(60, true), focus: focus(), s: scroll() });
  }
  if (OP === "state") {
    var st = { dirty: !!S.dirty, quiet: S.last ? Math.round(performance.now() - S.last) : 100000, focus: focus(), els: A.els ? controls(60, true) : [], s: scroll() };
    if (A.end && S.mo) { S.mo.disconnect(); S.mo = null; }
    return JSON.stringify(st);
  }

  // A hidden page's settle check (Rust polls it; no page timer is waited on). It counts DOM changes
  // from the first call on and the resources fetched so far. A.end stops the watching.
  if (OP === "settle") {
    if (!S.sm) {
      S.muts = 0;
      S.sm = new MutationObserver(function (r) { S.muts += r.length; });
      S.sm.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      var sm = S.sm;
      setTimeout(function () { sm.disconnect(); }, 15000); // a busy page must not pay for this for long
    }
    var sres = JSON.stringify({ res: performance.getEntriesByType("resource").length, muts: S.muts, done: document.readyState === "complete" });
    if (A.end && S.sm) { S.sm.disconnect(); S.sm = null; }
    return sres;
  }
  // read_page and find: the tree from the body, or from the element A.root (an id from an earlier
  // read). Nothing inside a secret control is ever a root.
  if (OP === "read") {
    var rootEl = document.body || document.documentElement;
    if (A.root) {
      var rr = S.refs.get(A.root);
      rootEl = rr && rr.deref();
      if (!rootEl || !rootEl.isConnected) return JSON.stringify({ gone: true });
      if (rootEl.parentElement && inSecret(rootEl.parentElement)) return JSON.stringify({ secret: true });
    }
    if (!rootEl) return JSON.stringify({ els: [], more: false });
    return JSON.stringify(tree(rootEl, !!A.all, A.depth > 0 ? A.depth : 1));
  }
  // get_page_text: the page's text, article first: the article with the most text (over 200
  // characters; at most 20 looked at), else main, else the body.
  if (OP === "pagetext") {
    // An article's text size, counted up to 100,000 characters or 5,000 text nodes (textContent
    // would build its whole text first), inside the same time limit.
    // Only text `gone` would keep counts (hidden text cannot make an article win). A.rawsize: selftest control.
    var sizeOf = function (el) {
      var keep = A.rawsize ? null : { acceptNode: function (x) { return x.nodeType === 1 && gone(x) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT; } };
      var tw = document.createTreeWalker(el, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, keep), n, k = 0, len = 0;
      while (len < 100000 && k < 5000 && !((++k & 255) === 0 && late()) && (n = tw.nextNode())) if (n.nodeType === 3) len += n.length;
      return len;
    };
    var usable = function (el) { return shown(el) && !hiddenAt(el) && !inSecret(el); };
    var arts = document.getElementsByTagName("article"), best = null, most = 200;
    for (var ai = 0; ai < arts.length && ai < 20 && !A.noarticle; ai++) {
      var al = sizeOf(arts[ai]);
      if (al > most && usable(arts[ai])) { most = al; best = arts[ai]; }
    }
    var mainEl = A.noarticle ? null : document.querySelector("main,[role=main]");
    var src = best || (mainEl && usable(mainEl) ? mainEl : null);
    var ptx = pageText(A.max, src);
    return JSON.stringify({ text: ptx.text, trunc: ptx.trunc, src: best ? "article" : src ? "main" : "body" });
  }
  // CiC round 4: the values Rust hides from javascript_tool, console and request output. Secret
  // fields that hold something (the same rule as everywhere: marked fields, password type, card and
  // code names), in the page and its same-origin frames (3 deep); token-looking cookie values, and
  // cookie values under secret-looking names; storage values under secret-looking keys or shaped
  // like tokens. They go only to Rust, which puts [hidden] in their place; they never reach Claude.
  // f: a secret field holds a value (Iron then asks before every script on this page).
  // o: the page held more than this looks at or sends (fix M5): Rust then shows no page output.
  if (OP === "secrets") {
    var vals = [], anyFilled = false, seenEls = 0, over = false;
    var addV = function (v) {
      v = String(v == null ? "" : v);
      if (v.length < 4 || vals.indexOf(v) >= 0) return;
      if (v.length > 4096 || vals.length >= 200) { over = true; return; }
      vals.push(v);
    };
    var fieldsOf = function (doc, depth) {
      sweep(doc);
      var tw = doc.createTreeWalker(doc.documentElement, NodeFilter.SHOW_ELEMENT);
      for (var el = tw.currentNode; el; el = tw.nextNode()) {
        if (++seenEls > 300000 || ((seenEls & 255) === 0 && late())) { over = true; return; }
        var t = el.localName;
        if (t === "iframe" || t === "frame") {
          var inner = null;
          try { inner = el.contentDocument; } catch (e) { inner = null; }
          if (inner && inner.documentElement && depth < 3) fieldsOf(inner, depth + 1);
          continue;
        }
        if (!secretCtl(el)) continue;
        var v = t === "input" || t === "textarea" ? el.value : t === "select" ? "" : el.isContentEditable ? el.textContent : "";
        if (v) { anyFilled = true; addV(v); }
      }
    };
    if (document.documentElement) fieldsOf(document, 0);
    var tok = function (v) { return v.length >= 16 && /^[A-Za-z0-9._~+\/=%-]+$/.test(v) && /[0-9]/.test(v) && /[A-Za-z]/.test(v); };
    var KEY = /token|auth|sess|secret|key|jwt|sid|csrf|xsrf|pass|bearer|cred|otp/i;
    var kv = function (k, v) {
      // A long value (a saved sign-in as JSON, fix N3): the token-shaped runs in it, the first 256 KB
      // looked at; past that the page held more than this looks at.
      if (v.length > 4096) {
        if (A.longkv) return;
        if (v.length > 262144) over = true;
        (v.slice(0, 262144).match(/[A-Za-z0-9._~+\/=%-]{16,4096}/g) || []).forEach(function (t) { if (tok(t)) addV(t); });
        return;
      }
      if (tok(v) || (KEY.test(k) && v.length >= 8)) addV(v);
    };
    String(document.cookie || "").split(";").forEach(function (p) {
      var i = p.indexOf("="), k = i >= 0 ? p.slice(0, i).trim() : "", v = i >= 0 ? p.slice(i + 1).trim() : "";
      kv(k, v);
      try { var d = decodeURIComponent(v); if (d !== v) kv(k, d); } catch (e) {}
    });
    [function () { return localStorage; }, function () { return sessionStorage; }].forEach(function (get) {
      try {
        var st = get();
        if (st.length > 500) over = true;
        for (var i = 0; i < st.length && i < 500; i++) { var k = st.key(i); kv(String(k), String(st.getItem(k) || "")); }
      } catch (e) {}
    });
    // A script's payment look (A.pay, the provider list; `payLook`). `ok` tells Rust it ran; without it
    // (a throw here too) Rust treats the page as a payment page.
    // (The local is `anyFilled`: a `var filled` here would replace the function fieldOf calls.)
    var pay;
    if (A.pay) { try { pay = payLook(); } catch (e) { pay = undefined; } }
    return JSON.stringify({ v: vals, f: anyFilled, o: over, p: pay });
  }
  if (OP === "rects") return JSON.stringify(rects());
  if (OP === "scroll") {
    if (A.id) {
      var ref = S.refs.get(A.id), el = ref && ref.deref();
      if (!el || !el.isConnected) return JSON.stringify({ gone: true });
      el.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
    } else {
      window.scrollBy({ top: A.dy, left: 0, behavior: "instant" });
    }
    return JSON.stringify({ els: controls(60, true), focus: focus(), s: scroll() });
  }
  return JSON.stringify({ bad: true });
})
