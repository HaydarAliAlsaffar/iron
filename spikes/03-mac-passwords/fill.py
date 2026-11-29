"""Spike 03: get a login from Apple Passwords with apwlib and fill it in the tabs app.

Usage: .venv/bin/python fill.py https://example.com/login

The password is never written to a file, a command line or the terminal: it
goes from apwlib, through memory, into the tabs app over stdin, and only into
the main frame of the exact origin you gave. It still lives in process memory
(Python, Rust, WebKit) while the app runs. Nothing is submitted; you click
"Log in" yourself. Spike only: Phase 5 needs a user-triggered fill.
"""

import getpass
import json
import subprocess
import sys
import time
from pathlib import Path
from urllib.parse import urlsplit

from apwlib import ApplePasswords, ApwError

APP = Path(__file__).resolve().parent.parent / "01-tabs/app/src-tauri/target/debug/tabs-spike"

# Runs at document start in the main frame only (--main-frame-only). Fills only
# on the exact origin asked for, only in the first 2 minutes after launch, once
# per page, and never submits. Any script on that origin can still read a
# filled field: that is true of every password manager.
FILL_JS = """
(() => {
  const ORIGIN = %(origin)s, USER = %(user)s, PASS = %(pass)s, DEADLINE = %(deadline)d;
  if (window.top !== window || location.origin !== ORIGIN || Date.now() > DEADLINE) return;
  const set = (el, v) => {
    // Use the native setter so frameworks like React see the change.
    const proto = Object.getPrototypeOf(el);
    Object.getOwnPropertyDescriptor(proto, "value").set.call(el, v);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };
  const visible = (el) => el.offsetParent !== null && !el.disabled && !el.readOnly;
  let done = false;
  const tryFill = () => {
    if (done) return;
    const pw = [...document.querySelectorAll("input[type=password]")].find(visible);
    const user = [...document.querySelectorAll(
      "input[autocomplete~=username], input[type=email], input[name*=user i], input[name*=login i], input[id*=user i], input[id*=email i], input[type=text]"
    )].find(visible);
    if (user && USER) set(user, USER);
    if (pw) { set(pw, PASS); done = true; }
  };
  const start = () => {
    tryFill();
    const mo = new MutationObserver(tryFill);
    mo.observe(document.documentElement, { childList: true, subtree: true });
    setTimeout(() => mo.disconnect(), 20000);  // shortcut: 20 s window for slow login pages
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start);
  else start();
})();
"""


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__)
        return 2
    url = sys.argv[1]
    parts = urlsplit(url)
    if parts.scheme != "https" or not parts.hostname:
        print("Give a full https:// URL.")
        return 2
    host = parts.hostname.lower()
    if not APP.exists():
        print(f"Build the tabs app first: cd {APP.parent.parent.parent} && cargo build")
        return 1

    pw = ApplePasswords(pin_provider=lambda: getpass.getpass("6-digit code shown by macOS: "))
    try:
        entries = pw.get_password(host)
    except ApwError as e:
        print(f"apwlib error: {type(e).__name__}")  # no details: they may echo request data
        return 1
    if not entries:
        print(f"No saved login for {host}.")
        return 1
    if len(entries) > 1:
        for i, e in enumerate(entries):
            print(f"  {i}: {e.username or '(no username)'}")
        choice = input("Which one? ").strip()
        if not choice.isdigit() or int(choice) >= len(entries):
            print("No such entry.")
            return 2
        entry = entries[int(choice)]
    else:
        entry = entries[0]
    if not entry.password:
        print("apwlib returned the login without a password.")
        return 1

    # Exact origin only (scheme, host, port): a sibling subdomain may belong to
    # someone else. If the login page redirects, rerun with the final URL.
    origin = f"https://{host}" + (f":{parts.port}" if parts.port and parts.port != 443 else "")
    js = FILL_JS % {
        "origin": json.dumps(origin),
        "deadline": int((time.time() + 120) * 1000),
        "user": json.dumps(entry.username or ""),
        "pass": json.dumps(entry.password),
    }
    print(f"Opening {host} and filling {entry.username or 'the password'}. Click Log in yourself.")
    proc = subprocess.Popen([str(APP), "--inject", "-", "--main-frame-only", "--url", url], stdin=subprocess.PIPE)
    proc.stdin.write(js.encode())
    proc.stdin.close()
    del js, entry, entries
    return proc.wait()


if __name__ == "__main__":
    sys.exit(main())
