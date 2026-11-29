"""Ctrl-C and kill checks for spike 14 live (guard.rs). No Chrome, no helper: `apw14 sigtest`
arms the same guard with a stand-in process group (/bin/sleep) and a real temp folder, then waits
where live waits. Each case runs it on a real pty with a controlling terminal (pty.fork), interrupts
it, and checks: exit 128+signal, temp folder gone, stand-in gone, terminal echo back on.
  python3 -I test/sigint.py   (from the spike folder; exit 1 on any FAIL)
"""
import os, pty, re, select, signal, sys, termios, time

EXE = "./target/release/apw14"


def run(stage, how, wait_for):
    pid, m = pty.fork()
    if pid == 0:
        os.execv(EXE, ["apw14", "sigtest", stage])
    out = b""

    def read(t, until=None):
        nonlocal out
        end = time.time() + t
        while time.time() < end and not (until and until in out):
            r, _, _ = select.select([m], [], [], 0.05)
            if r:
                try:
                    out += os.read(m, 65536)
                except OSError:
                    return

    read(5, wait_for)
    got = re.search(rb"root=(\S+) chrome=(\d+)", out)
    if not got or wait_for not in out:
        os.kill(pid, signal.SIGKILL)
        return f"FAIL {stage}/{how}: did not reach the wait ({out[-200:]!r})"
    root, chrome = got.group(1).decode(), int(got.group(2))
    echo_during = bool(termios.tcgetattr(m)[3] & termios.ECHO)
    time.sleep(0.2)
    if how == "ctrl-c":
        os.write(m, b"\x03")
        want = 128 + signal.SIGINT
    else:
        os.kill(pid, signal.SIGTERM)
        want = 128 + signal.SIGTERM
    read(3)
    _, st = os.waitpid(pid, 0)
    code = os.waitstatus_to_exitcode(st)
    echo_after = bool(termios.tcgetattr(m)[3] & termios.ECHO)
    try:
        os.kill(chrome, 0)
        chrome_gone = False
    except ProcessLookupError:
        chrome_gone = True
    folder_gone = not os.path.exists(root)
    note = b"delete steps would print here" in out
    checks = {
        "exit": code == want,
        "temp folder gone": folder_gone,
        "stand-in Chrome gone": chrome_gone,
        "echo on after": echo_after,
        "stop message": b"Stopped (signal" in out,
    }
    if stage == "pair":
        checks["echo was off at the code prompt"] = not echo_during
    if stage == "b1":
        checks["delete steps printed"] = note
    ok = all(checks.values())
    detail = ", ".join(f"{k} {'ok' if v else 'NO'}" for k, v in checks.items())
    return f"{'PASS' if ok else 'FAIL'} {stage}/{how}: exit {code}; {detail}"


lines = [
    run("pair", "ctrl-c", b"Type the 6-digit code"),
    run("b1", "ctrl-c", b">> b1 save"),
    run("b1", "sigterm", b">> b1 save"),
]
print("\n".join(lines))
sys.exit(1 if any(l.startswith("FAIL") for l in lines) else 0)
