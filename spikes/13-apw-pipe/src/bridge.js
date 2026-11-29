// Iron spike 13 bridge. Rust evaluates this once over the CDP pipe inside Apple's extension
// worker (a classic script, so Apple's top-level names are in scope here). The pattern (drive
// ChallengePIN/PINSet, wrap requests with the session's createSMSG, read replies with parseSMSG)
// was learned from apwlib's bridge.js (MIT); this is a separate implementation.
// Privileged code: it sits next to the session key. Rules: one request at a time, a fixed
// message shape, a timeout on every wait, fixed error words only, and it never logs anything.
(() => {
  "use strict";
  if (globalThis.__iron13) return "already";
  const TIMEOUT_MS = 25000;
  const QID = { 5: "CmdGetPassword4LoginName", 6: "CmdSetPassword4LoginName_URL" };
  const BODY_KEYS = { 5: "ACT,URL,USR", 6: "ACT,NPWD,NURL,NUSR,PWD,URL,USR" };
  let pending = null;
  let hooked = null;

  // Apple's own code can throw on its way; do not let a stray error end the worker (the pairing
  // lives only in its memory).
  self.addEventListener("error", (e) => e.preventDefault());
  self.addEventListener("unhandledrejection", (e) => e.preventDefault());

  const st = () => (typeof g_theState === "undefined" ? null : g_theState);
  const port = () => (typeof g_nativeAppPort === "undefined" ? null : g_nativeAppPort);

  function onReply(m) {
    try {
      if (!pending || !m || typeof m !== "object") return;
      if (!(m.cmd === pending.cmd || (pending.cmd === 6 && m.cmd === 4))) return;
      const p = pending;
      pending = null;
      clearTimeout(p.timer);
      let data;
      try {
        data = m.payload && typeof m.payload === "object" && "SMSG" in m.payload
          ? JSON.parse(g_secretSession.parseSMSG(m.payload.SMSG))
          : { STATUS: typeof m.STATUS === "number" ? m.STATUS : null };
      } catch (_e) {
        p.resolve({ ok: false, error: "could not read the reply" });
        return;
      }
      if (p.only !== null) data = keepOnly(data, p.only);
      p.resolve({ ok: true, data: data });
    } catch (_e) { /* never throw on the native port */ }
  }

  // A read (cmd 5) returns only entries whose username is exactly `only`. The others are dropped
  // here, inside the worker: they are never copied into the reply that crosses the pipe. Only
  // their count leaves (as `foreign`).
  function keepOnly(data, only) {
    if (!data || typeof data !== "object" || data.STATUS !== 0) {
      return { STATUS: data && typeof data.STATUS === "number" ? data.STATUS : null, Entries: [], foreign: 0 };
    }
    let all = [];
    if (Array.isArray(data.Entries)) all = data.Entries;
    else for (const k of Object.keys(data)) if (/^Entry_[0-9]+$/.test(k)) all.push(data[k]);
    const keep = [];
    let foreign = 0;
    for (const e of all) {
      if (e && typeof e === "object" && e.USR === only) keep.push({ USR: e.USR, PWD: e.PWD });
      else foreign += 1;
    }
    return { STATUS: 0, Entries: keep, foreign: foreign };
  }

  function hook() {
    try {
      if (!port() && typeof connectToBackgroundNativeAppAndSetUpListeners === "function") {
        connectToBackgroundNativeAppAndSetUpListeners();
      }
      const p = port();
      if (p && p !== hooked && p.onMessage && typeof p.onMessage.addListener === "function") {
        p.onMessage.addListener(onReply);
        hooked = p;
      }
    } catch (_e) { /* reported through info() */ }
    return hooked !== null && hooked === port();
  }

  function info() {
    return {
      state: st(),
      port: hook(),
      hello: typeof g_nativeAppCapabilities !== "undefined" && !!g_nativeAppCapabilities,
      busy: pending !== null,
    };
  }

  function challenge() {
    if (typeof ChallengePIN !== "function" || typeof resetTheSession !== "function" || typeof ContextState === "undefined") {
      return { ok: false, error: "pairing unavailable" };
    }
    if (pending) return { ok: false, error: "busy" };
    try {
      // ChallengePIN only starts from NotInSession, so reset first from any other state.
      if (st() !== ContextState.NotInSession) resetTheSession(ContextState.NotInSession);
      ChallengePIN();
      return { ok: true };
    } catch (_e) {
      return { ok: false, error: "challenge failed" };
    }
  }

  function pin(code) {
    if (typeof code !== "string" || !/^[0-9]{6}$/.test(code)) return { ok: false, error: "bad code" };
    if (typeof PINSet !== "function" || typeof ContextState === "undefined" || st() !== ContextState.MSG1Set) {
      return { ok: false, error: "not waiting for a code" };
    }
    try {
      PINSet(code);
      return { ok: true };
    } catch (_e) {
      return { ok: false, error: "code step failed" };
    }
  }

  function request(req) {
    const bad = (error) => Promise.resolve({ ok: false, error: error });
    if (!req || typeof req !== "object" || Array.isArray(req)) return bad("malformed");
    if (Object.keys(req).sort().join(",") !== "body,cmd,url") return bad("malformed");
    if (!(req.cmd === 5 || req.cmd === 6)) return bad("command not allowed");
    if (typeof req.url !== "string" || req.url.length > 2048) return bad("malformed");
    const b = req.body;
    if (!b || typeof b !== "object" || Array.isArray(b) || Object.keys(b).sort().join(",") !== BODY_KEYS[req.cmd]) return bad("malformed");
    for (const k of Object.keys(b)) {
      const v = b[k];
      if (k === "ACT" ? typeof v !== "number" : typeof v !== "string" || v.length > 4096) return bad("malformed");
    }
    if (req.cmd === 5 && b.USR === "") return bad("a read needs the exact username");
    if (st() !== "SessionKeySet") return bad("unpaired");
    if (typeof g_secretSession === "undefined" || !g_secretSession || !hook()) return bad("not ready");
    if (pending) return bad("busy");
    let smsg;
    try {
      smsg = g_secretSession.createSMSG(JSON.stringify(b));
    } catch (_e) {
      return bad("could not wrap the request");
    }
    if (typeof smsg === "number") return bad("could not wrap the request");
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (pending && pending.timer === timer) {
          pending = null;
          resolve({ ok: false, error: "helper timed out" });
        }
      }, TIMEOUT_MS);
      pending = { cmd: req.cmd, resolve: resolve, timer: timer, only: req.cmd === 5 ? b.USR : null };
      const msg = { cmd: req.cmd, tabId: 0, frameId: 0, payload: JSON.stringify({ QID: QID[req.cmd], SMSG: smsg }) };
      if (req.cmd === 5) msg.url = req.url;
      try {
        port().postMessage(msg);
      } catch (_e) {
        clearTimeout(timer);
        pending = null;
        resolve({ ok: false, error: "could not reach the helper" });
      }
    });
  }

  Object.defineProperty(globalThis, "__iron13", {
    value: Object.freeze({ info: info, challenge: challenge, pin: pin, request: request }),
    writable: false,
    configurable: false,
    enumerable: false,
  });
  hook();
  return "ok";
})()
