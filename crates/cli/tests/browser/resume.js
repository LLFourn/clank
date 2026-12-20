// A phone put to sleep and woken: the page comes back where its reader
// left it. Chromium here never really hides a page, so the checks hide
// it themselves (visibilityState, visibilitychange, pagehide/pageshow)
// and do what a sleeping phone does in between -- lay the page out at
// another size and back, or restore a scroll position -- inside one task,
// where nothing paints, observes a size or dispatches a scroll until
// the page is visible again.
const { open, done, facts, agent, text } = require('./harness');
const out = [];
const ok = (name, cond, detail = '') => out.push(`${cond ? 'PASS' : 'FAIL'}  ${name}${detail ? ' — ' + detail : ''}`);

const prose = (id) => text(id, 'agent', `turn ${id}`,
  `<p>Turn ${id}. ${'A line long enough to wrap across the column more than once on a phone. '.repeat(3)}</p>`);
const ids = (from, to) => Array.from({ length: to - from }, (_, i) => `t${from + i}`);
const window_ = (list) => ({ agent: 'grok', session: 's1', generation: 1, turns: list.map(prose) });
const COLS = 160, ROWS = 60;
const table = (rows = ROWS) => ({ panes: [{ id: 'pane-grok', label: 'grok', columns: COLS, rows, exited: false }], closed: [] });
const screen = (tag) => '\x1b[H' + Array.from({ length: ROWS }, (_, i) => `${tag} ${String(i).padStart(2, '0')} ${'.'.repeat(140)}\x1b[K`).join('\r\n') + '\x1b[J';

const send = (page, event, data) => page.evaluate(([e, d]) => window.__send(e, d), [event, data]);
const one = (page, id) => send(page, 'turn', { agent: 'grok', session: 's1', generation: 1, turn: prose(id) });
const repaint = (page, tag) => send(page, 'pane', { pane_id: 'pane-grok', screen: screen(tag), revision: 2, age_ms: 0 });
const frames = (page, n = 4) => page.evaluate((n) => new Promise((r) => {
  const step = (k) => (k ? requestAnimationFrame(() => step(k - 1)) : r());
  step(n);
}), n);
const near = (a, b) => a != null && b != null && Math.abs(a - b) <= 1;

// `how` is which signals the browser gives: some give only one pair.
const SLEEP = () => {
  window.__vis = 'visible';
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => window.__vis });
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => window.__vis !== 'visible' });
  const visibility = (s) => { window.__vis = s; document.dispatchEvent(new Event('visibilitychange')); };
  const transition = (type) => window.dispatchEvent(new PageTransitionEvent(type, { persisted: true }));
  window.__hide = (how = 'both') => { if (how !== 'visibility') transition('pagehide'); if (how !== 'page') visibility('hidden'); };
  // An open socket reconnects at once and repaints the transcript; one
  // the phone closed while asleep reconnects only after a back-off.
  window.__wake = (how = 'both', socket = 'open') => {
    window.__sock.readyState = socket === 'open' ? 1 : 3;
    if (how !== 'page') visibility('visible');
    if (how !== 'visibility') transition('pageshow');
  };
  window.__layout = (w, h) => {
    const s = document.documentElement.style;
    s.width = w || ''; s.height = h || '';
    document.querySelector('.view.on').scrollTop;
  };
};
// Wider reflows the transcript shorter, so its end moves up and the
// scroller clamps. Chromium's scroll anchoring undoes a clamp of the
// terminal once its size comes back, so the terminal's checks sleep
// through a restored position instead.
const WIDE = ['844px', '390px'];
const unpainted = (page, [w, h], how) => page.evaluate(([w, h, how]) => { __hide(how); __layout(w, h); __layout(); __wake(how); }, [w, h, how]);
const restored = (page, top, socket) => page.evaluate(([top, socket]) => {
  __hide(); document.querySelector('.view.on').scrollTop = top; __wake('both', socket);
}, [top, socket]);

const view = (page) => page.evaluate(() => {
  const v = document.querySelector('.view.transcript.on');
  return { top: v.scrollTop, bottom: v.scrollHeight - v.scrollTop - v.clientHeight };
});
const offset = (page, id) => page.evaluate((id) => {
  const v = document.querySelector('.view.transcript.on');
  return v.querySelector(`[data-id="${CSS.escape(id)}"]`).getBoundingClientRect().top - v.getBoundingClientRect().top;
}, id);
const firstInSight = (page) => page.evaluate(() => {
  const v = document.querySelector('.view.transcript.on');
  return [...v.querySelectorAll('.turn[data-id]')].find((e) => e.getBoundingClientRect().top > v.getBoundingClientRect().top).dataset.id;
});
const pane = (page) => page.evaluate(() => {
  const el = document.querySelector('.view.terminal.on');
  return { top: el.scrollTop, bottom: el.scrollHeight - el.scrollTop - el.clientHeight,
    live: el.querySelector('.term').getBoundingClientRect().top - el.getBoundingClientRect().top };
});
// The reader's own scroll, as far as the page can tell: it ends where
// the page did not put it.
const scrollTo = async (page, sel, from) => {
  await page.evaluate(([sel, from]) => { const el = document.querySelector(sel); el.scrollTop = el.scrollHeight - el.clientHeight - from; }, [sel, from]);
  await frames(page);
};
const still = (page, sel) => page.waitForFunction((sel) => {
  const s = document.querySelector(sel).scrollTop;
  window.__still = s === window.__was ? (window.__still || 0) + 1 : 0;
  window.__was = s;
  return window.__still >= 20;
}, sel, { polling: 'raf', timeout: 10000 });
const swipe = async (page, cdp, sel, dy) => {
  await cdp.send('Input.synthesizeScrollGesture', { x: 195, y: 300, yDistance: dy, gestureSourceType: 'touch', speed: Math.max(800, Math.abs(dy)) });
  await still(page, sel); await page.waitForTimeout(300); await still(page, sel); await frames(page);
};

async function transcript() {
  const s = await open(false, { phone: true });
  await s.page.evaluate(SLEEP);
  await send(s.page, 'status', facts([agent('grok', 'master', null, null, true)]));
  await send(s.page, 'panes', table());
  await send(s.page, 'turns', window_(ids(0, 60)));
  await frames(s.page);
  return s;
}
async function terminal() {
  const s = await open(false, { phone: true });
  await s.page.evaluate(SLEEP);
  await send(s.page, 'status', facts([agent('grok', 'master', null, null, false)]));
  await send(s.page, 'panes', table());
  await repaint(s.page, 'live');
  await frames(s.page, 8);
  return s;
}
const T = '.view.transcript.on', P = '.view.terminal.on';

(async () => {
  try {
  // ---- a follower wakes at the bottom
  for (const how of ['both', 'visibility', 'page']) {
    const { browser, page, errors } = await transcript();
    await unpainted(page, WIDE, how);
    await frames(page);
    let g = await view(page);
    ok(`a follower wakes at the bottom after a wider layout while asleep (${how})`, g.bottom <= 1, JSON.stringify(g));
    await one(page, 'woke');
    await frames(page);
    g = await view(page);
    ok(`a woken follower still follows (${how})`, g.bottom <= 1, JSON.stringify(g));
    ok(`wake (${how}) has no script errors`, errors.length === 0, errors.join('; '));
    await browser.close();
  }
  {
    const { browser, page, errors } = await transcript();
    await restored(page, 500);
    await frames(page);
    const g = await view(page);
    ok('a follower wakes at the bottom whatever position the browser restores', g.bottom <= 1, JSON.stringify(g));
    ok('restored-position wake has no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a reader wakes on the turn they were reading
  for (const [what, sleep] of [
    ['a wider layout while asleep', (page) => unpainted(page, WIDE)],
    ['a position the browser restores', (page) => restored(page, 500)],
  ]) {
    const { browser, page, errors } = await transcript();
    await scrollTo(page, T, 1200);
    const id = await firstInSight(page);
    const at = await offset(page, id);
    await sleep(page);
    await frames(page);
    const g = await view(page);
    ok(`a reader wakes on their turn after ${what}`, near(await offset(page, id), at) && g.bottom > 900,
       `${id} ${await offset(page, id)} vs ${at}, ${JSON.stringify(g)}`);
    ok(`reader wake after ${what} has no script errors`, errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a turn painted while asleep, before the layout that clamps
  {
    const { browser, page, errors } = await transcript();
    await page.evaluate(() => __hide());
    await one(page, 'asleep');
    await frames(page);
    await page.evaluate(([w, h]) => { __layout(w, h); __layout(); __wake(); }, WIDE);
    await frames(page);
    let g = await view(page);
    ok('a follower sent a turn while asleep wakes at the bottom', g.bottom <= 1, JSON.stringify(g));

    await scrollTo(page, T, 1200);
    const id = await firstInSight(page);
    const at = await offset(page, id);
    await page.evaluate(() => __hide());
    await one(page, 'asleep-2');
    await frames(page);
    await page.evaluate(([w, h]) => { __layout(w, h); __layout(); __wake(); }, WIDE);
    await frames(page);
    g = await view(page);
    ok('a reader sent a turn while asleep wakes on their turn', near(await offset(page, id), at) && g.bottom > 900,
       `${id} ${await offset(page, id)} vs ${at}, ${JSON.stringify(g)}`);
    ok('asleep-turn checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- the reconnect's snapshot, with turns missed while asleep
  for (const when of ['before the page paints', 'after the page paints']) {
    for (const reading of [false, true]) {
      const { browser, page, errors } = await transcript();
      let id, at;
      if (reading) { await scrollTo(page, T, 1200); id = await firstInSight(page); at = await offset(page, id); }
      const snapshot = [
        ['status', facts([agent('grok', 'master', null, null, true)])], ['panes', table()], ['turns', window_(ids(0, 80))],
      ];
      if (when === 'before the page paints') {
        await page.evaluate(([[w, h], frames]) => {
          __hide(); __layout(w, h); __layout(); __wake();
          for (const [e, d] of frames) window.__send(e, d);
        }, [WIDE, snapshot]);
      } else {
        await unpainted(page, WIDE);
        await frames(page);
        for (const [e, d] of snapshot) await send(page, e, d);
      }
      await frames(page);
      const g = await view(page);
      const newest = await page.evaluate(() => !!document.querySelector('[data-id="t79"]'));
      if (reading) ok(`a reader keeps their turn through a reconnect snapshot of new turns ${when}`,
        newest && near(await offset(page, id), at) && g.bottom > 900, `${newest} ${id} ${await offset(page, id)} vs ${at}, ${JSON.stringify(g)}`);
      else ok(`a follower is at the newest turn of a reconnect snapshot ${when}`, newest && g.bottom <= 1, `${newest} ${JSON.stringify(g)}`);
      ok(`snapshot ${when} (${reading ? 'reader' : 'follower'}) has no script errors`, errors.length === 0, errors.join('; '));
      await browser.close();
    }
  }

  // ---- sizes that change while asleep and come back before waking
  {
    const { browser, page, errors } = await transcript();
    await page.evaluate(() => __hide());
    await page.setViewportSize({ width: 844, height: 390 });
    await frames(page);
    await page.setViewportSize({ width: 390, height: 780 });
    await frames(page);
    await page.evaluate(() => __wake('both', 'closed'));
    await frames(page);
    const g = await view(page);
    ok('a follower laid out wider and back while asleep wakes at the bottom', g.bottom <= 1, JSON.stringify(g));
    ok('painted-asleep checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- the reader's own scrolling still decides after waking
  {
    const { browser, page, errors } = await transcript();
    const cdp = await browser.newCDPSession(page);
    await restored(page, 500, 'closed');
    await frames(page);
    await swipe(page, cdp, T, 600);
    const id = await firstInSight(page);
    const at = await offset(page, id);
    await one(page, 'w1');
    await frames(page);
    const g = await view(page);
    ok('a swipe up after waking leaves following', near(await offset(page, id), at) && g.bottom > 300,
       `${id} ${await offset(page, id)} vs ${at}, ${JSON.stringify(g)}`);
    ok('woken-input checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- the terminal keeps the same rule
  {
    const { browser, page, errors } = await terminal();
    await restored(page, 100);
    await frames(page, 8);
    const g = await pane(page);
    ok('a terminal follower wakes at the bottom whatever position the browser restores', g.bottom <= 1, JSON.stringify(g));
    ok('terminal follower wake has no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }
  {
    const { browser, page, errors } = await terminal();
    await scrollTo(page, P, 150);
    const before = await pane(page);
    await restored(page, 20);
    await frames(page, 8);
    const g = await pane(page);
    ok('a terminal reader wakes with the live screen where they left it', near(g.live, before.live) && g.bottom > 100,
       `${JSON.stringify(before)} → ${JSON.stringify(g)}`);
    ok('terminal reader wake has no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }
  {
    const { browser, page, errors } = await terminal();
    const cdp = await browser.newCDPSession(page);
    await restored(page, 100, 'closed');
    await frames(page, 8);
    await swipe(page, cdp, P, 200);
    await send(page, 'panes', table(ROWS + 10));
    await frames(page, 8);
    const g = await pane(page);
    ok('a swipe up the terminal after waking leaves following', g.bottom > 100, JSON.stringify(g));
    ok('terminal woken-input checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }
  } catch (err) {
    ok('resume check completed', false, String(err && err.stack || err));
  }
  try { await done(); } catch (err) {}
  console.log(out.join('\n'));
  process.exit(out.some((line) => line.startsWith('FAIL')) ? 1 : 0);
})();
