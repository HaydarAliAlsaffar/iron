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

const out = [];
for (const s of builtinScriptlets) {
  const mime = mimeFor(s.name);
  // ISOLATED-world scriptlets need a content script, which we do not have here.
  if (!mime || s.world === 'ISOLATED' || typeof s.fn !== 'function') continue;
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
