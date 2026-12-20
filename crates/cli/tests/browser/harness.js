// Serves the real page.html over a real origin, with a stub socket and
// a stub Terminal, so the page's own code runs against synthetic frames.
const { chromium } = require('playwright');
const http = require('http');
const fs = require('fs');
const path = require('path');

const ASSETS = path.join(__dirname, '../../../web/assets');
const SOURCE = fs.readFileSync(path.join(ASSETS, 'page.html'), 'utf8')
  .replace('/*__CLANK_DOOR__*/', fs.readFileSync(path.join(__dirname, '../../../web-cloudflare/assets/door.js'), 'utf8'))
  .replace('/*__CLANK_COMPOSER__*/', fs.readFileSync(path.join(ASSETS, 'composer.js'), 'utf8'));
const PAGE = SOURCE
  .replace(/<link[^>]*>/g, '')
  .replace(/<script src=[^>]*><\/script>/g, '<script>window.Terminal=function(){return{open(){},write(){},resize(){},scrollToBottom(){},dispose(){}}};</script>');
// The vendored xterm itself, for checks of what it does with a touch.
const XTERM_PAGE = SOURCE
  .replace(/<link[^>]*>/g, () => `<style>${fs.readFileSync(path.join(ASSETS, 'vendor/xterm.css'), 'utf8')}</style>`)
  .replace(/<script src=[^>]*><\/script>/g, () => `<script>${fs.readFileSync(path.join(ASSETS, 'vendor/xterm.js'), 'utf8')}</script>`);

const STUB = `
  window.__frames = [];
  window.WebSocket = class {
    constructor() { window.__sock = this; setTimeout(() => { if (this.onopen) this.onopen(); if (this.onmessage) window.__send("connection", { connected: true }); }, 0); }
    close() {}
  };
  window.__send = (event, data) => window.__sock.onmessage({ data: 'event: ' + event + '\\ndata: ' + JSON.stringify(data) });
  window.__refuse = (why, status = 409) => new Response(JSON.stringify({ why }), { status, headers: { 'content-type': 'application/json' } });
  window.fetch = async (url, opts) => {
    window.__frames.push([url, opts && opts.body]);
    return { ok: true, status: 200, text: async () => 'ok' };
  };
`;

// A current TUI's frame: one that says nothing of its build is an older
// TUI's, which the page warns about.
const facts = (agents, extra = {}) => ({
  upgrade: { reach: 'everything' },
  facts: {
    project: 'the-repo', lamp: 'lamp', plan: 'foo', hue: '#5f5fff', correction: null,
    agents, ledger: { plan: 'foo', gate: 'unreviewed', dirty: null, queue: 0, stash: 0, blocks: [], rows: [] },
    ...extra,
  },
});
const agent = (label, role, owes = null, last = null, transcript = false, ended = null) => ({ label, role, owes, last, transcript, ended });
const turn = (id, who, body, at) => ({ id, who, at: at || Math.floor(Date.now()/1000), body });
const text = (id, who, md, html) => turn(id, who, { kind: 'text', text: md, html });
const tool = (id, name, input, output) => turn(id, 'agent', { kind: 'tool', name, input, output, images: [] });
const turns = (agent, list) => ({ agent, session: 's1', generation: 1, turns: list });

const panes = (labels) => ({ panes: labels.map((l) => ({ id: 'pane-' + l, label: l, columns: 80, rows: 24, exited: false })), closed: [] });

let server, port, browser;
// `deny`: a browser that refuses site data, where even READING
// either store throws — a private window, or storage blocked.
// `phone`: a touch screen at a phone's size, drawing with the real xterm.
async function open(deny, { phone = false } = {}) {
  if (!server) {
    server = http.createServer((req, res) => { res.setHeader('content-type', 'text/html'); res.end(req.url.startsWith('/xterm') ? XTERM_PAGE : PAGE); });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    port = server.address().port;
    // CLANK_CHROMIUM points at an already-downloaded build; without
    // it playwright uses whatever `npx playwright install` fetched.
    const exe = process.env.CLANK_CHROMIUM;
    browser = await chromium.launch(exe ? { executablePath: exe } : {});
  }
  const ctx = await browser.newContext(phone
    ? { viewport: { width: 390, height: 780 }, hasTouch: true, isMobile: true }
    : { viewport: { width: 390, height: 780 } });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await ctx.addInitScript(STUB);
  if (deny) await ctx.addInitScript(`
    for (const name of ['localStorage', 'sessionStorage']) {
      Object.defineProperty(window, name, { get() { throw new Error('Access is denied for this document.'); } });
    }
  `);
  await page.goto(`http://127.0.0.1:${port}/${phone ? 'xterm' : ''}`);
  // A page that died on load never gets here: the socket is the
  // first thing its script does.
  await page.waitForFunction(() => !!window.__sock, null, { timeout: 5000 });
  return { browser: ctx, page, errors };
}
const done = async () => { await browser.close(); server.close(); };
module.exports = { open, done, facts, agent, panes, turn, text, tool, turns };
