# Spike 10: headless store and hidden page speed (throwaway)

Step 0 of docs/PHASE4-PLAN.md. Letters follow that plan: a, b, c, c2, d, e, f, g, h, i, j, k. (l, the public echo site, is skipped: no outside network.)

```
cd spikes/10-headless-store && ./run.sh --all
```

About 3 minutes. Prints one PASS or FAIL line per check, then a summary. Runs in the background: Prohibited activation policy, one window never shown, one borderless window 20000 px off screen (comparison lines only). The disk half of (d) is in run.sh: it makes random canaries, greps after the process exits, then starts a `--crash` run, `kill -9`s it, greps, runs `--restart`, greps again. It first deletes only this spike's own default-store folders (headless-store-spike).

Files: `src/mac.rs` all Objective-C (config built like Iron's `new_config`, cookies, input, snapshot). `src/selftest.rs` the checks. `src/fixture.rs` local server, two origins (127.0.0.1 and localhost on one port), logs every request.
