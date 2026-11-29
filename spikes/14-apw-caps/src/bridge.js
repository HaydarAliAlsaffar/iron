// Spike 14 b to d bridge. Rust evaluates this once over the CDP pipe inside Apple's extension worker
// (a classic script, so Apple's top-level names are in scope). Pairing is the same as Iron's
// app/src-tauri/src/mac/apw_bridge.js and spike 13; the request shapes copy Apple's background.js
// 3.4.0 (cmd 6 [70984], cmd 4 [80389], cmd 16 [81247], cmd 17 [81592]). This is the spike's own code.
// Rules: one request at a time, only the allowed command shapes, a timeout on every wait, and nothing
// secret ever leaves the worker: replies come back as key names, types, counts, STATUS and SHA-256
// prefixes only. The log (part d) holds message names and keys only, never values.
(() => {
  "use strict";
  if (globalThis.__iron14) return "already";
  const MAX_LOG = 300;
  const ALLOWED = {
    4: { qid: "CmdGetLoginNames4URL", keys: "ACT,URL" },
    5: { qid: "CmdGetPassword4LoginName", keys: "ACT,URL,USR" },
    6: { qid: "CmdSetPassword4LoginName_URL", keys: "ACT,NPWD,NURL,NUSR,PWD,URL,USR" },
    16: { qid: "CmdGetOneTimeCodes", keys: "ACT,TYPE,frameURLs" },
    17: { qid: "CmdDidFillOneTimeCode", keys: "ACT,TYPE,frameURLs" },
  };
  let pending = null;
  let hooked = null;
  let sending = false;
  let helloSeen = false;
  let codes = null; // the last cmd 16 entries, kept here for cmd 17 (never returned)
  const log = [];
  const t0 = Date.now();

  self.addEventListener("error", (e) => e.preventDefault());
  self.addEventListener("unhandledrejection", (e) => e.preventDefault());

  const isObj = (v) => !!v && typeof v === "object" && !Array.isArray(v);
  const st = () => (typeof g_theState === "undefined" ? null : g_theState);
  const port = () => (typeof g_nativeAppPort === "undefined" ? null : g_nativeAppPort);
  const helloed = () =>
    helloSeen || (typeof g_nativeAppCapabilities !== "undefined" && !!g_nativeAppCapabilities && (typeof DefaultCapabilities === "undefined" || g_nativeAppCapabilities !== DefaultCapabilities));
  const caps = () => (helloed() && isObj(g_nativeAppCapabilities) ? g_nativeAppCapabilities : null);
  const typeOf = (v) => (v === null ? "null" : Array.isArray(v) ? "array" : typeof v);
  // Output allowlist: every string that leaves the worker is one of these labels, a fixed word of
  // this file, a hex hash prefix, or a validated number. Anything else becomes a placeholder.
  const KNOWN = new Set([
    // native message and payload keys
    "cmd", "tabId", "frameId", "url", "payload", "msg", "capabilities", "QID", "SMSG", "PAKE", "TID", "SDATA", "STATUS",
    // decrypted reply and request keys
    "Entries", "RequiresUserAuthenticationToFill", "ACT", "TYPE", "URL", "USR", "PWD", "NURL", "NUSR", "NPWD", "frameURLs", "sites", "highLevelDomain",
    // one-time-code entry keys
    "source", "domain", "username", "code",
    // capability names (spike 14a)
    "shouldUseBase64", "secretSessionVersion", "canFillOneTimeCodes", "operatingSystem", "supportsSubURLs", "scanForOTPURI", "canSaveAccountWithEmptyUserName", "canOpenPasswordsAppToNewPasswordSheet",
  ]);
  const QIDS = new Set(["m0", "m2", "CmdGetLoginNames4URL", "CmdGetPassword4LoginName", "CmdSetPassword4LoginName_URL", "CmdNewAccount4URL", "CmdChangePasswordForLoginName_URL", "CmdGetOneTimeCodes", "CmdDidFillOneTimeCode"]);
  const STATES = new Set(["IncompatibleOS", "NotInSession", "NativeSupportNotInstalled", "CheckEngine", "ChallengeSent", "MSG1Set", "SessionKeySet"]);
  // Apple's code names only "totp"; sms and mail are the other code sources Passwords knows.
  const SOURCES = new Set(["totp", "sms", "mail"]);
  const cmdOf = (v) => (Number.isInteger(v) && v >= 0 && v <= 99 ? v : "cmd:?");
  const numOf = (v) => (Number.isInteger(v) && Math.abs(v) <= 1e9 ? v : null);
  // Known key names, sorted, then "other:N" for the rest (never their names).
  const keysOf = (o) => {
    const ks = isObj(o) ? Object.keys(o) : [];
    const known = ks.filter((k) => KNOWN.has(k)).sort();
    return ks.length > known.length ? known.concat("other:" + (ks.length - known.length)) : known;
  };
  // {key: type} for the known keys, plus "other:N": count.
  const shape = (o) => {
    const out = {};
    if (!isObj(o)) return out;
    let other = 0;
    for (const k of Object.keys(o).sort()) if (KNOWN.has(k)) out[k] = typeOf(o[k]);
    else other++;
    if (other) out["other:" + other] = "count";
    return out;
  };

  async function sha(s) {
    const d = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(String(s)));
    return Array.from(new Uint8Array(d).slice(0, 6), (b) => b.toString(16).padStart(2, "0")).join("");
  }

  // Decrypt a reply's SMSG (string or object; Apple's parseSMSG takes both). null on any failure.
  function open(m) {
    try {
      let pl = m.payload;
      if (typeof pl === "string") pl = JSON.parse(pl);
      if (!isObj(pl) || !(typeof pl.SMSG === "string" || isObj(pl.SMSG))) return null;
      let d = g_secretSession.parseSMSG(pl.SMSG);
      if (typeof d === "string") d = JSON.parse(d);
      return isObj(d) ? d : null;
    } catch (_e) {
      return null;
    }
  }
  function entriesOf(d) {
    if (Array.isArray(d.Entries)) return d.Entries;
    const all = [];
    for (const k of Object.keys(d)) if (/^Entry_[0-9]+$/.test(k)) all.push(d[k]);
    return all;
  }
  // Names-and-keys summary of one native message, for the log.
  function summary(m, dir) {
    const s = { t: Date.now() - t0, dir: dir, cmd: isObj(m) ? cmdOf(m.cmd) : "cmd:?", keys: keysOf(m) };
    if (!isObj(m)) return s;
    let pl = m.payload;
    if (typeof pl === "string") {
      try {
        pl = JSON.parse(pl);
      } catch (_e) {
        pl = null;
      }
    }
    if (isObj(pl)) {
      s.payload = keysOf(pl);
      if ("QID" in pl) s.qid = QIDS.has(pl.QID) ? pl.QID : "qid:?";
    }
    if (dir === "in" && st() === "SessionKeySet") {
      const d = open(m);
      if (d) {
        s.smsg = keysOf(d);
        if (numOf(d.STATUS) !== null) s.status = d.STATUS;
        const es = entriesOf(d);
        s.entries = es.length;
        const ek = {};
        es.forEach((e) => Object.keys(isObj(e) ? e : {}).forEach((k) => (ek[k] = 1)));
        s.entryKeys = keysOf(ek);
      }
    }
    s.pending = pending ? cmdOf(pending.cmd) : null;
    return s;
  }
  function note(m, dir) {
    try {
      if (log.length < MAX_LOG) log.push(summary(m, dir));
    } catch (_e) {
      /* never throw on the port */
    }
  }

  function onMessage(m) {
    try {
      if (isObj(m) && m.cmd === 14) helloSeen = true;
      note(m, "in");
      if (!pending || !isObj(m) || m.cmd !== pending.cmd) return;
      const p = pending;
      pending = null;
      clearTimeout(p.timer);
      p.resolve({ got: true, msg: m, ms: Date.now() - p.at, ambiguous: p.ambiguous });
    } catch (_e) {
      /* never throw on the port */
    }
  }

  function hook() {
    try {
      if (!port() && typeof connectToBackgroundNativeAppAndSetUpListeners === "function") connectToBackgroundNativeAppAndSetUpListeners();
      const p = port();
      if (p && p !== hooked && p.onMessage && typeof p.onMessage.addListener === "function" && typeof p.postMessage === "function") {
        const real = p.postMessage;
        // Log what Apple's own code sends (part d), and mark our wait ambiguous if Apple asks the same.
        p.postMessage = function (m) {
          if (!sending) {
            note(m, "apple-out");
            if (pending && isObj(m) && m.cmd === pending.cmd) pending.ambiguous = true;
          }
          return real.apply(p, arguments);
        };
        p.onMessage.addListener(onMessage);
        hooked = p;
      }
    } catch (_e) {
      /* info() reports port false */
    }
    return hooked !== null && hooked === port();
  }

  function info() {
    const c = caps();
    return { state: STATES.has(st()) ? st() : "state:?", port: hook(), hello: helloed(), busy: pending !== null, canFillOneTimeCodes: !!c && c.canFillOneTimeCodes === true };
  }

  function challenge() {
    if (typeof ChallengePIN !== "function" || typeof resetTheSession !== "function" || typeof ContextState === "undefined") return { ok: false, error: "pairing unavailable" };
    if (pending) return { ok: false, error: "busy" };
    if (!helloed()) return { ok: false, error: "not ready" };
    try {
      if (st() !== ContextState.NotInSession) resetTheSession(ContextState.NotInSession);
      ChallengePIN();
      return { ok: true };
    } catch (_e) {
      return { ok: false, error: "challenge failed" };
    }
  }

  function pin(code) {
    if (typeof code !== "string" || !/^[0-9]{6}$/.test(code)) return { ok: false, error: "bad code" };
    if (typeof PINSet !== "function" || typeof ContextState === "undefined" || st() !== ContextState.MSG1Set) return { ok: false, error: "not waiting for a code" };
    try {
      PINSet(code);
      return { ok: true };
    } catch (_e) {
      return { ok: false, error: "code step failed" };
    }
  }

  // The site strings in a names reply, as forms only (never the text unless it is exactly `host`).
  function siteForm(s, host) {
    if (typeof s !== "string") return typeOf(s);
    if (s === host) return "host";
    if (s === "https://" + host) return "https://host";
    if (s.startsWith("https://" + host + "/")) return "https://host/path";
    return "other";
  }

  // What the reply says, per command, without values. `a` is the request from Rust.
  async function read(cmd, a, r) {
    const out = { got: r.got, ms: r.ms, ambiguous: !!r.ambiguous };
    if (!r.got) return out;
    out.replyKeys = keysOf(r.msg);
    const d = open(r.msg);
    r.msg = null;
    if (!d) {
      out.decrypted = false;
      return out;
    }
    out.decrypted = true;
    out.smsg = shape(d);
    out.status = numOf(d.STATUS);
    if ("RequiresUserAuthenticationToFill" in d) out.auth = typeOf(d.RequiresUserAuthenticationToFill) === "boolean" ? d.RequiresUserAuthenticationToFill : "(" + typeOf(d.RequiresUserAuthenticationToFill) + ")";
    const es = entriesOf(d).filter(isObj);
    out.entries = es.length;
    const ek = {};
    let other = 0;
    es.forEach((e) =>
      Object.keys(e).forEach((k) => {
        if (KNOWN.has(k)) ek[k] = ek[k] && ek[k] !== typeOf(e[k]) ? "mixed" : typeOf(e[k]);
        else other++;
      }),
    );
    if (other) ek["other:" + other] = "count";
    out.entryKeys = ek;
    if (cmd === 4 || cmd === 5) {
      const host = a.host;
      const fits = (e) => Array.isArray(e.sites) && e.sites.some((s) => siteForm(s, host) !== "other");
      const same = es.filter((e) => e.USR === a.user);
      out.forHost = es.filter(fits).length; // logins whose sites name the canary host
      out.sameUser = same.length; // logins with exactly the canary username (any site form)
      out.sameUserForHost = same.filter(fits).length;
      out.userHashes = [];
      for (const e of es.slice(0, 50)) out.userHashes.push(await sha(e.USR));
      out.siteForms = [...new Set(same.flatMap((e) => (Array.isArray(e.sites) ? e.sites.map((s) => siteForm(s, host)) : ["(no sites)"])))];
      out.pwdField = es.some((e) => "PWD" in e);
      if (cmd === 5) {
        out.pwdHashes = [];
        for (const e of same) if (typeof e.PWD === "string") out.pwdHashes.push(await sha(e.PWD));
      }
    }
    if (cmd === 16 || cmd === 17) {
      // A code value present at all, by entry, as a yes/no. The value itself never leaves.
      out.codePresent = es.filter((e) => typeof e.code === "string" ? e.code.length > 0 : e.code !== undefined && e.code !== null).length;
      out.sources = [...new Set(es.map((e) => (SOURCES.has(e.source) ? e.source : "other")))];
      if (cmd === 16) codes = d.STATUS === 0 ? es : null;
    }
    return out;
  }

  // One request. `a`: {cmd, body, wait, host?, user?}. Rust sends the full body (secrets
  // included); only the allowed shapes go out.
  function send(a) {
    const bad = (error) => Promise.resolve({ ok: false, error: error });
    if (!isObj(a) || !ALLOWED[a.cmd] || !isObj(a.body) || typeof a.wait !== "number" || a.wait < 1000 || a.wait > 120000) return bad("malformed");
    let body = a.body;
    if (a.cmd === 17) {
      // Apple sends 17 only for a "totp" entry; its username comes from that cmd 16 entry, inside
      // the worker only.
      const e = Array.isArray(codes) ? codes.find((x) => isObj(x) && x.source === "totp") : null;
      if (!isObj(e) || e.source !== "totp") return bad("no totp entry to fill");
      body = Object.assign({}, body);
      if (typeof e.username === "string" && e.username) body.username = e.username;
      codes = null; // one cmd 17 per cmd 16
    }
    const keys = Object.keys(body).filter((k) => k !== "username").sort().join(",");
    if (keys !== ALLOWED[a.cmd].keys) return bad("malformed");
    if (st() !== "SessionKeySet") return bad("unpaired");
    if (typeof g_secretSession === "undefined" || !g_secretSession || !hook()) return bad("not ready");
    if (pending) return bad("busy");
    let smsg;
    try {
      smsg = g_secretSession.createSMSG(JSON.stringify(body));
    } catch (_e) {
      return bad("could not wrap the request");
    }
    if (typeof smsg !== "string") return bad("could not wrap the request");
    body = null;
    const msg = { cmd: a.cmd, tabId: 0, frameId: 0, payload: JSON.stringify({ QID: ALLOWED[a.cmd].qid, SMSG: smsg }) };
    if (a.cmd === 4 || a.cmd === 5) msg.url = a.body.URL; // Apple's cmd 4 and 5 carry the bare host as url; 6, 16, 17 do not
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (pending && pending.timer === timer) {
          pending = null;
          resolve({ got: false, ms: a.wait, ambiguous: false });
        }
      }, a.wait);
      pending = { cmd: a.cmd, resolve: resolve, timer: timer, at: Date.now(), ambiguous: false };
      try {
        sending = true;
        note(msg, "out");
        hooked.postMessage(msg);
      } catch (_e) {
        clearTimeout(timer);
        pending = null;
        resolve({ got: false, ms: 0, error: "could not reach the helper" });
      } finally {
        sending = false;
      }
    }).then((r) => (r.error ? { ok: false, error: r.error } : read(a.cmd, a, r).then((o) => Object.assign({ ok: true }, o))));
  }

  Object.defineProperty(globalThis, "__iron14", {
    value: Object.freeze({ info: info, challenge: challenge, pin: pin, send: send, log: () => log.slice() }),
    writable: false,
    configurable: false,
    enumerable: false,
  });
  hook();
  return "ok";
})()
