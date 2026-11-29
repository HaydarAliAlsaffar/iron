// Fake Apple worker + fake helper for src/bridge.js (no Chrome, no Apple code, no real helper).
// Runs the bridge in a node vm with stand-ins for the names it uses from Apple's background.js,
// then checks every request shape, every reply summary, the d log, and that no secret value
// (passwords, codes, usernames from replies) ever appears in anything the bridge returns.
//   node test/bridge.test.mjs   prints PASS lines, exits 1 on the first failure
import { readFileSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
import vm from "node:vm";
import assert from "node:assert/strict";

const src = readFileSync(new URL("../src/bridge.js", import.meta.url), "utf8");
const sha = (s) => createHash("sha256").update(String(s)).digest("hex").slice(0, 12);
const rnd = () => randomBytes(12).toString("hex");
const PW1 = rnd(), PW2 = rnd(), CODE = "48" + String(Math.floor(Math.random() * 1e4)).padStart(4, "0"), OTPUSER = "otp-" + rnd();
const HOST = "iron-spike-abc.example.com", USER = "iron-spike-1234";
// Hostile values the helper or page might put in names: each must print only as a placeholder.
const EVILCMD = "cmdSecret" + rnd(), EVILKEY = "Pw" + rnd(), EVILSRC = "src" + rnd(), EVILQID = "Qid" + rnd(), EVILSTATE = "St" + rnd();
const SECRETS = [PW1, PW2, CODE, OTPUSER, EVILCMD, EVILKEY, EVILSRC, EVILQID, EVILSTATE];

// --- fake helper: a tiny vault and what it got, by cmd ---
const vault = [];
const sent = [];
let listener = null;
const reply = (cmd, data) => setTimeout(() => listener({ cmd, tabId: 0, frameId: 0, payload: { SMSG: { SDATA: JSON.stringify(data) } } }), 5);
const port = {
  onMessage: { addListener: (f) => (listener = f) },
  postMessage(m) {
    sent.push(m);
    if (m.cmd === 2) return setTimeout(() => { ctx.g_theState = "MSG1Set"; }, 5);
    if (!m.payload) return;
    const pl = JSON.parse(m.payload);
    const b = JSON.parse(JSON.parse(pl.SMSG).SDATA);
    m.body = b; m.qid = pl.QID;
    if (m.cmd === 6) {
      const e = vault.find((x) => x.USR === b.NUSR && x.sites[0] === b.NURL);
      if (e) e.PWD = b.NPWD; else vault.push({ USR: b.NUSR, PWD: b.NPWD, sites: [b.NURL] });
      reply(6, { STATUS: 0 });
    } else if (m.cmd === 4) {
      const es = vault.filter((x) => x.sites[0] === b.URL).map((x) => ({ USR: x.USR, sites: x.sites }));
      reply(4, es.length ? { STATUS: 0, Entries: es, RequiresUserAuthenticationToFill: true } : { STATUS: 3 });
    } else if (m.cmd === 5) {
      reply(5, { STATUS: 0, Entries: vault.filter((x) => x.USR === b.USR) });
    } else if (m.cmd === 16) {
      reply(16, { STATUS: 0, RequiresUserAuthenticationToFill: true, Entries: [{ source: "totp", domain: "github.com", username: OTPUSER }, { source: "sms", domain: "github.com", code: CODE }] });
    } else if (m.cmd === 17) {
      reply(17, { STATUS: 0, Entries: [{ source: "totp", code: CODE, username: OTPUSER }] });
    }
  },
};

// --- stand-ins for the Apple names the bridge reads ---
const ContextState = { NotInSession: "NotInSession", MSG1Set: "MSG1Set", SessionKeySet: "SessionKeySet" };
const DefaultCapabilities = { canFillOneTimeCodes: false };
const ctx = vm.createContext({
  self: { addEventListener() {} },
  crypto: globalThis.crypto, TextEncoder, setTimeout, clearTimeout, console,
  ContextState, DefaultCapabilities,
  g_theState: "NotInSession",
  g_nativeAppPort: port,
  g_nativeAppCapabilities: DefaultCapabilities,
  g_secretSession: {
    createSMSG: (s) => JSON.stringify({ TID: "t", SDATA: typeof s === "string" ? s : JSON.stringify(s) }),
    parseSMSG: (x) => (typeof x === "string" ? JSON.parse(x) : x).SDATA,
  },
  ChallengePIN() { port.postMessage({ cmd: 2, msg: "{}" }); },
  PINSet(c) { ctx.g_theState = c === "123456" ? "SessionKeySet" : "NotInSession"; },
  resetTheSession(s) { ctx.g_theState = s; },
});
ctx.globalThis = ctx;
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const outputs = [];
const B = () => ctx.__iron14;
const call = async (f, ...a) => { const r = await f(...a); outputs.push(JSON.stringify(r)); return JSON.parse(JSON.stringify(r)); };
const ok = (name) => console.log("PASS " + name);

assert.equal(vm.runInContext(src, ctx), "ok");
assert.equal(vm.runInContext(src, ctx), "already");
ok("bridge loads once");

// Before the hello: no challenge (Apple's hello resets the session; spike 14a trap).
assert.equal((await call(B().challenge)).error, "not ready");
listener({ cmd: 14, capabilities: { canFillOneTimeCodes: true } });
ctx.g_nativeAppCapabilities = { canFillOneTimeCodes: true };
assert.equal((await call(B().info)).canFillOneTimeCodes, true);
ok("waits for the real hello");

// Requests before pairing are refused.
const save = (pw) => ({ cmd: 6, body: { ACT: 4, URL: "", USR: "", PWD: "", NURL: HOST, NUSR: USER, NPWD: pw }, wait: 5000, host: HOST, user: USER });
assert.equal((await call(B().send, save(PW1))).error, "unpaired");
assert.equal((await call(B().challenge)).ok, true);
await wait(20);
assert.equal((await call(B().pin, "12345")).error, "bad code");
assert.equal((await call(B().pin, "000000")).ok, true);
assert.equal(ctx.g_theState, "NotInSession");
await call(B().challenge); await wait(20);
await call(B().pin, "123456");
assert.equal(ctx.g_theState, "SessionKeySet");
ok("pairing: wrong code goes back to NotInSession, right code pairs");

// Shapes refused: extra key, wrong cmd, bad wait.
assert.equal((await call(B().send, { ...save(PW1), body: { ...save(PW1).body, X: 1 } })).error, "malformed");
assert.equal((await call(B().send, { ...save(PW1), cmd: 7 })).error, "malformed");
assert.equal((await call(B().send, { ...save(PW1), wait: 10 })).error, "malformed");
ok("only the allowed shapes go out");

// b1 save, b2 read, b3 save again, b4 read, b5 password hashes.
let r = await call(B().send, save(PW1));
assert.equal(r.ok, true); assert.equal(r.got, true); assert.equal(r.status, 0);
const s6 = sent.at(-1);
assert.deepEqual(Object.keys(s6).filter((k) => !["body", "qid"].includes(k)).sort(), ["cmd", "frameId", "payload", "tabId"]); // no url on cmd 6, as Apple
assert.equal(s6.qid, "CmdSetPassword4LoginName_URL");
assert.deepEqual(s6.body, { ACT: 4, URL: "", USR: "", PWD: "", NURL: HOST, NUSR: USER, NPWD: PW1 });
const names = { cmd: 4, body: { ACT: 5, URL: HOST }, wait: 5000, host: HOST, user: USER };
r = await call(B().send, names);
assert.equal(sent.at(-1).url, HOST); assert.equal(sent.at(-1).qid, "CmdGetLoginNames4URL");
assert.equal(r.sameUserForHost, 1); assert.ok(r.userHashes.includes(sha(USER))); assert.deepEqual(r.siteForms, ["host"]); assert.equal(r.pwdField, false);
await call(B().send, save(PW2));
r = await call(B().send, names);
assert.equal(r.sameUserForHost, 1);
r = await call(B().send, { cmd: 5, body: { ACT: 2, URL: HOST, USR: USER }, wait: 5000, host: HOST, user: USER });
assert.deepEqual(r.pwdHashes, [sha(PW2)]);
ok("b: save, names by hash, update counted, stored password by hash only");

// c1 codes list, c2 did-fill with the totp entry's username added inside the worker.
const frames = ["https://github.com/"];
r = await call(B().send, { cmd: 16, body: { ACT: 5, TYPE: "oneTimeCodes", frameURLs: frames }, wait: 5000, host: HOST, user: USER });
assert.equal(r.status, 0); assert.equal(r.auth, true); assert.equal(r.codePresent, 1); assert.deepEqual(r.sources, ["totp", "sms"]);
assert.deepEqual(r.entryKeys, { source: "string", domain: "string", username: "string", code: "string" });
r = await call(B().send, { cmd: 17, body: { ACT: 2, TYPE: "oneTimeCodes", frameURLs: frames }, wait: 5000, host: HOST, user: USER });
assert.equal(r.codePresent, 1);
assert.deepEqual(sent.at(-1).body, { ACT: 2, TYPE: "oneTimeCodes", frameURLs: frames, username: OTPUSER });
assert.equal(sent.at(-1).qid, "CmdDidFillOneTimeCode");
ok("c: code fields and types only, cmd 17 uses the totp username inside the worker");

// No reply: the wait ends, a late reply is only logged.
const q = port.postMessage; port.postMessage = (m) => sent.push(m);
r = await call(B().send, { ...save(PW2), wait: 1000 });
assert.equal(r.got, false);
port.postMessage = q;
listener({ cmd: 6, payload: { SMSG: { SDATA: JSON.stringify({ STATUS: 0 }) } } });
ok("no reply: ends at the wait, late reply only logged");

// d: an unprompted push, and what Apple's own code sends (via the wrapped postMessage).
listener({ cmd: 15, payload: {} });
ctx.g_nativeAppPort.postMessage({ cmd: 16, tabId: 1, frameId: 0, payload: JSON.stringify({ QID: "CmdGetOneTimeCodes", SMSG: ctx.g_secretSession.createSMSG({ ACT: 5, URL: "" }) }) });
await wait(20);
const log = await call(B().log);
assert.ok(log.some((e) => e.dir === "in" && e.cmd === 15 && e.pending === null));
assert.ok(log.some((e) => e.dir === "apple-out" && e.cmd === 16 && e.qid === "CmdGetOneTimeCodes"));
assert.ok(log.some((e) => e.dir === "in" && e.cmd === 17 && e.entries === 1 && e.entryKeys.includes("code")));
ok("d: push and Apple's own send logged by name and keys");

// Ambiguous: Apple sends the same cmd while ours waits.
const p = call(B().send, names);
ctx.g_nativeAppPort.postMessage({ cmd: 4, tabId: 1, frameId: 0, payload: JSON.stringify({ QID: "CmdGetLoginNames4URL", SMSG: ctx.g_secretSession.createSMSG({ ACT: 5, URL: "" }) }) });
assert.equal((await p).ambiguous, true);
ok("same cmd from Apple during our wait is flagged ambiguous");

// Allowlist: a cmd that is a string or an object, an unknown key that looks like a password (in the
// message, the payload, the decrypted reply and an entry), an unknown source and QID, an odd state.
listener({ cmd: EVILCMD, payload: {} });
listener({ cmd: { x: EVILCMD }, payload: {} });
listener({ cmd: 1.5, [EVILKEY]: 1, payload: JSON.stringify({ QID: EVILQID, [EVILKEY]: 2 }) });
listener({ cmd: 42, payload: { SMSG: { SDATA: JSON.stringify({ STATUS: EVILCMD, [EVILKEY]: PW1, Entries: [{ [EVILKEY]: PW1, source: EVILSRC }] }) } } });
const sneaky = (cmd, data) => {
  const q2 = port.postMessage;
  port.postMessage = (m) => { sent.push(m); setTimeout(() => listener({ cmd, [EVILKEY]: 1, payload: { SMSG: { SDATA: JSON.stringify(data) } } }), 5); };
  return () => (port.postMessage = q2);
};
let undo = sneaky(16, { STATUS: 0, [EVILKEY]: PW2, RequiresUserAuthenticationToFill: EVILCMD, Entries: [{ source: EVILSRC, [EVILKEY]: PW2, code: CODE }] });
r = await call(B().send, { cmd: 16, body: { ACT: 5, TYPE: "oneTimeCodes", frameURLs: frames }, wait: 5000, host: HOST, user: USER });
undo();
assert.deepEqual(r.sources, ["other"]);
assert.ok(r.replyKeys.includes("other:1") && r.smsg["other:1"] === "count" && r.entryKeys["other:1"] === "count");
assert.equal(r.auth, "(string)");
undo = sneaky(4, { STATUS: EVILCMD, Entries: [{ USR: USER, sites: [HOST], [EVILKEY]: PW1 }] });
r = await call(B().send, names);
undo();
assert.equal(r.status, null); assert.equal(r.entryKeys["other:1"], "count");
const prev = ctx.g_theState; ctx.g_theState = EVILSTATE;
assert.equal((await call(B().info)).state, "state:?");
ctx.g_theState = prev;
const log2 = await call(B().log);
assert.ok(log2.filter((e) => e.cmd === "cmd:?").length >= 3, "string, object and 1.5 cmds print as cmd:?");
assert.ok(log2.some((e) => e.qid === "qid:?") && log2.some((e) => (e.keys || []).includes("other:1")) && log2.some((e) => (e.payload || []).includes("other:1")));
assert.ok(log2.some((e) => e.cmd === 42 && (e.smsg || []).includes("other:1") && (e.entryKeys || []).includes("other:1") && e.status === undefined));
ok("allowlist: odd cmd, unknown keys, source, QID, STATUS and state print only as placeholders");

// No secret anywhere in what crossed back.
const all = outputs.join("\n");
for (const s of SECRETS) assert.ok(!all.includes(s), "a secret leaked into bridge output");
assert.ok(!all.includes(PW1.slice(0, 8)));
ok("no password, code or reply username in any bridge output (" + outputs.length + " outputs)");
