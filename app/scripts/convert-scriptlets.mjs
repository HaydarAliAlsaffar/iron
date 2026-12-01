// Turns uBO's scriptlet modules into adblock-rust Resource JSON (printed to stdout).
// gen runs this under `node --permission` with read access to the source folder only,
// so the downloaded code cannot write files, use the network or start processes.
// Usage: node --permission --allow-fs-read=<dir> --allow-fs-read=<this file> convert-scriptlets.mjs <ubo-src dir>
import { pathToFileURL } from 'node:url';
import { join } from 'node:path';

const dir = process.argv[2];
const { builtinScriptlets } = await import(pathToFileURL(join(dir, 'resources', 'scriptlets.js')).href);

const mimeFor = (name) =>
  name.endsWith('.js') ? 'application/javascript' : name.endsWith('.fn') ? 'fn/javascript' : null;

// uBO runs ISOLATED-world scriptlets in a content script. Iron runs every scriptlet in the page
// world at document start, so most stay out. These two only rewrite or empty inline <script> text
// with the DOM, which works the same from the page world, and YouTube's current uBO rules need them
// (docs/DECISIONS.md, 01/12/26).
const PAGE_WORLD_OK = new Set(['remove-node-text.js', 'trusted-replace-node-text.js']);

const out = [];
for (const s of builtinScriptlets) {
  const mime = mimeFor(s.name);
  if (!mime || (s.world === 'ISOLATED' && !PAGE_WORLD_OK.has(s.name)) || typeof s.fn !== 'function') continue;
  out.push({
    name: s.name,
    aliases: s.aliases ?? [],
    kind: { mime },
    content: Buffer.from(s.fn.toString()).toString('base64'),
    dependencies: (s.dependencies ?? []).filter((d) => typeof d === 'string'),
    // Bit 0 = needs trust (uBO requiresTrust). Only uBO's own lists get that bit in gen.
    permission: s.requiresTrust ? 1 : 0,
  });
}
process.stdout.write(JSON.stringify(out));
