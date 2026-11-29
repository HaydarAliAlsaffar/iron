# Spike 06: Claude sidebar

**Test:** claude -p gets page text and streams an answer.

**Pass:** First words in under 10 s.

**If it fails:** Claude API key. Ask Ali before choosing.

## Result

| OS | Pass/Fail | Notes |
|---|---|---|
| Mac | Pass | First words 1.5 to 3.5 s (sonnet and haiku, 30k char page, 7 runs). Needs the lean flags below. |
| Windows | | |

## How to run
`node sidebar-test.mjs <url> [model]`. Prints the answer, then first-word time and total time.

## What we learned (23/11/26)
- Plain `claude -p` loads every MCP server, skill and user hook first. That cost 6 to 40 s before the first word.
- With `--strict-mcp-config --disable-slash-commands --setting-sources project --tools "" --no-session-persistence`, started from a temp folder, first words came in 1.5 to 3.5 s.
- `--bare` is faster still but needs an API key, which the fixed decisions rule out.
- Stream with `--output-format stream-json --include-partial-messages --verbose` and read `stream_event` text deltas.
- Page text goes in as data inside `<page>` tags with a line telling Claude to ignore instructions in it.
