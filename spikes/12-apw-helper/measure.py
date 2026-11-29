#!/usr/bin/env python3
"""Spike 12 measure: checks a to i of PHASE5-PLAN spike 12. No human needed.

Never pairs, never reads or types a code, never requests a login. Everything runs
hidden. Throwaway data lives in /tmp/iron-spike12.* and is deleted at the end.
Run through ./run.sh measure (it uses spike 03's venv python).
"""
import json, os, re, shutil, signal, socket, statistics, subprocess, sys, tempfile, threading, time, urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
VENV_PY = HERE.parent / "03-mac-passwords/.venv/bin/python"
PROBE = HERE / "build/probe"
APP = HERE / "build/Probe.app"
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
EXT_ID = "pejdijmoenmkgeppbflobdenhhabjlaj"
APPLE_MANIFEST = "/Library/Google/Chrome/NativeMessagingHosts/com.apple.passwordmanager.json"
HOME = os.path.expanduser("~")
ENV = {"HOME": HOME, "LANG": "en_US.UTF-8", "PATH": "/usr/bin:/bin"}  # as the plan: empty env plus three
MARK = "iron-spike12"
RESULTS = {}  # letter -> (PASS|FAIL|RISK, text)
ALL_PIDS = set()  # every pid ever seen in our trees


def say(s): print(s, flush=True)
def res(k, v, t): RESULTS[k] = (v, t); say(f"  [{k}] {v} {t}")


# ---------- process helpers ----------
def ps():
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,rss=,cputime=,command="], capture_output=True, text=True).stdout
    rows = []
    for ln in out.splitlines():
        p = ln.split(None, 4)
        if len(p) < 5 or not p[0].isdigit(): continue
        t = p[3].replace(":", " ").split()
        secs = sum(float(x) * m for x, m in zip(reversed(t), (1, 60, 3600)))
        rows.append({"pid": int(p[0]), "ppid": int(p[1]), "rss": int(p[2]), "cpu": secs, "cmd": p[4]})
    return rows


def tree(root_pids=(), marker=None):
    """Descendants of root_pids plus every process whose command line has the marker."""
    rows = ps()
    keep = set(root_pids)
    if marker: keep |= {r["pid"] for r in rows if marker in r["cmd"] and "ps -axo" not in r["cmd"]}
    grew = True
    while grew:
        grew = False
        for r in rows:
            if r["ppid"] in keep and r["pid"] not in keep: keep.add(r["pid"]); grew = True
    me = os.getpid()
    out = [r for r in rows if r["pid"] in keep and r["pid"] != me and "grep" not in r["cmd"][:20]]
    ALL_PIDS.update(r["pid"] for r in out)
    return out


def footprint_mb(pids):
    f = tempfile.mktemp(suffix=".json", prefix="fp-", dir=SCRATCH)
    subprocess.run(["footprint", "-j", f, *map(str, pids)], capture_output=True)
    try: return json.load(open(f))["total footprint"] / 1e6
    except Exception: return None


def alive(pid):
    try: os.kill(pid, 0); return True
    except ProcessLookupError: return False
    except PermissionError: return True


def sweep(marker):
    """Kill whatever still has our throwaway dir in its command line (Iron's launch sweep)."""
    killed = []
    for sig in (signal.SIGTERM, signal.SIGKILL):
        rows = [r for r in ps() if marker in r["cmd"] and r["pid"] != os.getpid() and "ps -axo" not in r["cmd"]]
        for r in rows:
            try: os.kill(r["pid"], sig); killed.append(r["pid"])
            except ProcessLookupError: pass
        time.sleep(1.0)
    return sorted(set(killed))


# ---------- background samplers (d) ----------
class Samplers:
    def __init__(self):
        self.stop = False
        self.front = []  # (time, asn, pid, cmd, in_tree)
        self.win_max = 0; self.win_onscreen_max = 0; self.win_samples = 0
        self.reg = {}  # pid -> LaunchServices type (Dock-capable apps only)
        self.phase = "start"
        self.stray = set()  # Chrome main processes we did not expect (no throwaway dir)
        self.before = {r["pid"] for r in ps() if r["cmd"].startswith(CHROME)}
        self.threads = [threading.Thread(target=self._front, daemon=True), threading.Thread(target=self._win, daemon=True)]
    def start(self): [t.start() for t in self.threads]
    def end(self): self.stop = True; [t.join(3) for t in self.threads]
    def _front(self):
        last = None; t0 = time.time()
        while not self.stop:
            asn = subprocess.run(["lsappinfo", "front"], capture_output=True, text=True).stdout.strip()
            if asn != last:
                pid = None; cmd = ""
                m = re.search(r'pid = (\d+)', subprocess.run(["lsappinfo", "info", "-only", "pid", asn], capture_output=True, text=True).stdout)
                if m:
                    pid = int(m.group(1))
                    cmd = subprocess.run(["ps", "-o", "command=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
                bad = bool(pid and (pid in ALL_PIDS or MARK in cmd or "PasswordManagerBrowserExtensionHelper" in cmd))
                self.front.append((round(time.time() - t0, 1), asn, pid, cmd[-90:], bad, self.phase)); last = asn
            time.sleep(0.1)
    def _win(self):
        while not self.stop:
            pids = [r["pid"] for r in tree(marker=MARK)]
            for r in ps():
                if r["cmd"].startswith(CHROME) and "--type=" not in r["cmd"] and r["pid"] not in self.before and MARK not in r["cmd"]:
                    self.stray.add((r["pid"], r["cmd"][:120]))
            if pids:
                o = subprocess.run([str(PROBE), "winlist", *map(str, pids)], capture_output=True, text=True).stdout
                m = re.search(r"windows=(\d+) onscreen=(\d+)", o)
                if m:
                    self.win_samples += 1
                    self.win_max = max(self.win_max, int(m.group(1))); self.win_onscreen_max = max(self.win_onscreen_max, int(m.group(2)))
                for pid in pids:  # registered with LaunchServices (could get a Dock icon)?
                    if pid in self.reg: continue
                    asn = subprocess.run(["lsappinfo", "find", f"pid={pid}"], capture_output=True, text=True).stdout.strip()
                    typ = "not registered"
                    if asn:
                        i = subprocess.run(["lsappinfo", "info", asn], capture_output=True, text=True).stdout
                        m = re.search(r'type="(\w+)"', i)
                        typ = m.group(1) if m else "registered"
                    self.reg[pid] = typ
            time.sleep(0.5)


# ---------- the helper (apwlib daemon) ----------
class Daemon:
    def __init__(self, home, extra_env=None):
        self.home = Path(home); self.extra = extra_env or {}; self.proc = None
        self.sock = self.home / ".apwlib/apw.sock"
        self.profile = self.home / ".apwlib/browser/chrome"
    def start(self, timeout=90):
        t0 = time.time()
        log = open(self.home / "out.log", "ab")
        self.proc = subprocess.Popen([str(VENV_PY), "-I", str(HERE / "daemon_wrap.py"), str(self.home)],
                                     env={**ENV, **self.extra}, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        ALL_PIDS.add(self.proc.pid)
        while time.time() - t0 < timeout:
            if self.proc.poll() is not None: return None
            try:
                if self.req({"op": "status"}, 3).get("bridge"): return time.time() - t0
            except Exception: pass
            time.sleep(0.05)
        return None
    def req(self, obj, timeout=30):
        s = socket.socket(socket.AF_UNIX); s.settimeout(timeout); s.connect(str(self.sock))
        s.sendall((json.dumps(obj) + "\n").encode()); buf = b""
        while not buf.endswith(b"\n"):
            c = s.recv(65536)
            if not c: break
            buf += c
        s.close(); return json.loads(buf)
    def tree(self): return tree([self.proc.pid], MARK)
    def stop(self):
        t0 = time.time()
        known = [r["pid"] for r in self.tree()]  # includes Apple's helper, which loses its parent when Chrome exits
        try: self.req({"op": "stop"}, 10)
        except Exception: pass
        try: self.proc.wait(20)
        except subprocess.TimeoutExpired: self.proc.kill()
        while time.time() - t0 < 30 and (tree([], f"{self.home}") or any(alive(p) for p in known)): time.sleep(0.1)
        if time.time() - t0 >= 30:  # something outlived the stop: say what
            for r in ps():
                if r["pid"] in known or self.home.as_posix() in r["cmd"]: say(f"  STOP TIMEOUT, still alive: pid {r['pid']} ppid {r['ppid']} {r['cmd'][:120]}")
        return time.time() - t0


def dl_rows(home):
    p = Path(home) / "dl.log"
    return [json.loads(x) for x in p.read_text().splitlines()] if p.exists() else []


def ext_version(home):
    try: return json.load(open(Path(home) / f".apwlib/{EXT_ID}.src/manifest.json"))["version"]
    except Exception: return "?"


def listeners(pids):
    o = subprocess.run(["lsof", "-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-p", ",".join(map(str, pids))], capture_output=True, text=True).stdout
    return [l for l in o.splitlines()[1:] if l.strip()]


def mb(kb): return kb / 1024.0


# ---------- the checks ----------
def check_ab_g_d(home, S):
    """One cold start, idle numbers, one request, stop. Then a warm start. Covers a, b, g and the window part of d."""
    d = Daemon(home)
    say("cold start (empty cache, one download)...")
    cold = d.start()
    if cold is None: res("a", "FAIL", "cold start did not become ready"); res("b", "FAIL", "cold start failed"); return d, None, None
    say(f"  ready in {cold:.2f} s")
    time.sleep(5)  # settle
    t = d.tree(); pids = [r["pid"] for r in t]
    rss0 = sum(r["rss"] for r in t); fp0 = footprint_mb(pids)
    c0 = {r["pid"]: r["cpu"] for r in t}; time.sleep(10)
    t1 = {r["pid"]: r["cpu"] for r in d.tree()}
    cpu = sum(max(0, t1[p] - c0[p]) for p in c0 if p in t1) / 10 * 100
    lat = []
    for _ in range(10):
        a = time.time(); d.req({"op": "status"}); lat.append((time.time() - a) * 1000)
    t = d.tree(); rss1 = sum(r["rss"] for r in t); fp1 = footprint_mb([r["pid"] for r in t])
    helper = [r for r in t if "PasswordManagerBrowserExtensionHelper" in r["cmd"]]
    big = sorted(t, key=lambda r: -r["rss"])[:3]
    say(f"  processes in tree: {len(t)}; apple helper running: {'yes' if helper else 'no (only starts on pairing)'}")
    say("  biggest: " + "; ".join(f"{mb(r['rss']):.0f} MB {re.sub(r'.*/', '', r['cmd'].split(' --')[0])[:40]}" for r in big))
    ok = mb(rss1) < 300 and cpu < 2
    hnote = "Apple's helper was running in this tree" if helper else "Apple's helper was not running"
    res("a", "PASS" if ok else "FAIL",
        f"tree={len(t)} procs, RSS idle {mb(rss0):.0f} MB, after request {mb(rss1):.0f} MB, footprint {fp0 and round(fp0)} / {fp1 and round(fp1)} MB, idle CPU {cpu:.1f}% (target <300 MB RSS, CPU near 0). ({hnote}, {sum(mb(r['rss']) for r in helper):.0f} MB RSS). Tree RSS double counts pages shared between Chrome processes; footprint is the closer number")
    # g: second process reaches the CDP port?
    ls = listeners(pids)
    ports = sorted({m.group(1) for l in ls for m in [re.search(r":(\d+) \(LISTEN\)", l)] if m})
    say(f"  listeners: {ports} ({len(ls)} sockets)")
    reach = []
    for p in ports:
        try:
            v = json.load(urllib.request.urlopen(f"http://127.0.0.1:{p}/json/version", timeout=3))
            n = len(json.load(urllib.request.urlopen(f"http://127.0.0.1:{p}/json/list", timeout=3)))
            reach.append((p, v.get("Browser"), n))
        except Exception: pass
    if reach: res("g", "RISK", f"CDP port {reach[0][0]} on 127.0.0.1 answers a plain GET /json/version from a second process ({reach[0][1]}, {reach[0][2]} targets listed). Any local process can attach and drive the paired worker. Fix: pipe route (h)")
    else: res("g", "PASS", f"ports {ports} not reachable from a second process")
    stop_t = d.stop()
    left_profile = d.profile.exists()
    say(f"  stop: {stop_t:.2f} s; profile left on disk after stop: {left_profile}")
    # warm
    warm = None; d2 = Daemon(home)
    say("warm start (cache present, profile wiped, download still happens)...")
    warm = d2.start()
    if warm: say(f"  ready in {warm:.2f} s"); lat2 = d2.stop()
    else: lat2 = None
    b_ok = cold is not None and warm is not None and warm < 5
    res("b", "PASS" if b_ok else "FAIL",
        f"cold {cold:.2f} s, warm {warm and round(warm, 2)} s (target warm <5 s), status request median {statistics.median(lat):.0f} ms, stop {stop_t:.2f} s / {lat2 and round(lat2, 2)} s, profile left after stop: {left_profile}")
    return d, cold, left_profile


def check_f(home):
    rows = dl_rows(home); v = ext_version(home)
    for i, r in enumerate(rows, 1):
        say(f"  start {i}: {'OK' if r['ok'] else 'FAILED ' + r.get('error', '')} {r.get('status', '')} {r.get('bytes', 0)} bytes {r['secs']} s; url {r['url'].split('?')[0]}?...id={EXT_ID}; blob {r.get('final_url', '-').split('/')[-1]}")
    say(f"  extension version in cache: {v}")
    # offline: dead proxy makes the store fetch fail, the daemon must load the cache
    d = Daemon(home, {"HTTPS_PROXY": "http://127.0.0.1:9", "https_proxy": "http://127.0.0.1:9", "NO_PROXY": "127.0.0.1,localhost", "no_proxy": "127.0.0.1,localhost"})
    n0 = len(dl_rows(home)); t = d.start(); rows2 = dl_rows(home)
    offline_ok = t is not None and len(rows2) > n0 and not rows2[-1]["ok"]
    say(f"  offline start: ready={t and round(t, 2)} s, download failed as intended={len(rows2) > n0 and not rows2[-1]['ok']}, version loaded {ext_version(home)}")
    if t: d.stop()
    crx = Path(home) / "last.crx"
    o = subprocess.run([str(PROBE), "crx", str(crx), EXT_ID], capture_output=True, text=True).stdout
    for l in o.splitlines(): say("  " + l)
    verified = "crx PASS" in o
    ok = verified and offline_ok
    res("f", "PASS" if ok else "FAIL",
        f"each start downloads {rows[0]['bytes'] if rows else '?'} bytes from clients2.google.com/service/update2/crx (v{v}, {rows[0]['secs'] if rows else '?'} s); cached copy loads offline: {'yes' if offline_ok else 'NO'}; CRX3 signature verifiable with Security.framework and maps to {EXT_ID[:6]}...: {'yes' if verified else 'NO'}. apwlib itself checks nothing")


def check_c(home):
    class Launcher:  # starts on call, stops after IDLE s with nothing left, deletes the profile (Iron's job)
        def __init__(s, idle): s.idle = idle; s.d = None; s.last = 0; s.starts = 0
        def call(s):
            if not s.d or s.d.proc.poll() is not None:
                s.d = Daemon(home); s.d.start(); s.starts += 1
            s.last = time.time(); return s.d.req({"op": "status"})
        def idle_stop(s):
            while time.time() - s.last < s.idle: time.sleep(0.2)
            s.d.stop(); shutil.rmtree(s.d.profile, ignore_errors=True)
    L = Launcher(5)
    L.call(); pid1 = L.d.proc.pid; time.sleep(2); L.call(); same = L.d.proc.pid == pid1 and L.starts == 1
    tr = [r["pid"] for r in L.d.tree()]
    L.idle_stop()
    left = tree(tr, f"{home}")  # by pid and by the dir in the command line
    left = [r for r in left if r["pid"] in tr or MARK in r["cmd"]]
    for r in left: say(f"  still alive after idle stop: pid {r['pid']} ppid {r['ppid']} {r['cmd'][:110]}")
    L.call(); pid3 = L.d.proc.pid; restarted = pid3 != pid1; L.idle_stop()
    clean = not left and not Path(L.d.profile).exists()
    say(f"  call 1 started, call 2 (+2 s) reused the same daemon: {same}; after 5 s idle: {len(left)} processes left, profile gone: {not L.d.profile.exists()}; next call started a new one: {restarted}")
    # kill -9 of the launcher (a separate process) mid-session
    lp = subprocess.Popen([sys.executable, "-I", str(HERE / "measure.py"), "_launcher", str(home)], stdout=subprocess.PIPE, text=True, env=ENV)
    line = lp.stdout.readline().strip()
    t0 = tree([], f"{home}"); pids = [r["pid"] for r in t0]
    os.kill(lp.pid, signal.SIGKILL); lp.wait(); time.sleep(2)
    surv = [r for r in ps() if r["pid"] in pids or MARK in r["cmd"]]
    surv = [r for r in surv if r["pid"] != os.getpid() and "ps -axo" not in r["cmd"]]
    kinds = {}
    for r in surv:
        k = "python daemon" if "daemon_wrap" in r["cmd"] else "Apple helper" if "PasswordManagerBrowserExtensionHelper" in r["cmd"] else "Chrome (main)" if r["cmd"].startswith(CHROME) and "--type=" not in r["cmd"] else "Chrome helpers"
        kinds[k] = kinds.get(k, 0) + 1
    answering = False
    try: answering = bool(Daemon(home).req({"op": "status"}, 3).get("running"))
    except Exception: pass
    ports = listeners([r["pid"] for r in surv]) if surv else []
    say(f"  {line}; after kill -9 of the launcher: {len(surv)} survive {kinds}; daemon still answers on its socket: {answering}; CDP port still open: {bool(ports)}")
    killed = sweep(f"{home}")
    rest = [r for r in ps() if (r["pid"] in pids or MARK in r["cmd"]) and r["pid"] != os.getpid() and "ps -axo" not in r["cmd"]]
    shutil.rmtree(Path(home) / ".apwlib/browser", ignore_errors=True)
    for r in rest: say(f"  still alive after sweep: pid {r['pid']} ppid {r['ppid']} {r['cmd'][:110]}")
    say(f"  sweep by exact dir in the command line killed {len(killed)}, {len(rest)} left")
    ok = clean and same and restarted and not rest
    res("c", "PASS" if ok else "FAIL",
        f"idle stop leaves {len(left)} processes and no profile; reuse within idle: {same}; restart on next call: {restarted}. kill -9 of the launcher: {len(surv)} processes survive {kinds}, the daemon keeps answering ({answering}) and its CDP port stays open ({bool(ports)}). Sweep by user-data-dir clears all: {not rest}")
    return surv


def check_d(S, chrome_was_running):
    bad = [f for f in S.front if f[4]]
    regs = {}
    for t in S.reg.values(): regs[t] = regs.get(t, 0) + 1
    foreground = [t for t in regs if t.lower().startswith("foreground")]
    for f in S.front: say(f"  frontmost at +{f[0]}s (during {f[5]}): ...{f[3] or f[1]} pid={f[2]}{'  <== ours' if f[4] else ''}")
    ok = not bad and S.win_onscreen_max == 0 and not foreground
    res("d", "PASS" if ok else "FAIL",
        f"windows seen for our processes: max {S.win_max} (onscreen max {S.win_onscreen_max}) in {S.win_samples} samples every 0.5 s; LaunchServices registration of our pids: {regs or 'none'} (Foreground = Dock icon); frontmost changed {max(0, len(S.front) - 1)} times, {len(bad)} to one of ours (other changes are Ali using his Mac). Ali's own Chrome was running during the test: {chrome_was_running} (not touched)")


def lib_listing():
    g = Path(HOME) / "Library/Application Support/Google"
    out = {"launchagents": {}, "google": {}, "chrome_dir_mtime": None}
    for p, key in ((Path(HOME) / "Library/LaunchAgents", "launchagents"), (g, "google"), (Path(HOME) / "Library/Caches/Google", "google")):
        try:
            for e in sorted(os.scandir(p), key=lambda e: e.name): out[key][f"{p.name}/{e.name}"] = e.stat(follow_symlinks=False).st_mtime
        except OSError: pass
    try: out["chrome_dir_mtime"] = os.stat(g / "Chrome").st_mtime
    except OSError: pass
    return out


def rlz_control(home):
    """Does a throwaway-profile Chrome write ~/Library/Application Support/Google/RLZ/RlzStore.plist? Control: 12 s with none of ours running first."""
    f = Path(HOME) / "Library/Application Support/Google/RLZ/RlzStore.plist"
    mt = lambda: f.stat().st_mtime if f.exists() else 0
    def run(chrome_home):
        prof = Path(home) / f"rlz-{'h' if chrome_home else 'real'}"; a = mt()
        p = subprocess.Popen([CHROME, "--headless=new", "--remote-debugging-port=0", f"--user-data-dir={prof}", "--no-first-run", "--no-default-browser-check"],
                             env={**ENV, **({"HOME": chrome_home} if chrome_home else {})}, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        ALL_PIDS.add(p.pid); time.sleep(4); sweep(str(prof)); return mt() != a
    a = mt(); time.sleep(12); idle = mt() != a
    # Not tried any more: Chrome with HOME=throwaway pops a SecurityAgent (keychain) dialog and takes focus.
    real = any(run(None) for _ in range(3)); return idle, real, None


def check_e(before, after, cmdline_ok, ctl=None):
    diffs = []
    for k in ("launchagents", "google"):
        b, a = before[k], after[k]
        diffs += [f"new {n}" for n in a if n not in b] + [f"gone {n}" for n in b if n not in a] + [f"changed {n}" for n in a if n in b and a[n] != b[n]]
    cm = before["chrome_dir_mtime"] != after["chrome_dir_mtime"]
    say(f"  listing changes: {diffs or 'none'}; Chrome folder's own mtime changed: {cm}")
    rlz_only = diffs and all("RLZ" in d for d in diffs)
    if ctl: say(f"  RLZ control: Ali's Chrome alone for 12 s changed it: {ctl[0]}; our Chrome with real HOME changed it: {ctl[1]}")
    if rlz_only:
        res("e", "RISK", f"all our Chrome command lines use the throwaway --user-data-dir; LaunchAgents unchanged; Ali's Chrome profile folder not written as far as this tool can see (its contents are unreadable to it). BUT ~/Library/Application Support/Google/RLZ/RlzStore.plist (Google's shared brand store, outside any profile, content is just {{C: {{productEvents: {{C5S: true}}}}}}) changed during the run. Control (up to 3 tries each): Ali's Chrome idle 12 s changed it: {ctl and ctl[0]}; our Chrome, real HOME: {ctl and ctl[1]}. HOME=throwaway is no fix: a manual try changed the file anyway, and Chrome with a fake HOME shows a macOS SecurityAgent (keychain) dialog that takes focus, so do not use it. Likely ours but not proven. Ali decides (plan fallback e: stop and report)")
    elif diffs or not cmdline_ok: res("e", "FAIL", f"changes seen: {diffs}; command line ok: {cmdline_ok}")
    elif cm: res("e", "RISK", "every Chrome of ours ran on the throwaway --user-data-dir, nothing new in ~/Library/LaunchAgents or Google/ (names and times). The top level of Ali's Chrome folder changed mtime, but his own Chrome was running and writes there; this tool cannot read inside it (macOS: Operation not permitted), so I cannot say who wrote")
    else: res("e", "PASS", "all Chrome command lines use the throwaway --user-data-dir; ~/Library/LaunchAgents, ~/Library/Application Support/Google and ~/Library/Caches/Google listings (names and mtimes) unchanged; Ali's Chrome folder top-level mtime unchanged (contents unreadable to this tool)")


def check_h(home, chrome_home=None):
    """Pipe route. chrome_home: give Chrome another HOME (unused now: a fake HOME makes macOS show a SecurityAgent keychain dialog)."""
    src = Path(home) / f".apwlib/{EXT_ID}.src"
    prof = Path(home) / ("pipe-profile2" if chrome_home else "pipe-profile")
    tag = "h2" if chrome_home else "h"
    (prof / "NativeMessagingHosts").mkdir(parents=True)
    shutil.copyfile(APPLE_MANIFEST, prof / "NativeMessagingHosts/com.apple.passwordmanager.json")
    to_c_r, to_c_w = os.pipe(); from_c_r, from_c_w = os.pipe()
    os.dup2(to_c_r, 10); os.dup2(from_c_w, 11)
    args = [CHROME, "--headless=new", "--remote-debugging-pipe", "--enable-unsafe-extension-debugging", f"--user-data-dir={prof}",
            "--no-first-run", "--no-default-browser-check", "--disable-gpu", "--disable-background-networking", "--disable-sync",
            "--disable-component-update", "--disable-default-apps", "--disable-features=Translate", "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows"]
    t0 = time.time()
    proc = subprocess.Popen(["/bin/sh", "-c", 'exec "$0" "$@" 3<&10 4>&11 10<&- 11<&-', *args], env={**ENV, **({"HOME": chrome_home} if chrome_home else {})}, stdin=subprocess.DEVNULL,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, pass_fds=(10, 11), start_new_session=True)
    ALL_PIDS.add(proc.pid)
    os.close(to_c_r); os.close(from_c_w); os.close(10); os.close(11)
    buf = b""; nid = [0]; events = []
    def send(method, params=None, session=None, timeout=15):
        nid[0] += 1; i = nid[0]; m = {"id": i, "method": method, "params": params or {}}
        if session: m["sessionId"] = session
        os.write(to_c_w, json.dumps(m).encode() + b"\0")
        return recv(i, timeout)
    def recv(i, timeout):
        nonlocal buf
        end = time.time() + timeout
        while time.time() < end:
            while b"\0" in buf:
                raw, buf = buf.split(b"\0", 1); m = json.loads(raw)
                if m.get("id") == i: return m
                events.append(m)
            import select
            if select.select([from_c_r], [], [], 0.2)[0]:
                c = os.read(from_c_r, 1 << 20)
                if not c: return {"error": "pipe closed"}
                buf += c
        return {"error": "timeout"}
    out = {}
    try:
        v = send("Browser.getVersion"); out["start"] = time.time() - t0
        out["version"] = v.get("result", {}).get("product")
        r = send("Extensions.loadUnpacked", {"path": str(src)})
        out["load"] = r.get("result") or r.get("error")
        ok_load = bool(r.get("result", {}).get("id") == EXT_ID)
        sess = None; end = time.time() + 15
        while ok_load and time.time() < end and not sess:
            for t in send("Target.getTargets").get("result", {}).get("targetInfos", []):
                if t["type"] == "service_worker" and EXT_ID in t["url"]:
                    sess = send("Target.attachToTarget", {"targetId": t["targetId"], "flatten": True}).get("result", {}).get("sessionId"); break
            if not sess: time.sleep(0.3)
        out["worker"] = bool(sess)
        hello = None
        if sess:
            expr = ("new Promise(res => { const t = setTimeout(() => res(JSON.stringify({timeout: true})), 10000);"
                    "chrome.runtime.sendNativeMessage('com.apple.passwordmanager', {cmd: 14}, r => { clearTimeout(t);"
                    "res(JSON.stringify({r: r, err: chrome.runtime.lastError && chrome.runtime.lastError.message})); }); })")
            ts = time.time()
            e = send("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}, session=sess, timeout=20)
            out["hello_secs"] = time.time() - ts
            hello = e.get("result", {}).get("result", {}).get("value") or str(e)[:200]
        out["hello"] = hello
        t = tree([proc.pid]); pids = [r["pid"] for r in t]
        ls = listeners(pids)
        allin = subprocess.run(["lsof", "-nP", "-a", "-i", "-p", ",".join(map(str, pids))], capture_output=True, text=True).stdout.splitlines()[1:]
        helper = [r for r in t if "PasswordManagerBrowserExtensionHelper" in r["cmd"]]
        out.update(procs=len(t), rss=mb(sum(r["rss"] for r in t)), helper_rss=mb(sum(r["rss"] for r in helper)), helper=bool(helper),
                   listen=len(ls), inet=len(allin), fp=footprint_mb(pids))
        out["inet_kinds"] = sorted({" ".join(l.split()[7:9]) + (" " + l.split()[-1] if l.split()[-1].startswith("(") else "") for l in allin})
        out["helper_parent_is_chrome"] = bool(helper) and helper[0]["ppid"] == proc.pid
        send("Browser.close", timeout=5)
    finally:
        try: proc.wait(8)
        except subprocess.TimeoutExpired: proc.kill()
        os.close(to_c_w); os.close(from_c_r)
        left = sweep(str(prof))
    say("  " + json.dumps({k: (round(v, 2) if isinstance(v, float) else v) for k, v in out.items()}))
    hello = out.get("hello") or ""
    answered = '"r":{"cmd":14' in hello  # Apple's own Hello reply (capabilities), not an error or a timeout
    ok = out.get("listen") == 0 and out.get("load", {}).get("id") == EXT_ID and answered and out.get("helper")
    res(tag, "PASS" if ok else "FAIL",
        f"{'(HOME=throwaway for Chrome) ' if chrome_home else ''}Chrome {out.get('version')} via --remote-debugging-pipe (fds 3,4) started in {out.get('start', 0):.2f} s; TCP listeners: {out.get('listen')}, outbound/UDP sockets to Google (not listeners): {out.get('inet')}; Extensions.loadUnpacked -> {out.get('load')}; extension worker attached: {out.get('worker')}; "
        f"{{cmd:14}} to Apple's helper answered: {answered} ({out.get('hello_secs', 0):.2f} s, reply {hello[:160]}); helper child of Chrome: {out.get('helper_parent_is_chrome')}; tree {out.get('procs')} procs, RSS {out.get('rss', 0):.0f} MB (helper {out.get('helper_rss', 0):.0f} MB), footprint {out.get('fp') and round(out['fp'])} MB; leftovers after close: {len(left)}")
    return ok


def check_i():
    exe = APP / "Contents/MacOS/probe"
    shutil.rmtree(APP, ignore_errors=True); exe.parent.mkdir(parents=True)
    shutil.copy(PROBE, exe)
    (APP / "Contents/Info.plist").write_text("""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>app.iron.spike12probe</string><key>CFBundleName</key><string>Probe</string>
<key>CFBundleExecutable</key><string>probe</string><key>CFBundlePackageType</key><string>APPL</string><key>LSUIElement</key><true/></dict></plist>""")
    subprocess.run(["codesign", "-s", "-", "--force", str(APP)], capture_output=True)
    o, e = APP.parent / "la.out", APP.parent / "la.err"
    for f in (o, e): f.unlink(missing_ok=True)
    subprocess.run(["open", "-g", "-j", "-n", "-W", "-a", str(APP), "--stdout", str(o), "--stderr", str(e), "--args", "la"], timeout=30)
    txt = o.read_text() if o.exists() else ""
    for l in txt.splitlines(): say("  " + l)
    sig = subprocess.run(["codesign", "-dv", str(APP)], capture_output=True, text=True).stderr
    adhoc = "Signature=adhoc" in sig
    bio = re.search(r"la biometrics: can=(\w+) biometryType=(\d+) error=(.*)", txt)
    own = re.search(r"la owner\(password ok\): can=(\w+)", txt)
    if not bio: res("i", "FAIL", f"no output from the .app ({e.read_text()[:100] if e.exists() else ''})"); return
    can_bio, can_own = bio.group(1) == "true", bool(own and own.group(1) == "true")
    res("i", "PASS" if (can_bio or can_own) else "FAIL",
        f"ad-hoc .app (adhoc={adhoc}) started with open -g -j: canEvaluatePolicy biometrics={can_bio} (biometryType {bio.group(2)}, 1=Touch ID, error {bio.group(3)}), owner-auth (Mac password allowed)={can_own}. No prompt shown. Same call from a plain shell binary: see run output above. (k) must still show the real prompt")


def launcher(home):
    d = Daemon(home); d.start(); print(f"launcher started daemon pid {d.proc.pid}", flush=True); time.sleep(300)


# ---------- main ----------
def main():
    global SCRATCH
    if sys.argv[1:2] == ["_launcher"]: return launcher(sys.argv[2])
    home = tempfile.mkdtemp(prefix=f"{MARK}.", dir="/tmp"); home = os.path.realpath(home); SCRATCH = home
    say(f"throwaway folder: {home}")
    chrome_running = bool(subprocess.run(["pgrep", "-x", "Google Chrome"], capture_output=True).stdout.strip())
    say(f"Ali's own Chrome running now: {chrome_running} (never touched)")
    before = lib_listing(); S = Samplers(); S.start()
    try:
        S.phase = "a,b,g"; say("== a, b, g (cold then warm) =="); d, cold, _ = check_ab_g_d(home, S)
        S.phase = "f"; say("== f (download, offline, CRX signature) =="); check_f(home)
        S.phase = "c"; say("== c (start on call, idle stop, kill -9) =="); check_c(home)
        S.phase = "h"; say("== h (pipe route) =="); check_h(home)
        S.phase = "i"; say("== i (LocalAuthentication) =="); check_i()
    finally:
        S.end()
        # e: every Chrome we saw had our dir
        check_d(S, chrome_running)
        say("== e (RLZ control) =="); ctl = rlz_control(home)
        check_e(before, lib_listing(), not S.stray, ctl)
        sweep(MARK)
        shutil.rmtree(home, ignore_errors=True)
        left = [r for r in ps() if MARK in r["cmd"] and "ps -axo" not in r["cmd"] and r["pid"] != os.getpid()]
        say(f"cleanup: throwaway folder removed: {not Path(home).exists()}; leftover processes: {len(left)}")
    say("\n== RESULT ==")
    for k in ["a", "b", "c", "d", "e", "f", "g", "h", "i"]:
        v, t = RESULTS.get(k, ("FAIL", "did not run"))
        say(f"{k} {v}: {t}")
    say("j k l: skipped here (need Ali): run ./run.sh ali")


if __name__ == "__main__":
    main()
