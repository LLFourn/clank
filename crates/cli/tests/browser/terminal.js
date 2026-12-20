// The terminal view on a phone: a pane wider and taller than the screen
// pans under a finger on the xterm itself, zellij's scrollback is read
// when the reader reaches the top or asks, and the reader keeps their
// place through repaints while a follower stays on the newest line.
const { open, done, facts, agent } = require('./harness');
const out = [];
const ok = (name, cond, detail = '') => out.push(`${cond ? 'PASS' : 'FAIL'}  ${name}${detail ? ' — ' + detail : ''}`);

const COLS = 160, ROWS = 60;
const table = (id = 'pane-grok', rows = ROWS) => ({ panes: [{ id, label: 'grok', columns: COLS, rows, exited: false }], closed: [] });
const screen = (tag, rows = ROWS) => '\x1b[H' + Array.from({ length: rows }, (_, i) => `${tag} ${String(i).padStart(2, '0')} ${'.'.repeat(140)}\x1b[K`).join('\r\n') + '\x1b[J';
const lines = (n, from = 0) => Array.from({ length: n }, (_, i) => `hist ${String(from + i).padStart(3, '0')} \x1b[32mgreen\x1b[m`);
const send = (page, event, data) => page.evaluate(([e, d]) => window.__send(e, d), [event, data]);
const frames = (page, n = 4) => page.evaluate((n) => new Promise((r) => {
  const step = (k) => (k ? requestAnimationFrame(() => step(k - 1)) : r());
  step(n);
}), n);
const geo = (page) => page.evaluate(() => {
  const el = document.querySelector('.view.terminal.on');
  if (!el) return null;
  const live = el.querySelector('.term').getBoundingClientRect().top - el.getBoundingClientRect().top;
  return { left: el.scrollLeft, top: el.scrollTop, bottom: el.scrollHeight - el.scrollTop - el.clientHeight, wide: el.scrollWidth - el.clientWidth, live };
});
// Where a history row sits in the scroller, and whether it is in sight.
const row = (page, text) => page.evaluate((text) => {
  const el = document.querySelector('.view.terminal.on');
  const r = [...el.querySelectorAll('.past .xterm-rows > div')].find((d) => d.textContent.includes(text));
  if (!r) return null;
  const top = r.getBoundingClientRect().top - el.getBoundingClientRect().top;
  return { top, seen: top >= 0 && top < el.clientHeight };
}, text);
const note = (page) => page.evaluate(() => document.querySelector('.view.terminal.on .history').textContent);
const still = (page) => page.waitForFunction(() => {
  const v = document.querySelector('.view.terminal.on');
  const s = `${v.scrollTop},${v.scrollLeft}`;
  window.__still = s === window.__was ? (window.__still || 0) + 1 : 0;
  window.__was = s;
  return window.__still >= 20;
}, null, { polling: 'raf', timeout: 10000 });
// A finger on an xterm's own surface, so xterm sees the touches before
// the scroller does and could keep them.
async function swipe(page, cdp, dx, dy) {
  const at = await page.evaluate(() => {
    const b = document.querySelector('.view.terminal.on').getBoundingClientRect();
    const x = Math.round(b.left + b.width / 2), y = Math.round(b.top + b.height / 2);
    return { x, y, hit: document.elementFromPoint(x, y)?.closest('.xterm') != null };
  });
  if (!at.hit) throw new Error(`no xterm under the finger at ${at.x},${at.y}`);
  // A gesture far past the end keeps pushing after the scroller stops,
  // and moves it again once history makes room: the reader's own scroll,
  // but not the one a check means.
  if (dy === Infinity || dy === -Infinity) {
    const g = await geo(page);
    dy = dy > 0 ? g.top + 40 : -(g.bottom + 40);
  }
  await cdp.send('Input.synthesizeScrollGesture', { x: at.x, y: at.y, xDistance: dx, yDistance: dy, gestureSourceType: 'touch', speed: Math.max(800, Math.abs(dx) + Math.abs(dy)) });
  // The gesture can deliver its last movement after a pause.
  await still(page); await page.waitForTimeout(500); await still(page); await frames(page);
  return at.hit;
}
// The bridge's answer to the next history read, and every read asked.
async function bridge(page) {
  await page.evaluate(() => {
    window.__asked = [];
    window.__answers = [];
    const stub = window.fetch;
    window.fetch = async (url, opts) => {
      if (!String(url).endsWith('/terminal/history')) return stub(url, opts);
      window.__asked.push(JSON.parse(opts.body));
      const [status, body] = await (window.__answers.shift() || (() => [500, 'no answer set']))();
      return new Response(typeof body === 'string' ? body : JSON.stringify(body), { status, headers: { 'content-type': typeof body === 'string' ? 'text/plain' : 'application/json' } });
    };
  });
}
const answer = (page, status, body) => page.evaluate(([s, b]) => window.__answers.push(() => [s, b]), [status, body]);
const held = (page) => page.evaluate(() => { window.__release = null; window.__answers.push(() => new Promise((go) => { window.__release = go; })); });
const asked = (page) => page.evaluate(() => window.__asked);
const settled = (page) => page.waitForFunction(() => !document.querySelector('.view.terminal.on .earlier').disabled, null, { timeout: 5000 });
// A history that has drawn: the past terminal holds its newest line.
const drawn = (page, text) => page.waitForFunction((text) =>
  [...document.querySelectorAll('.view.terminal.on .past .xterm-rows > div')].some((d) => d.textContent.includes(text)), text, { timeout: 5000 });

async function start() {
  const s = await open(false, { phone: true });
  await bridge(s.page);
  await send(s.page, 'status', facts([agent('grok', 'master', null, null, false)]));
  await send(s.page, 'panes', table());
  await send(s.page, 'pane', { pane_id: 'pane-grok', screen: screen('live'), revision: 1, age_ms: 0 });
  await frames(s.page, 8);
  s.cdp = await s.browser.newCDPSession(s.page);
  return s;
}

(async () => {
  try {
  // ---- panning a pane larger than the phone, and reading its history
  {
    const { browser, page, errors, cdp } = await start();
    const anchor = await page.evaluate(() => getComputedStyle(document.querySelector('.view.terminal.on')).overflowAnchor);
    ok('the terminal scroller has no scroll anchoring to keep the reader’s place for the page', anchor === 'none', anchor);
    let g = await geo(page);
    ok('the pane is wider and taller than the phone', g && g.wide > 300 && g.top > 100, JSON.stringify(g));
    ok('a follower opens at the bottom of the live screen', g && g.bottom <= 1, JSON.stringify(g));
    const before = g;
    const hit = await swipe(page, cdp, -200, 0);
    g = await geo(page);
    ok('the touch lands on the xterm surface', hit);
    ok('a finger on the xterm pans the pane sideways', g.left - before.left >= 150, `${JSON.stringify(before)} → ${JSON.stringify(g)}`);
    await swipe(page, cdp, 0, 200);
    const up = await geo(page);
    ok('a finger on the xterm pans the pane up', before.top - up.top >= 150, `${JSON.stringify(before)} → ${JSON.stringify(up)}`);
    ok('nothing is asked of zellij before the reader reaches the top', (await asked(page)).length === 0);

    await held(page);
    await swipe(page, cdp, 0, Infinity);
    await page.waitForFunction(() => window.__release);
    const atTop = await geo(page);
    await page.evaluate((l) => window.__release([200, { pane: 'pane-grok', lines: l, older: true }]), [...lines(199), `hist 199 ${'w'.repeat(200)}`]);
    await settled(page); await drawn(page, 'hist 198'); await frames(page, 8);
    const q = await asked(page);
    ok('reaching the top asks for the pane’s history once', q.length === 1 && q[0].pane === 'pane-grok' && q[0].label === 'grok', JSON.stringify(q));
    g = await geo(page);
    ok('history arriving above keeps the live screen where the reader left it', Math.abs(g.live - atTop.live) <= 1, `${JSON.stringify(atTop)} → ${JSON.stringify(g)}`);
    ok('the history says what it is', /The last 200 lines zellij held at .*older output is not shown/.test(await note(page)), await note(page));
    ok('a line wider than the pane costs the history nothing above it', (await row(page, 'hist 000')) !== null && (await row(page, 'hist 001')) !== null);

    await swipe(page, cdp, 0, Infinity);
    const first = await row(page, 'hist 000');
    ok('scrolling up reaches the oldest history line', first && first.seen, JSON.stringify(first));
    ok('reaching the top again does not ask again by itself', (await asked(page)).length === 1);

    // ---- a repaint while reading history keeps the reader's place
    await swipe(page, cdp, 0, -1500);
    const reading = await geo(page);
    const name = await page.evaluate(() => {
      const el = document.querySelector('.view.terminal.on'), top = el.getBoundingClientRect().top;
      const r = [...el.querySelectorAll('.past .xterm-rows > div')].find((d) => d.getBoundingClientRect().top - top > 100);
      return r && r.textContent.slice(0, 8);
    });
    const line = name && await row(page, name);
    await send(page, 'pane', { pane_id: 'pane-grok', screen: screen('next'), revision: 2, age_ms: 0 });
    await send(page, 'panes', table());
    await send(page, 'status', facts([agent('grok', 'master', null, null, false)]));
    await frames(page, 8);
    g = await geo(page);
    ok('a reader in the history is not at the bottom', reading.bottom > 200, JSON.stringify(reading));
    ok('a repaint leaves the reader where they were', Math.abs(g.top - reading.top) <= 1 && Math.abs(g.left - reading.left) <= 1, `${JSON.stringify(reading)} → ${JSON.stringify(g)}`);
    const after = line && await row(page, name);
    ok('the line being read stays put through the repaint', line && line.seen && after && Math.abs(after.top - line.top) <= 1, `${name} ${JSON.stringify(line)} → ${JSON.stringify(after)}`);
    ok('a repaint asks nothing of zellij', (await asked(page)).length === 1);

    // ---- a follower at the bottom stays there
    await held(page);
    await page.click('.view.terminal.on .earlier');
    await page.waitForFunction(() => window.__release);
    await swipe(page, cdp, 0, -Infinity);
    g = await geo(page);
    ok('a touch to the bottom follows again', g.bottom <= 1, JSON.stringify(g));
    // xterm stops drawing a screen scrolled out of sight.
    ok('the repaint was drawn on the live screen', await page.evaluate(() => document.querySelector('.view.terminal.on .term').textContent.includes('next 59')));
    await page.evaluate((l) => window.__release([200, { pane: 'pane-grok', lines: l, older: false }]), lines(300, 50));
    await settled(page); await drawn(page, 'hist 349'); await frames(page, 8);
    g = await geo(page);
    ok('history arriving under a follower leaves it at the bottom', g.bottom <= 1, JSON.stringify(g));
    ok('the history read again replaces the last', (await row(page, 'hist 000')) === null && (await row(page, 'hist 050')) !== null);
    await send(page, 'panes', table('pane-grok', ROWS + 10));
    await send(page, 'pane', { pane_id: 'pane-grok', screen: screen('tall', ROWS + 10), revision: 3, age_ms: 0 });
    await frames(page, 8);
    g = await geo(page);
    ok('a taller pane leaves the follower at the bottom', g.bottom <= 1, JSON.stringify(g));
    await send(page, 'pane', { pane_id: 'pane-grok', screen: screen('more', ROWS + 10), revision: 4, age_ms: 0 });
    await frames(page, 8);
    g = await geo(page);
    ok('a repaint leaves the follower at the bottom', g.bottom <= 1, JSON.stringify(g));
    ok('pan and history checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- what the bridge could not give is said, not shown as empty
  {
    const { browser, page, errors } = await start();
    await answer(page, 409, { why: 'zellij did not return `grok`’s scrollback' });
    await page.click('.view.terminal.on .earlier');
    await settled(page); await frames(page);
    let n = await note(page);
    ok('a failed read says history is unavailable and why', /unavailable: zellij did not return/.test(n) && /Try again/.test(n), n);
    await answer(page, 200, { pane: 'pane-grok', lines: [], older: false });
    await page.click('.view.terminal.on .earlier');
    await settled(page); await frames(page);
    n = await note(page);
    ok('an empty scrollback is said to be empty', /held no earlier output/.test(n), n);
    ok('read-failure checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a line that wraps onto far more rows than history has lines
  {
    const { browser, page, errors } = await start();
    await answer(page, 200, { pane: 'pane-grok', lines: ['wrap oldest', `wrap start ${'w'.repeat(1800)} wrap end`], older: false });
    await page.click('.view.terminal.on .earlier');
    await settled(page); await drawn(page, 'wrap end'); await frames(page, 4);
    ok('a long wrapped line keeps the history line above it', (await row(page, 'wrap oldest')) !== null);
    ok('a long wrapped line keeps its own beginning', (await row(page, 'wrap start')) !== null);
    ok('wrapped-history checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- history belongs to the pane it was read from
  {
    const { browser, page, errors } = await start();
    await held(page);
    await page.click('.view.terminal.on .earlier');
    await page.waitForFunction(() => window.__release);
    await send(page, 'panes', table('pane-grok-2'));
    await frames(page, 8);
    const g = await geo(page);
    ok('a new pane opens at its bottom', g.bottom <= 1, JSON.stringify(g));
    await page.evaluate(() => window.__release([200, { pane: 'pane-grok', lines: ['hist 000 old pane'], older: false }]));
    await settled(page); await frames(page, 8);
    ok('a reply for a pane the agent has left is not shown', (await row(page, 'old pane')) === null && !/zellij held/.test(await note(page)), await note(page));
    await answer(page, 200, { pane: 'pane-grok-2', lines: lines(20), older: false });
    await page.click('.view.terminal.on .earlier');
    await settled(page); await drawn(page, 'hist 019');
    await page.evaluate(() => window.__sock.onopen());
    await send(page, 'connection', { connected: true });
    await send(page, 'panes', table('pane-grok-2'));
    await frames(page, 8);
    ok('a reconnect keeps the same pane’s history', (await row(page, 'hist 019')) !== null);
    await page.evaluate((t) => { document.querySelector('.view.terminal.on').scrollTop = 100; window.__send('panes', t); }, table('pane-grok-3'));
    await frames(page, 8);
    const g3 = await geo(page);
    ok('a new pane opens at its bottom though the old one was being scrolled', g3.bottom <= 1, JSON.stringify(g3));
    ok('a new pane drops the old one’s history', (await row(page, 'hist 019')) === null && !/zellij held/.test(await note(page)), await note(page));
    ok('ownership checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a reader's scroll the page has not yet heard of still counts
  {
    const { browser, page, errors } = await start();
    await held(page);
    await page.evaluate(() => document.querySelector('.view.terminal.on .earlier').click());
    await page.waitForFunction(() => window.__release);
    const moved = await page.evaluate((l) => {
      const el = document.querySelector('.view.terminal.on');
      el.scrollTop = 100;
      const live = el.querySelector('.term').getBoundingClientRect().top - el.getBoundingClientRect().top;
      window.__release([200, { pane: 'pane-grok', lines: l, older: false }]);
      return live;
    }, lines(100));
    await settled(page); await drawn(page, 'hist 099'); await frames(page, 8);
    const g = await geo(page);
    ok('history landing before the reader’s scroll event keeps the reader’s place', Math.abs(g.live - moved) <= 1 && g.bottom > 100, `${moved} → ${JSON.stringify(g)}`);
    ok('unheard-scroll checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- what changes above or below the live screen leaves a reader be
  {
    const { browser, page, errors, cdp } = await start();
    await answer(page, 200, { pane: 'pane-grok', lines: lines(200), older: false });
    await swipe(page, cdp, 0, Infinity);
    await settled(page); await drawn(page, 'hist 199'); await frames(page, 8);
    await held(page);
    await page.click('.view.terminal.on .earlier');
    await page.waitForFunction(() => window.__release);
    await swipe(page, cdp, 0, -1500);
    let before = await geo(page);
    await page.evaluate((l) => window.__release([200, { pane: 'pane-grok', lines: l, older: false }]), lines(200, 1));
    await settled(page); await drawn(page, 'hist 200'); await frames(page, 8);
    let g = await geo(page);
    ok('history replaced under a reader deep in it keeps the live screen in place', before.bottom > 500 && Math.abs(g.live - before.live) <= 1 && g.bottom > 500,
       `${JSON.stringify(before)} → ${JSON.stringify(g)}`);

    await held(page);
    await swipe(page, cdp, 0, Infinity);
    await page.click('.view.terminal.on .earlier');
    await page.waitForFunction(() => window.__release);
    await swipe(page, cdp, 0, -1500);
    before = await geo(page);
    await page.evaluate((l) => window.__release([200, { pane: 'pane-grok', lines: l, older: false }]), lines(20, 300));
    await settled(page); await drawn(page, 'hist 319'); await frames(page, 8);
    await send(page, 'pane', { pane_id: 'pane-grok', screen: screen('after'), revision: 5, age_ms: 0 });
    await frames(page, 8);
    const shrunk = await geo(page);
    ok('history shrinking under a reader deep in it is not the reader following', before.bottom > 500 && shrunk.bottom > 100, `${JSON.stringify(before)} → ${JSON.stringify(shrunk)}`);
    await answer(page, 200, { pane: 'pane-grok', lines: lines(200, 1), older: false });
    await swipe(page, cdp, 0, Infinity);
    await page.click('.view.terminal.on .earlier');
    await settled(page); await drawn(page, 'hist 200'); await frames(page, 8);
    await swipe(page, cdp, 0, -1500);
    g = await geo(page);

    await send(page, 'panes', { ...table(), stalled: 'the subscription ended and will not be restarted until a viewer asks for it again from this page' });
    await page.waitForFunction(() => /updates stopped/.test(document.querySelector('.view.terminal.on .fresh').textContent));
    await frames(page, 8);
    const grown = await geo(page);
    ok('a status line above the live screen growing leaves the live screen in place', Math.abs(grown.live - g.live) <= 1, `${JSON.stringify(g)} → ${JSON.stringify(grown)}`);
    await send(page, 'panes', table());
    await frames(page, 8);

    await swipe(page, cdp, 0, -Infinity);
    await swipe(page, cdp, 0, 60);
    before = await geo(page);
    await send(page, 'panes', table('pane-grok', ROWS - 10));
    await frames(page, 8);
    await send(page, 'panes', table('pane-grok', ROWS));
    await frames(page, 8);
    g = await geo(page);
    ok('a pane shrinking under a reader near the bottom is not the reader following', before.bottom > 20 && g.bottom > 20, `${JSON.stringify(before)} → ${JSON.stringify(g)}`);
    ok('change-around checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- history that grows after the page placed it: xterm writes
  // later, and a line wider than the pane takes more rows than asked for
  {
    const { browser, page, errors, cdp } = await start();
    // Enough for xterm to take several frames, so the growth lands after
    // the frame where the note above it resized and placed the pane anyway.
    const wide = (from) => Array.from({ length: 1000 }, (_, i) => `wide ${String(from + i).padStart(4, '0')} ${'x'.repeat(400)}`);
    await answer(page, 200, { pane: 'pane-grok', lines: lines(200), older: false });
    await swipe(page, cdp, 0, Infinity);
    await settled(page); await drawn(page, 'hist 199'); await frames(page, 8);
    await held(page);
    await page.click('.view.terminal.on .earlier');
    await page.waitForFunction(() => window.__release);
    await swipe(page, cdp, 0, -1500);
    const before = await geo(page);
    await page.evaluate((l) => window.__release([200, { pane: 'pane-grok', lines: l, older: false }]), wide(0));
    await settled(page); await drawn(page, 'wide 0999'); await frames(page, 8);
    let g = await geo(page);
    ok('history growing after it is written keeps a reader’s live screen in place', before.bottom > 500 && Math.abs(g.live - before.live) <= 1,
       `${JSON.stringify(before)} → ${JSON.stringify(g)}`);
    await held(page);
    await page.click('.view.terminal.on .earlier');
    await page.waitForFunction(() => window.__release);
    await swipe(page, cdp, 0, -Infinity);
    await page.evaluate((l) => window.__release([200, { pane: 'pane-grok', lines: l, older: false }]), wide(1000));
    await settled(page); await drawn(page, 'wide 1999'); await frames(page, 8);
    g = await geo(page);
    ok('history growing after it is written leaves a follower at the bottom', g.bottom <= 1, JSON.stringify(g));
    ok('late-growth checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- an agent shown anew opens its terminal at the bottom
  {
    const { browser, page, errors, cdp } = await start();
    await send(page, 'status', facts([agent('grok', 'master', null, null, false), agent('codex', 'reviewer', null, null, false)]));
    await send(page, 'panes', { panes: [...table().panes, { id: 'pane-codex', label: 'codex', columns: COLS, rows: ROWS, exited: false }], closed: [] });
    await frames(page, 8);
    await swipe(page, cdp, 0, 200);
    let g = await geo(page);
    ok('the reader has left the bottom', g.bottom > 100, JSON.stringify(g));
    await page.evaluate(() => document.querySelector('#roster a[data-label="codex"]').click());
    await frames(page, 8);
    const other = await page.evaluate(() => document.querySelector('#roster a[aria-current="true"]')?.dataset.label === 'codex');
    await page.evaluate(() => document.querySelector('#roster a[data-label="grok"]').click());
    await frames(page, 8);
    g = await geo(page);
    ok('switching agents and back opens at the bottom', other && g.bottom <= 1, JSON.stringify(g));
    ok('agent-switch checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }
  } catch (err) {
    ok('terminal check completed', false, String(err && err.stack || err));
  }
  try { await done(); } catch (err) {}
  console.log(out.join('\n'));
  process.exit(out.some((line) => line.startsWith('FAIL')) ? 1 : 0);
})();
