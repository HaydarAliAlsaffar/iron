// Runs agent.js's "secrets" op with a payment look (Rust's risk.rs `PayLook`) on fixture pages in
// the always-on Obscura headless browser (CDP at $OBSCURA_CDP, else 127.0.0.1:9222), served from a
// local server. Checks the fix round 1 gaps (10/12/26): A frames and shadow roots, B cut lists,
// C purchase labels. Run: node app/scripts/paylook-test.mjs (exit 0 = all pass). Local only.
import fs from 'node:fs';
import http from 'node:http';
import assert from 'node:assert/strict';

const agent = fs.readFileSync(new URL('../src-tauri/src/mac/agent.js', import.meta.url), 'utf8').trim().replace(/;$/, '');
// The hints Rust sends (risk.rs `control_buy_hints`, a few of them) and the provider list.
const args = { pay: ['stripe.com', 'paypal.com'], buy: ['buy', 'purchase', 'checkout', 'pay', 'subscribe', 'donate', 'buynow', 'placeorder', 'placeyourorder', 'ordernow', 'اشتر', 'دفع'] };
const many = Array.from({ length: 5100 }, (_, i) => `<script type="text/plain" src="/x${i}.js"></script>`).join('');
const pages = {
  '/plain': '<a href="/a">Home</a><button>Display settings</button><input name="q">',
  '/widget': '<script type="text/plain" src="https://js.stripe.com/v3/"></script><input autocomplete="cc-number" name="cardnumber">',
  '/frame-same': '<iframe src="/widget"></iframe>',
  '/frame-cross': '<iframe src="http://localhost:PORT/plain"></iframe>',
  '/many': `${many}<iframe srcdoc='<script type="text/plain" src="https://checkout.paypal.com/x.js"></script>'></iframe>`,
  '/inputs': Array.from({ length: 301 }, (_, i) => `<input name="f${i}">`).join(''),
  '/buy': '<p>Shoes</p><button id="go">Buy now</button>',
  '/shadow': '<x-pay></x-pay><script>customElements.define("x-pay", class extends HTMLElement { connectedCallback() { const r = this.attachShadow({ mode: "open" }); r.innerHTML = \'<input autocomplete="cc-number"><a href="/c">Checkout</a>\'; } });</script>',
  '/arabic': '<button>اشترِ الآن</button>',
  // Round 2: a video page with a free Subscribe and another site's ad frame.
  '/youtube': '<button>Subscribe</button><iframe src="http://localhost:PORT/plain"></iframe>',
  '/stripe-frame': '<iframe src="http://localhost:PORT/plain?stripe" data-x="1"></iframe><iframe src="https://js.stripe.com/v3/elements-inner.html"></iframe>',
  '/data-frame': '<iframe src="data:text/html,%3Cinput%3E"></iframe>',
  '/paid-sub': '<button>Subscribe $9.99/month</button>',
  // Round 3: a word past 100 characters, a same-origin object, clickable divs and menu items.
  '/long': `<a href="/p">${'Great shoes for running. '.repeat(6)}Buy now</a>`,
  '/object-same': '<object data="/widget" type="text/html"></object>',
  '/object-cross': '<object data="http://localhost:PORT/plain" type="text/html"></object>',
  '/clicky': '<div tabindex="0">Place your order</div><span onclick="x()">Order now</span><li role="menuitem">Checkout</li>',
};
const server = http.createServer((req, res) => {
  const body = pages[req.url.split('?')[0]];
  res.writeHead(body ? 200 : 404, { 'content-type': 'text/html; charset=utf-8' });
  res.end(body ? `<!doctype html><meta charset="utf-8"><body>${body.replaceAll('PORT', server.address().port)}</body>` : '');
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const port = server.address().port;

const cdp = process.env.OBSCURA_CDP || 'ws://127.0.0.1:9222';
const ver = await (await fetch(cdp.replace(/^ws/, 'http').replace(/\/devtools.*$/, '') + '/json/version')).json();
const ws = new WebSocket(ver.webSocketDebuggerUrl);
let id = 0;
const wait = new Map();
const send = (method, params = {}, sessionId) => new Promise((r) => { const i = ++id; wait.set(i, r); ws.send(JSON.stringify({ id: i, method, params, sessionId })); });
ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && wait.has(d.id)) { wait.get(d.id)(d); wait.delete(d.id); } };
await new Promise((r) => (ws.onopen = r));

async function look(path) {
  const t = await send('Target.createTarget', { url: `http://127.0.0.1:${port}${path}` });
  const s = (await send('Target.attachToTarget', { targetId: t.result.targetId, flatten: true })).result.sessionId;
  await new Promise((r) => setTimeout(r, 800));
  const r = await send('Runtime.evaluate', { expression: `(${agent})(1, "secrets", ${JSON.stringify(args)})`, returnByValue: true }, s);
  await send('Target.closeTarget', { targetId: t.result.targetId });
  const v = r.result?.result?.value;
  if (typeof v !== 'string') throw new Error(`${path}: ${JSON.stringify(r.result?.exceptionDetails ?? r)}`);
  return JSON.parse(v).p;
}

const card = (p) => p.f.page_fields.some((f) => f.a === 'cc-number');
const checks = {
  '/plain': (p) => p.ok && !p.more && !p.opaque && !card(p) && p.f.hosts.length === 0,
  '/frame-same': (p) => p.ok && !p.opaque && card(p) && p.f.hosts.includes('js.stripe.com'), // A: same-origin frame looked into
  '/frame-cross': (p) => p.ok && !p.opaque, // round 2: another site's frame is out of a page script's reach too
  '/youtube': (p) => p.ok && !p.more && !p.opaque && p.f.hosts.length === 0 && p.buy.includes('Subscribe'), // Rust does not ask on a bare Subscribe
  '/stripe-frame': (p) => p.f.hosts.includes('js.stripe.com'), // a provider's frame still asks (by host)
  '/data-frame': (p) => p.opaque, // a frame with no address of its own that Iron cannot open
  '/paid-sub': (p) => p.buy.includes('Subscribe $9.99/month'),
  '/long': (p) => p.buy.some((l) => l.endsWith('Buy now')), // the matched word reaches Rust
  '/object-same': (p) => card(p) || p.opaque, // walked like a frame, or unknown
  '/object-cross': (p) => !p.opaque, // another site's object: by host only
  '/clicky': (p) => ['Place your order', 'Order now', 'Checkout'].every((l) => p.buy.includes(l)),
  '/plain#/checkout': (p) => p.href.endsWith('#/checkout'), // the page's own address, fragment and all
  '/many': (p) => !p.more && p.f.hosts.includes('checkout.paypal.com'), // B: no 5000-element stop before the provider
  '/inputs': (p) => p.more, // B: a cut list says so
  '/buy': (p) => p.buy.includes('Buy now'), // C
  '/shadow': (p) => card(p) && p.buy.includes('Checkout'), // A: open shadow roots
  '/arabic': (p) => p.buy.some((l) => l.startsWith('اشتر')), // C: Arabic
};
let failed = 0;
for (const [path, ok] of Object.entries(checks)) {
  try {
    const p = await look(path);
    const pass = ok(p);
    failed += pass ? 0 : 1;
    console.log(`${pass ? 'PASS' : 'FAIL'} ${path} ${JSON.stringify({ ...p, f: { ...p.f, page_fields: p.f.page_fields.length } })}`);
  } catch (e) {
    failed++;
    console.log(`FAIL ${path} ${e.message}`);
  }
}
ws.close();
server.close();
assert.equal(failed, 0, `${failed} check(s) failed`);
