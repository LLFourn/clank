// The transcript moves only when its reader asks: a follower stays on
// the newest line through every change in size, and a reader stays on
// the turn they are reading through every repaint.
// Headless chromium hides scrollbars, and a hidden one cannot be dragged.
const { chromium } = require('playwright');
const launch = chromium.launch.bind(chromium);
chromium.launch = (o = {}) => launch({ ...o, ignoreDefaultArgs: ['--hide-scrollbars'] });
const { open, done, facts, agent, panes, text, tool } = require('./harness');
const out = [];
const ok = (name, cond, detail = '') => out.push(`${cond ? 'PASS' : 'FAIL'}  ${name}${detail ? ' — ' + detail : ''}`);

const prose = (id) => text(id, 'agent', `turn ${id}`,
  `<p>Turn ${id}. ${'A line long enough to wrap across the column more than once on a phone. '.repeat(3)}</p>`);
const run = (id) => tool(id, 'shell', `ls ${id}`, 'done');
const ids = (from, to) => Array.from({ length: to - from }, (_, i) => `t${from + i}`);
const window_ = (list, session = 's1') => ({ agent: 'grok', session, generation: 1, turns: list });
const history = (list) => list.map((id) => (id.startsWith('a') ? run(id) : prose(id)));

// Every question is asked after layout and observers have run: a
// ResizeObserver notifies after layout, and a scroll event for a scroll
// set in that frame is dispatched before the next frame's callbacks.
const frames = (page, n = 3) => page.evaluate((n) => new Promise((r) => {
  const step = (k) => (k ? requestAnimationFrame(() => step(k - 1)) : r());
  step(n);
}), n);
const view = (page) => page.evaluate(() => {
  const v = document.querySelector('.view.transcript.on');
  return v ? { bottom: v.scrollHeight - v.scrollTop - v.clientHeight, height: v.clientHeight } : null;
});
const offset = (page, id) => page.evaluate((id) => {
  const v = document.querySelector('.view.transcript.on');
  const el = v && v.querySelector(`[data-id="${CSS.escape(id)}"]`);
  return el ? el.getBoundingClientRect().top - v.getBoundingClientRect().top : null;
}, id);
const near = (a, b) => a != null && b != null && Math.abs(a - b) <= 1;
// A wheel, key or touch scroll may animate, and can pause mid-way: one
// bound for the bottom is over once it is there, and any is over once
// the position has held for a good many frames.
const still = (page, end = false) => page.waitForFunction((end) => {
  const v = document.querySelector('.view.transcript.on');
  const s = v.scrollTop;
  window.__still = s === window.__was ? (window.__still || 0) + 1 : 0;
  window.__was = s;
  return window.__still >= 20 && (!end || v.scrollHeight - s - v.clientHeight <= 1);
}, end, { polling: 'raf', timeout: 10000 });
const wheel = async (page, dy) => {
  await page.mouse.move(195, 300);
  await page.mouse.wheel(0, dy);
  await still(page, dy > 10000);
  await frames(page);
};
const readAt = async (page, id, at) => wheel(page, (await offset(page, id)) - at);
const send = (page, event, data) => page.evaluate(([e, d]) => window.__send(e, d), [event, data]);
const one = (page, t, session = 's1') => send(page, 'turn', { agent: 'grok', session, generation: 1, turn: t });

async function start(list, { status = true } = {}) {
  const s = await open();
  if (status) {
    await send(s.page, 'status', facts([agent('grok', 'master', null, null, true)]));
    await send(s.page, 'panes', panes(['grok']));
  }
  if (list) await send(s.page, 'turns', window_(history(list)));
  await frames(s.page);
  return s;
}

(async () => {
  try {
  // ---- the first presentation is at the newest turn
  {
    const { browser, page, errors } = await start(ids(0, 60), { status: false });
    await send(page, 'status', facts([agent('grok', 'master', null, null, true)]));
    await send(page, 'panes', panes(['grok']));
    await frames(page);
    const g = await view(page);
    ok('turns that arrived before the view was shown open at the bottom', g && g.bottom <= 1, JSON.stringify(g));
    ok('first presentation has no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }
  {
    const { browser, page, errors } = await start(null);
    await send(page, 'status', facts([agent('grok', 'master', null, null, true), agent('codex', 'reviewer', null, null, true)]));
    await send(page, 'turns', { ...window_(history(ids(0, 60))), agent: 'codex' });
    await frames(page);
    await send(page, 'status', facts([agent('grok', 'master', null, null, true),
      agent('codex', 'reviewer', { kind: 'review', since: 1 }, null, true)]));
    await frames(page);
    const shown = await page.evaluate(() => document.querySelector('.view.transcript.on .turns')?.dataset.agent);
    const g = await view(page);
    ok('an agent whose turns arrived while it was hidden opens at the bottom', shown === 'codex' && g && g.bottom <= 1,
       `${shown} ${JSON.stringify(g)}`);
    ok('hidden agent presentation has no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a follower stays on the newest line through every change in size
  {
    const { browser, page, errors } = await start(ids(0, 40));
    let release;
    const held = new Promise((r) => { release = r; });
    await page.route('**/late.png', async (route) => { await held; await route.fulfill({ status: 200, contentType: 'image/svg+xml',
      body: '<svg xmlns="http://www.w3.org/2000/svg" width="300" height="600"><rect width="300" height="600" fill="teal"/></svg>' }); });
    await one(page, text('pic', 'agent', '![late](/late.png)', '<p><img alt="late" src="/late.png"></p>'));
    await frames(page);
    let g = await view(page);
    ok('a follower is at the bottom after a paint', g.bottom <= 1, JSON.stringify(g));
    release();
    await page.waitForFunction(() => { const i = document.querySelector('img[alt="late"]'); return i && i.complete && i.naturalHeight > 0; });
    await frames(page);
    g = await view(page);
    ok('an image that grows after the paint leaves the follower at the bottom', g.bottom <= 1, JSON.stringify(g));
    await one(page, prose('after-pic'));
    await frames(page);
    g = await view(page);
    ok('the page pinning the bottom is not the reader leaving it', g.bottom <= 1, JSON.stringify(g));
    await page.setViewportSize({ width: 390, height: 560 });
    await frames(page);
    g = await view(page);
    ok('a smaller viewport leaves the follower at the bottom', g.bottom <= 1, JSON.stringify(g));
    await page.fill('#text', 'one\ntwo\nthree\nfour\nfive\nsix');
    await frames(page);
    g = await view(page);
    ok('a growing composer leaves the follower at the bottom', g.bottom <= 1, JSON.stringify(g));
    await send(page, 'turns', window_(history(ids(30, 40))));
    await frames(page);
    await one(page, prose('after-shrink'));
    await frames(page);
    g = await view(page);
    ok('content shrinking under a follower is not the reader leaving', g.bottom <= 1, JSON.stringify(g));
    ok('follower checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a reader stays on the turn they are reading
  {
    const list = [...ids(0, 10), 'a1', 'a2', 'a3', ...ids(10, 50)];
    const { browser, page, errors } = await start(list);
    // Once the turns above it are evicted the run is the first thing in
    // the transcript, so the reader sits on its bottom edge: the only
    // place both it and the turn after it can keep their offsets.
    const run = await page.evaluate(() => document.querySelector('[data-id="g:a1"]').getBoundingClientRect().height);
    await readAt(page, 'g:a1', 8 - run);
    const at = await offset(page, 'g:a1');
    let g = await view(page);
    ok('a reader can scroll up from the bottom', g.bottom > 200 && near(at, 8 - run), `${at} ${JSON.stringify(g)}`);
    await one(page, prose('t50'));
    await frames(page);
    ok('a turn appended below the reader does not move them', near(await offset(page, 'g:a1'), at));
    await send(page, 'status', facts([agent('grok', 'master', null, null, true)]));
    await send(page, 'panes', panes(['grok']));
    await frames(page);
    g = await view(page);
    ok('a status and pane refresh does not move the reader', near(await offset(page, 'g:a1'), at) && g.bottom > 200,
       `${await offset(page, 'g:a1')} ${JSON.stringify(g)}`);
    await send(page, 'turns', window_(history(['a2', 'a3', ...ids(10, 51)])));
    await frames(page);
    const rekeyed = await page.evaluate(() => !document.querySelector('[data-id="g:a1"]') && !!document.querySelector('[data-id="g:a2"]'));
    ok('evicting the turns above and re-keying the run under the reader does not move it',
       rekeyed && near(await offset(page, 'g:a2'), at), `${rekeyed} ${await offset(page, 'g:a2')} vs ${at}`);
    const next = await offset(page, 't10');
    await send(page, 'turns', window_(history(ids(10, 51))));
    await frames(page);
    ok('evicting the anchored run keeps the turn after it where it was', near(await offset(page, 't10'), next),
       `${await offset(page, 't10')} vs ${next}`);
    ok('reader checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a reader near the bottom stays reading when layout clamps them to it
  for (const [how, grow] of [
    ['the viewport grows', (page) => page.setViewportSize({ width: 390, height: 1100 })],
    ['the composer shrinks', (page) => page.fill('#text', '')],
  ]) {
    const { browser, page, errors } = await start(ids(0, 40));
    if (how === 'the composer shrinks') { await page.fill('#text', 'one\ntwo\nthree\nfour\nfive\nsix'); await frames(page); }
    await wheel(page, -60);
    await grow(page);
    await frames(page);
    const clamped = await view(page);
    const id = await page.evaluate(() => {
      const v = document.querySelector('.view.transcript.on');
      return [...v.querySelectorAll('.turn[data-id]')].find((e) => e.getBoundingClientRect().top > v.getBoundingClientRect().top).dataset.id;
    });
    const at = await offset(page, id);
    await one(page, prose('after-clamp'));
    await frames(page);
    const g = await view(page);
    ok(`a reader clamped to the bottom when ${how} stays on their turn when one arrives`,
       clamped.bottom <= 1 && near(await offset(page, id), at) && g.bottom > 0,
       `clamped ${JSON.stringify(clamped)} then ${JSON.stringify(g)}, ${id} ${await offset(page, id)} vs ${at}`);
    ok(`clamp when ${how} has no script errors`, errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a turn gone from under the reader hands over to the next in sight
  {
    const { browser, page, errors } = await start(ids(0, 50));
    await readAt(page, 't20', -2);
    const next = await offset(page, 't21');
    await send(page, 'turns', window_(history([...ids(0, 20), ...ids(21, 50)])));
    await frames(page);
    ok('removing the turn the reader is on keeps the next one where it was', near(await offset(page, 't21'), next),
       `${await offset(page, 't21')} vs ${next}`);
    ok('hand-over has no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a reader who looks at another tab comes back to the same turn
  {
    const { browser, page, errors } = await start(ids(0, 50));
    await readAt(page, 't20', 200);
    const at = await offset(page, 't20');
    await page.click('#mode-terminal');
    await frames(page);
    await send(page, 'turns', window_(history(ids(5, 51))));
    await frames(page);
    await page.click('#mode-transcript');
    await frames(page);
    ok('a reader who switched to Terminal and back is on the same turn', near(await offset(page, 't20'), at),
       `${await offset(page, 't20')} vs ${at}`);
    ok('tab switch has no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- the reader leaves and resumes following by any input
  {
    const { browser, page, errors } = await start(ids(0, 50));
    await wheel(page, -600);
    await wheel(page, 100000);
    await one(page, prose('w1'));
    await frames(page);
    let g = await view(page);
    ok('wheeling back to the bottom resumes following', g.bottom <= 1, JSON.stringify(g));

    await page.mouse.click(60, 300);
    await page.keyboard.press('PageUp');
    await still(page); await frames(page);
    const at = await page.evaluate(() => {
      const v = document.querySelector('.view.transcript.on');
      const el = [...v.querySelectorAll('.turn[data-id]')].find((e) => e.getBoundingClientRect().top > v.getBoundingClientRect().top);
      return el.dataset.id;
    });
    const before = await offset(page, at);
    await one(page, prose('k1'));
    await frames(page);
    g = await view(page);
    ok('a keyboard scroll up leaves following', g.bottom > 100 && near(await offset(page, at), before), JSON.stringify(g));
    await page.keyboard.press('End');
    await still(page, true); await frames(page);
    await one(page, prose('k2'));
    await frames(page);
    g = await view(page);
    ok('a keyboard scroll to the end resumes following', g.bottom <= 1, JSON.stringify(g));

    const cdp = await browser.newCDPSession(page);
    await cdp.send('Input.synthesizeScrollGesture', { x: 195, y: 300, yDistance: 500, gestureSourceType: 'touch', speed: 2000 });
    await still(page); await frames(page);
    await one(page, prose('touch1'));
    await frames(page);
    g = await view(page);
    ok('a touch scroll up leaves following', g.bottom > 100, JSON.stringify(g));
    await cdp.send('Input.synthesizeScrollGesture', { x: 195, y: 300, yDistance: -100000, gestureSourceType: 'touch', speed: 20000 });
    await still(page, true); await frames(page);
    await one(page, prose('touch2'));
    await frames(page);
    g = await view(page);
    ok('a touch scroll to the bottom resumes following', g.bottom <= 1, JSON.stringify(g));

    const bar = await page.evaluate(() => {
      const v = document.querySelector('.view.transcript.on'), r = v.getBoundingClientRect();
      return { x: r.right - (v.offsetWidth - v.clientWidth) / 2, y: r.bottom - 20, width: v.offsetWidth - v.clientWidth };
    });
    if (bar.width > 0) {
      await page.mouse.move(bar.x, bar.y);
      await page.mouse.down();
      await page.mouse.move(bar.x, bar.y - 200, { steps: 5 });
      await page.mouse.up();
      await still(page); await frames(page);
      await one(page, prose('bar1'));
      await frames(page);
      g = await view(page);
      ok('dragging the scrollbar up leaves following', g.bottom > 100, JSON.stringify(g));
      await page.mouse.move(bar.x, bar.y - 200);
      await page.mouse.down();
      await page.mouse.move(bar.x, bar.y + 400, { steps: 5 });
      await page.mouse.up();
      await still(page, true); await frames(page);
      await one(page, prose('bar2'));
      await frames(page);
      g = await view(page);
      ok('dragging the scrollbar to the bottom resumes following', g.bottom <= 1, JSON.stringify(g));
    } else ok('the transcript has a scrollbar to drag', false, 'overlay scrollbar');
    ok('input checks have no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }

  // ---- a new bound session starts at its newest turn
  {
    const { browser, page, errors } = await start(ids(0, 50));
    await wheel(page, -800);
    await send(page, 'turns', window_(history(ids(100, 150)), 's2'));
    await frames(page);
    const g = await view(page);
    ok('a new bound session starts following', g.bottom <= 1, JSON.stringify(g));
    ok('session change has no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  }
  } catch (err) {
    ok('scroll check completed', false, String(err && err.stack || err));
  }
  try { await done(); } catch (err) {}
  console.log(out.join('\n'));
  process.exit(out.some((line) => line.startsWith('FAIL')) ? 1 : 0);
})();
