// Iron's bridge inside Apple's iCloud Passwords extension worker (Phase 5 step 2, Sec).
// mac/apw.rs evaluates this once over the DevTools pipe. Apple's background.js is a classic script,
// so its top-level names (g_theState, g_secretSession, g_nativeAppPort, ChallengePIN, PINSet) are in
// scope here, and the unpacked folder stays byte for byte the checked extension.
// Pattern learned from spike 13 and apwlib's bridge.js (MIT); this is Iron's own code.
// Privileged: it sits next to the session key. Rules: one request at a time, a fixed message shape,
// a timeout on every wait, fixed error words only, and it never logs anything.
// Apple's cmd 4 and cmd 5 replies have no request id to match (apwlib and spike 13 traffic: only
// cmd and payload.SMSG). So the bridge must be the only sender, and it watches the sending side
// itself: it wraps the native port's postMessage, so a cmd 4, 5 or 6 (save) sent by any other code stops it,
// and so does a second native port (connectNative wrapped, and g_nativeAppPort compared). Apple's
// own message still goes out, so Apple's code keeps working; only the bridge stops answering. A cmd 16
// or 17 (codes, Phase 6 step 4) from other code is never let out: a 17 stops it, a 16 is dropped quietly (see isCode). If the port's
// postMessage cannot be wrapped, the bridge never hooks the port and every request says "not
// ready" (fail closed). Rust also checks no Apple page, popup or web page is open. After a
// timeout, a cmd 4 or 5 reply nobody waits for (or of the other kind), or any of the above, it stops
// for good ("stopped"): a late reply can never answer the next request. Rust then stops the helper.
// Usernames first, the way Apple's own extension asks (background.js GetLoginNames4URL): cmd 4 with
// ACT 5 (actGhostSearch) and the bare host. Apple's helper answers it without asking Touch ID; it
// asks only at the cmd 5 ACT 2 (actSearch) password request, and that prompt is the consent for the
// fill when its reply says RequiresUserAuthenticationToFill (`auth`; else Iron asks Touch ID itself).
// `usernames` returns only the usernames of logins whose site is the asked host (and port),
// or its bare domain on www. `password` returns the one password for one of those usernames. Apple's
// reply holds every login it matched (maybe parent domains too); everything else is dropped here,
// inside the worker, and never crosses the pipe. Apple's own listener also reads each reply (no
// popup or page is open to send it to; Rust checks that).
(() => {
  "use strict";
  if (globalThis.__ironpw) return "already";
  const TIMEOUT_MS = 20000;
  // The password request waits for Apple's Touch ID sheet, so a person's time counts.
  const PASSWORD_MS = 60000;
  const MAX_NAMES = 50;
  const MAX_NAME = 512;
  const MAX_SECRET = 4096;
  const NOT_INCLUDED = "Not Included";
  // Apple's "never save for this site" entry, not a login (background.js, the cmd 4 reply).
  const NEVER_SAVED = "Passwords\u00a0not\u00a0saved";
  let pending = null;
  let hooked = null;
  let poisoned = false;
  let sending = false;
  // Apple's helper answers cmd 14 (hello) about 2 s after start, and Apple's code then resets the
  // session. A challenge sent before that is wiped: macOS shows a code nobody can use.
  let helloSeen = false;
  const helloed = () =>
    helloSeen || (typeof g_nativeAppCapabilities !== "undefined" && !!g_nativeAppCapabilities && (typeof DefaultCapabilities === "undefined" || g_nativeAppCapabilities !== DefaultCapabilities));

  // Step 3: the REAL capability values exist only once the hello replaced the worker's own
  // DefaultCapabilities. Only a literal true counts; anything else is false (fail closed).
  const cap = (k) =>
    typeof g_nativeAppCapabilities === "object" &&
    g_nativeAppCapabilities !== null &&
    typeof DefaultCapabilities !== "undefined" &&
    g_nativeAppCapabilities !== DefaultCapabilities &&
    g_nativeAppCapabilities[k] === true;
  const strongCap = () => cap("canOpenPasswordsAppToNewPasswordSheet");
  // Step 4: verification codes (cmd 16 and 17) only when the hello says canFillOneTimeCodes.
  const codesCap = () => cap("canFillOneTimeCodes");

  // Stop for good; a request still waiting gets "stopped" at once.
  function poison() {
    poisoned = true;
    if (pending) {
      const p = pending;
      pending = null;
      clearTimeout(p.timer);
      p.resolve({ ok: false, error: "stopped" });
    }
  }

  // A names (4) or password (5) request, whose replies the bridge reads, or a save (6, Phase 6 step
  // 2): only the bridge sends these. Any other sender stops it (Rust then stops the helper).
  // Step 4: the codes list (16) and the code fill (17) too, and those are never let out at all when
  // someone else sends them (their replies would look like the bridge's). A 16 from other code is
  // dropped quietly: Apple's own code sends one for the hidden Chrome's blank tab when a cmd 15 push
  // says a code is available, maybe in the same turn as the push, and a list asks for no code.
  // A 17 from other code stops the bridge.
  const isCode = (m) => isObj(m) && [16, 17, "16", "17"].includes(m.cmd);
  const is16 = (m) => isObj(m) && (m.cmd === 16 || m.cmd === "16");
  const isAsk = (m) => isCode(m) || (isObj(m) && [4, 5, 6, "4", "5", "6"].includes(m.cmd));
  // The last cmd 16 list (username and domain of each code entry, never a code), for its one cmd 17.
  let lastCodes = null;

  // Apple's code can throw on its way; a stray error must not end the worker (the pairing lives
  // only in its memory).
  self.addEventListener("error", (e) => e.preventDefault());
  self.addEventListener("unhandledrejection", (e) => e.preventDefault());

  const st = () => (typeof g_theState === "undefined" ? null : g_theState);
  const port = () => (typeof g_nativeAppPort === "undefined" ? null : g_nativeAppPort);
  // Lengths in UTF-8 bytes, as Rust measures them (a JS length counts UTF-16 units). Counted by
  // code point, so no encoded copy of a password is made.
  function bytes(s) {
    let n = 0;
    for (const ch of s) {
      const c = ch.codePointAt(0);
      n += c < 0x80 ? 1 : c < 0x800 ? 2 : c < 0x10000 ? 3 : 4;
    }
    return n;
  }
  const isObj = (v) => !!v && typeof v === "object" && !Array.isArray(v);
  const keysAre = (o, want) => Object.keys(o).sort().join(",") === want;

  // The asked origin, exactly as Rust built it ("https://host" or "https://host:port"), else null.
  function wantHost(origin) {
    if (typeof origin !== "string" || origin.length > 300) return null;
    let u;
    try {
      u = new URL(origin);
    } catch (_e) {
      return null;
    }
    if (u.protocol !== "https:" || u.username || u.password || u.origin !== origin || u.hostname.endsWith(".")) return null;
    return u.host;
  }

  // One site string from Apple ("example.com", "example.com:8443" or a full https address) as
  // host[:port], or null. http sites, user info and anything odd never match.
  function siteHost(s) {
    if (typeof s !== "string" || s.length === 0 || s.length > 2048) return null;
    let u;
    try {
      u = new URL(s.includes("://") ? s : "https://" + s);
    } catch (_e) {
      return null;
    }
    if (u.protocol !== "https:" || u.username || u.password) return null;
    return u.host;
  }

  // A login saved for the page's host, or for the bare domain when the page is its www. host
  // (fcpeuro.com fills on www.fcpeuro.com). Any other subdomain gets only its own logins.
  const fits = (site, host) => site === host || (!host.includes(":") && host === "www." + site);
  const forHost = (e, host) => isObj(e) && Array.isArray(e.sites) && e.sites.some((s) => { const h = siteHost(s); return h !== null && fits(h, host); });

  function entriesOf(data) {
    if (Array.isArray(data.Entries)) return data.Entries;
    const all = [];
    for (const k of Object.keys(data)) if (/^Entry_[0-9]+$/.test(k)) all.push(data[k]);
    return all;
  }

  // Apple's reply: payload {SMSG} where SMSG is JSON text or already an object (Apple's parseSMSG
  // takes both; with shouldUseBase64 the helper sends an object). Each failure has its own word.
  function readReply(payload) {
    let pl = payload;
    if (typeof pl === "string") {
      try {
        pl = JSON.parse(pl);
      } catch (_e) {
        return { ok: false, error: "reply payload is not json" };
      }
    }
    if (!isObj(pl)) return { ok: false, error: "reply has no payload" };
    const smsg = pl.SMSG;
    if (typeof smsg !== "string" && !isObj(smsg)) return { ok: false, error: "reply has no smsg" };
    let text;
    try {
      text = g_secretSession.parseSMSG(smsg);
    } catch (_e) {
      return { ok: false, error: "reply did not decrypt" };
    }
    let data = text;
    if (typeof text === "string") {
      try {
        data = JSON.parse(text);
      } catch (_e) {
        return { ok: false, error: "reply is not json" };
      }
    }
    return isObj(data) && typeof data.STATUS === "number" ? { ok: true, data: data } : { ok: false, error: "reply has no status" };
  }

  function onReply(m) {
    try {
      if (isObj(m) && m.cmd === 14) helloSeen = true;
      if (!isObj(m) || ![4, 5, 16, 17].includes(m.cmd)) return;
      if (!pending || poisoned || pending.cmd !== m.cmd) {
        poison(); // a reply nobody asked for: late, of the other kind, or from another sender
        return;
      }
      const p = pending;
      pending = null;
      clearTimeout(p.timer);
      p.resolve(readReply(m.payload));
    } catch (_e) {
      /* never throw on the native port */
    }
  }

  // A second native port, opened by anyone after the bridge hooked the first, stops the bridge.
  function watchConnect() {
    try {
      const rt = typeof chrome !== "undefined" && chrome ? chrome.runtime : null;
      if (rt && typeof rt.connectNative === "function") {
        const real = rt.connectNative;
        rt.connectNative = function () {
          if (hooked) poison();
          return real.apply(this, arguments);
        };
      }
      if (rt && typeof rt.sendNativeMessage === "function") {
        const realOne = rt.sendNativeMessage;
        rt.sendNativeMessage = function (_host, m) {
          if (is16(m)) return undefined; // dropped quietly, as on the port
          if (isAsk(m)) poison();
          return realOne.apply(this, arguments);
        };
      }
    } catch (_e) {
      /* the port checks below still hold */
    }
  }

  function hook() {
    try {
      if (!port() && typeof connectToBackgroundNativeAppAndSetUpListeners === "function") connectToBackgroundNativeAppAndSetUpListeners();
      const p = port();
      if (hooked && p !== hooked) {
        poison(); // Apple's port was replaced: a second port
      } else if (p && !hooked && p.onMessage && typeof p.onMessage.addListener === "function" && typeof p.postMessage === "function") {
        const real = p.postMessage;
        const wrapped = function (m) {
          if (!sending && isCode(m)) {
            if (!is16(m)) poison();
            return undefined; // never sent: its reply could answer the bridge's own request
          }
          if (!sending && isAsk(m)) poison();
          return real.apply(p, arguments);
        };
        p.postMessage = wrapped; // throws in strict mode if it cannot be set
        if (p.postMessage !== wrapped) return false;
        p.onMessage.addListener(onReply);
        hooked = p;
      }
    } catch (_e) {
      /* reported through info(); a port that cannot be watched is never hooked */
    }
    return hooked !== null && hooked === port();
  }

  function info() {
    return {
      state: typeof st() === "string" ? st() : null,
      port: hook(),
      hello: helloed(),
      strong: strongCap(),
      codes: codesCap(),
      busy: pending !== null,
    };
  }

  function challenge() {
    if (typeof ChallengePIN !== "function" || typeof resetTheSession !== "function" || typeof ContextState === "undefined") return { ok: false, error: "pairing unavailable" };
    if (pending) return { ok: false, error: "busy" };
    if (!helloed()) return { ok: false, error: "not ready" };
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
    if (typeof PINSet !== "function" || typeof ContextState === "undefined" || st() !== ContextState.MSG1Set) return { ok: false, error: "not waiting for a code" };
    try {
      PINSet(code);
      return { ok: true };
    } catch (_e) {
      return { ok: false, error: "code step failed" };
    }
  }

  // One request for `origin`, shaped as Apple's background.js sends it: cmd 4 (GetLoginNames4URL,
  // ACT 5 ghost search: names only, no Touch ID) or cmd 5 (CmdGetPassword4LoginName, ACT 2 with
  // the username: Apple's helper asks Touch ID here). Both carry the bare hostname, never "https://".
  function ask(cmd, origin, user) {
    const bad = (error) => Promise.resolve({ ok: false, error: error });
    if (poisoned) return bad("stopped");
    if (st() !== "SessionKeySet") return bad("unpaired");
    if (typeof g_secretSession === "undefined" || !g_secretSession || !hook()) return bad(poisoned ? "stopped" : "not ready");
    if (poisoned) return bad("stopped");
    if (pending) return bad("busy");
    let host, smsg;
    try {
      host = new URL(origin).hostname;
      smsg = g_secretSession.createSMSG(JSON.stringify(cmd === 4 ? { ACT: 5, URL: host } : { ACT: 2, URL: host, USR: user }));
    } catch (_e) {
      return bad("could not wrap the request");
    }
    if (typeof smsg !== "string") return bad("could not wrap the request");
    const msg =
      cmd === 4
        ? { cmd: 4, url: host, tabId: 0, frameId: 0, payload: JSON.stringify({ QID: "CmdGetLoginNames4URL", SMSG: smsg }) }
        : { cmd: 5, tabId: 0, frameId: 0, url: host, payload: JSON.stringify({ QID: "CmdGetPassword4LoginName", SMSG: smsg }) };
    return wait(cmd, msg, cmd === 5 ? PASSWORD_MS : TIMEOUT_MS);
  }

  // Send `msg` (cmd `cmd`) and wait at most `ms` for its reply. Only one at a time (`pending`).
  function wait(cmd, msg, ms) {
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (pending && pending.timer === timer) {
          pending = null;
          poison(); // its reply may still come
          resolve({ ok: false, error: "helper timed out" });
        }
      }, ms);
      pending = { cmd: cmd, resolve: resolve, timer: timer };
      try {
        sending = true;
        hooked.postMessage(msg);
      } catch (_e) {
        clearTimeout(timer);
        pending = null;
        poison(); // the message may have gone out anyway
        resolve({ ok: false, error: "could not reach the helper" });
      } finally {
        sending = false;
      }
    });
  }

  // STATUS 0 gives the entries for `host`; 3 (no results) gives none; anything else is an error.
  function matching(r, host) {
    if (!r.ok) return r;
    const data = r.data;
    r.data = null;
    // Apple's names reply says whether its helper will ask Touch ID at the password request. Only a
    // literal true counts; missing or anything else is false, so Iron asks itself (fail closed).
    const auth = data.RequiresUserAuthenticationToFill === true;
    if (data.STATUS === 3) return { ok: true, list: [], auth: auth };
    if (data.STATUS !== 0) return { ok: false, error: "helper error" };
    const all = entriesOf(data);
    const list = all.filter((e) => forHost(e, host));
    return all.length > 0 && list.length === 0 ? { ok: false, error: "none for this site" } : { ok: true, list: list, auth: auth };
  }

  async function usernames(a) {
    if (!isObj(a) || !keysAre(a, "origin")) return { ok: false, error: "malformed" };
    const host = wantHost(a.origin);
    if (host === null) return { ok: false, error: "malformed" };
    const m = matching(await ask(4, a.origin, ""), host);
    if (!m.ok) return m;
    const names = [];
    for (const e of m.list) {
      // A name Rust would refuse is skipped, not a reason to fail the whole reply.
      if (typeof e.USR === "string" && e.USR !== NEVER_SAVED && bytes(e.USR) <= MAX_NAME && !names.includes(e.USR)) names.push(e.USR);
    }
    if (names.length > MAX_NAMES) return { ok: false, error: "too many" };
    return { ok: true, names: names, auth: m.auth };
  }

  async function password(a) {
    if (!isObj(a) || !keysAre(a, "origin,username") || typeof a.username !== "string" || bytes(a.username) > MAX_NAME) return { ok: false, error: "malformed" };
    const host = wantHost(a.origin);
    if (host === null) return { ok: false, error: "malformed" };
    const m = matching(await ask(5, a.origin, a.username), host);
    if (!m.ok) return m;
    const found = [];
    for (const e of m.list) {
      if (e.USR === a.username && typeof e.PWD === "string" && e.PWD.length > 0 && bytes(e.PWD) <= MAX_SECRET && e.PWD !== NOT_INCLUDED && !found.includes(e.PWD)) found.push(e.PWD);
    }
    if (found.length === 0) return { ok: false, error: "no login" };
    if (found.length > 1) return { ok: false, error: "ambiguous" };
    return { ok: true, password: found[0] };
  }

  // Phase 6 step 4: verification codes, in the shape of Apple's background.js (getOneTimeCodes and
  // didFillOneTimeCode). The frame URL is the asked origin plus "/" (the shape the live spike sent;
  // no path or query leaves Iron). cmd 16 (ACT 5, QID CmdGetOneTimeCodes) lists the codes; only
  // "totp" entries (Apple sends cmd 17 for those only) whose domain is the asked host (or its bare
  // domain on www, as for logins) count. Only usernames cross; any code in the list stays here.
  // cmd 17 (ACT 2, QID CmdDidFillOneTimeCode) for one of those usernames, once per list; its reply's
  // entry with the same source, username and domain (Apple's own match) gives the code, and only 4
  // to 10 ASCII digits are given out.
  const MAX_CODES = 50;
  const userOf = (e) => (typeof e.username === "string" ? e.username : e.username === undefined || e.username === null ? "" : null);
  function codeMsg(cmd, host, user) {
    const body = { ACT: cmd === 16 ? 5 : 2, TYPE: "oneTimeCodes", frameURLs: ["https://" + host + "/"] };
    if (user) body.username = user;
    const smsg = g_secretSession.createSMSG(JSON.stringify(body));
    if (typeof smsg !== "string") throw new Error("wrap");
    return { cmd: cmd, tabId: 0, frameId: 0, payload: JSON.stringify({ QID: cmd === 16 ? "CmdGetOneTimeCodes" : "CmdDidFillOneTimeCode", SMSG: smsg }) };
  }
  function codeReady() {
    if (poisoned) return "stopped";
    if (st() !== "SessionKeySet") return "unpaired";
    if (!codesCap() || typeof g_secretSession === "undefined" || !g_secretSession || !hook()) return poisoned ? "stopped" : "not ready";
    if (pending) return "busy";
    return null;
  }

  async function codes(a) {
    if (!isObj(a) || !keysAre(a, "origin")) return { ok: false, error: "malformed" };
    const host = wantHost(a.origin);
    if (host === null) return { ok: false, error: "malformed" };
    const no = codeReady();
    if (no) return { ok: false, error: no };
    lastCodes = null;
    let msg;
    try {
      msg = codeMsg(16, host, "");
    } catch (_e) {
      return { ok: false, error: "could not wrap the request" };
    }
    const r = await wait(16, msg, TIMEOUT_MS);
    if (!r.ok) return r;
    const data = r.data;
    r.data = null;
    const auth = data.RequiresUserAuthenticationToFill === true;
    if (data.STATUS === 3) return { ok: true, names: [], auth: auth };
    if (data.STATUS !== 0) return { ok: false, error: "helper error" };
    const list = [];
    for (const e of entriesOf(data)) {
      if (!isObj(e) || e.source !== "totp") continue;
      const u = userOf(e), d = siteHost(e.domain);
      if (u === null || bytes(u) > MAX_NAME || d === null || !fits(d, host) || list.some((x) => x.username === u)) continue;
      list.push({ username: u, domain: e.domain });
    }
    if (list.length > MAX_CODES) return { ok: false, error: "too many" };
    lastCodes = { host: host, list: list };
    return { ok: true, names: list.map((x) => x.username), auth: auth };
  }

  async function code(a) {
    if (!isObj(a) || !keysAre(a, "origin,username") || typeof a.username !== "string" || bytes(a.username) > MAX_NAME) return { ok: false, error: "malformed" };
    const host = wantHost(a.origin);
    if (host === null) return { ok: false, error: "malformed" };
    const no = codeReady();
    if (no) return { ok: false, error: no };
    // One cmd 17 per list, for a name that list had (on this host).
    const e = lastCodes && lastCodes.host === host ? lastCodes.list.find((x) => x.username === a.username) : null;
    lastCodes = null;
    if (!e) return { ok: false, error: "no code" };
    let msg;
    try {
      msg = codeMsg(17, host, e.username);
    } catch (_e) {
      return { ok: false, error: "could not wrap the request" };
    }
    // Apple's helper may ask Touch ID here, so a person's time counts.
    const r = await wait(17, msg, PASSWORD_MS);
    if (!r.ok) return r;
    const data = r.data;
    r.data = null;
    if (data.STATUS === 3) return { ok: false, error: "no code" };
    // Another status: no code, the helper stays (Rust logs the number, nothing else).
    if (data.STATUS !== 0) return { ok: false, error: "no code", status: Number.isSafeInteger(data.STATUS) ? data.STATUS : -1 };
    const hit = entriesOf(data).find((x) => isObj(x) && x.source === "totp" && userOf(x) === e.username && x.domain === e.domain);
    const c = hit ? hit.code : null;
    if (typeof c !== "string" || !/^[0-9]{4,10}$/.test(c)) return { ok: false, error: "no code" };
    return { ok: true, code: c };
  }

  // Phase 6 step 3: Apple's own cmd 13 (launchPasswordsAppToNewPasswordSheet in background.js): open the
  // Passwords app's New Password sheet for the asked origin. A plain message (no secret session, no
  // reply Apple's code or this bridge reads), so it cannot disturb the one-request-at-a-time rule
  // for cmd 4 and 5. Only for a paired, hello-confirmed helper that said it can.
  function strong(a) {
    if (!isObj(a) || !keysAre(a, "origin") || wantHost(a.origin) === null) return { ok: false, error: "malformed" };
    if (poisoned) return { ok: false, error: "stopped" };
    if (st() !== "SessionKeySet") return { ok: false, error: "unpaired" };
    if (!strongCap() || !hook()) return { ok: false, error: "not ready" };
    try {
      sending = true;
      hooked.postMessage({ cmd: 13, newPasswordWithSuggestedURL: a.origin });
    } catch (_e) {
      poison();
      return { ok: false, error: "could not reach the helper" };
    } finally {
      sending = false;
    }
    return { ok: true };
  }

  // Phase 6 step 2: Apple's own save (background.js [70984]): cmd 6, QID CmdSetPassword4LoginName_URL,
  // ACT 4 (MaybeAdd) with empty URL, USR and PWD and the login in NURL (the bare host, with a port if
  // it has one), NUSR and NPWD. The helper decides add or update and asks Ali with its own dialog or
  // Touch ID. No reply came in the live run (28/11/26) and Apple's code reads none, so none is waited
  // for (a late one is ignored: onReply reads only 4 and 5). Rust confirms with a names read-back.
  function save(a) {
    const bad = (error) => ({ ok: false, error: error });
    if (!isObj(a) || !keysAre(a, "origin,password,username") || typeof a.username !== "string" || typeof a.password !== "string") return bad("malformed");
    // Never a login with no username (Apple would store a nameless entry).
    if (a.username.length === 0 || bytes(a.username) > MAX_NAME || a.password.length === 0 || bytes(a.password) > MAX_SECRET) return bad("malformed");
    const host = wantHost(a.origin);
    if (host === null) return bad("malformed");
    if (poisoned) return bad("stopped");
    if (st() !== "SessionKeySet") return bad("unpaired");
    if (typeof g_secretSession === "undefined" || !g_secretSession || !hook()) return bad(poisoned ? "stopped" : "not ready");
    if (pending) return bad("busy");
    let smsg;
    try {
      smsg = g_secretSession.createSMSG(JSON.stringify({ ACT: 4, URL: "", USR: "", PWD: "", NURL: host, NUSR: a.username, NPWD: a.password }));
    } catch (_e) {
      return bad("could not wrap the request");
    }
    if (typeof smsg !== "string") return bad("could not wrap the request");
    try {
      sending = true;
      hooked.postMessage({ cmd: 6, tabId: 0, frameId: 0, payload: JSON.stringify({ QID: "CmdSetPassword4LoginName_URL", SMSG: smsg }) });
    } catch (_e) {
      poison(); // it may have gone out anyway
      return bad("could not reach the helper");
    } finally {
      sending = false;
    }
    return { ok: true };
  }

  Object.defineProperty(globalThis, "__ironpw", {
    value: Object.freeze({ info: info, challenge: challenge, pin: pin, usernames: usernames, password: password, strong: strong, save: save, codes: codes, code: code }),
    writable: false,
    configurable: false,
    enumerable: false,
  });
  watchConnect();
  hook();
  return "ok";
})()
