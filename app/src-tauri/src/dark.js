// Iron dark pages. Runs at document start in the main frame of every tab (see dark.rs).
// Filter mode: invert the page, turn the hue back, re-invert media. Only when the Mac is dark
// and the page is light. dark.rs fills the two markers below.
(function () {
  try {
    var OFF = /*OFF*/[];
    var PERF = /*PERF*/false;
    var host = location.hostname.toLowerCase();
    if (!document.adoptedStyleSheets || OFF.some(function (h) { return host === h || host.endsWith("." + h); })) return;

    // A constructed sheet, not a <style> element: a strict page CSP blocks <style> but not this.
    var F = "{filter:invert(100%) hue-rotate(180deg)!important}";
    var sheet = new CSSStyleSheet();
    // One rule per selector: a selector this WebKit does not know would drop a shared rule.
    sheet.replaceSync(
      // Our html background sits in a layer without !important: any page rule on html beats it and
      // shows in getComputedStyle. #fffffe marks it as ours, so a check can tell it from the page's.
      "@layer iron-dark-bg{html{background:#fffffe}}" +
      "html{filter:invert(100%) hue-rotate(180deg)!important}" +
      "img,video,canvas,embed,object,iframe,picture" + F + ":modal" + F + ":popover-open" + F +
      ":fullscreen,:fullscreen *{filter:none!important}:-webkit-full-screen,:-webkit-full-screen *{filter:none!important}"
    );
    var mq = matchMedia("(prefers-color-scheme: dark)");
    var run = 0;

    function attach() {
      var a = Array.from(document.adoptedStyleSheets);
      if (a.indexOf(sheet) < 0) document.adoptedStyleSheets = a.concat(sheet);
    }
    function detach() {
      document.adoptedStyleSheets = Array.from(document.adoptedStyleSheets).filter(function (s) { return s !== sheet; });
    }
    // Lightness (0..1) of an element's own background blended over white, or null if transparent.
    function light(el) {
      var bg = getComputedStyle(el).backgroundColor;
      if (el === document.documentElement && /^rgb\(255, 255, 254\)$/.test(bg)) return null; // ours
      var m = bg.replace(/^color\(\S+\s/, "").match(/[\d.]+/g);
      if (!m || m.length < 3) return null;
      var k = /^color\(/.test(bg) ? 255 : 1; // color(srgb 1 1 1) uses 0..1
      var a = m.length > 3 ? +m[3] : 1;
      if (!(a > 0)) return null;
      var c = m.slice(0, 3).map(function (v) { return a * v * k + (1 - a) * 255; });
      return (Math.max.apply(null, c) + Math.min.apply(null, c)) / 510;
    }
    // First opaque background at or above the element, white if none.
    function under(el) {
      for (; el; el = el.parentElement) {
        var l = light(el);
        if (l !== null) return l;
      }
      return 1;
    }
    function isDark() {
      var ls = [document.body, document.documentElement].filter(Boolean).map(light).filter(function (l) { return l !== null; });
      if (ls.length) return ls.some(function (l) { return l < 0.5; });
      var meta = document.querySelector('meta[name="color-scheme" i]');
      if (meta && /dark/i.test(meta.content)) return true;
      var x = innerWidth / 2;
      return [0.25, 0.5, 0.75].filter(function (f) { return under(document.elementFromPoint(x, innerHeight * f)) < 0.5; }).length >= 2;
    }
    function check() {
      var t = PERF && performance.now();
      // Read with our sheet on: toggling a root filter restyles the whole page every check.
      try { if (isDark()) detach(); else attach(); } catch (e) { attach(); }
      if (PERF) performance.measure("iron-dark", { start: t });
    }
    function begin() {
      var id = ++run, n = 0;
      attach();
      (function tick() {
        if (id !== run) return;
        check();
        if (document.readyState === "loading" && ++n < 120) requestAnimationFrame(tick);
      })();
      function after() {
        if (id !== run) return;
        check();
        setTimeout(function () { if (id === run) check(); }, 1000);
      }
      if (document.readyState === "complete") after(); else addEventListener("load", after, { once: true });
    }
    function sync() {
      if (mq.matches) begin(); else { run++; detach(); }
    }
    mq.addEventListener("change", sync);
    sync();
  } catch (e) { /* never break a page */ }
})();
