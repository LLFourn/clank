// Block answers, queue and stash actions, and pane reopening each tell
// clank's refusal apart from an answer that proves nothing, through the
// page's real handlers.
const { open, done, facts, agent, panes } = require('./harness');
const out = [];
const ok = (name, cond, detail = '') => out.push(`${cond ? 'PASS' : 'FAIL'}  ${name}${detail ? '  — ' + detail : ''}`);

const EDGE_502 = `<!DOCTYPE html><html lang="en-US"><head><title>example.com | 502: Bad gateway</title></head>
<body><div id="cf-wrapper"><h1><span>Bad gateway</span> <span>Error code 502</span></h1>
<p>Visit <a href="https://www.cloudflare.com/5xx-error-landing">cloudflare.com</a></p></div></body></html>`;

// `window.__mode` picks how the action under test is answered; every
// other request (previews, opens, the library) succeeds.
const STUB = (edge) => {
  window.__edge = edge;
  window.__mode = 'refuse';
  window.fetch = async (url, opts) => {
    const ask = opts?.body ? JSON.parse(opts.body) : {};
    window.__frames.push([url, opts?.body]);
    const json = (body, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
    if (url === '/agents/candidates') return json([]);
    if (url === '/queue' && ask.do === 'preview') return json({ html: '<p>Preview</p>' });
    if (url === '/stash' && ask.do === 'open') return json({ stem: ask.stem, revision: 'r1', body: '# foo\n', commits: 1, waiting_for: null });
    switch (window.__mode) {
      case 'edge': return new Response(window.__edge, { status: 502, headers: { 'content-type': 'text/html; charset=UTF-8' } });
      case 'refuse': return window.__refuse(window.__why);
      case 'unknown': return json({ code: 'outcome_unknown', why: window.__why }, 500);
      case 'reject': throw new TypeError('Load failed');
      case 'lost': return new Response('{"message": "pane re', { status: 200, headers: { 'content-type': 'application/json' } });
    }
  };
};
const attempts = (page, url, what) => page.evaluate(([u, w]) => window.__frames
  .filter(([f, b]) => f === u && (!w || JSON.parse(b).do === w)).length, [url, what]);
const settle = (page, sel) => page.waitForFunction((s) => document.querySelector(s)?.textContent, sel, { timeout: 3000 }).catch(() => {});
const UNKNOWN = {
  edge: 'the connection answered 502 Bad Gateway',
  reject: 'no response arrived',
  lost: 'the connection answered 200, then its body was lost',
};
const judge = (label, said, mode, check, why) => {
  ok(`${label}: no markup`, !/[<>]|DOCTYPE|cf-wrapper/i.test(said), said);
  if (mode === 'refuse') ok(`${label}: clank's refusal is its why`, said === why, said);
  else if (mode === 'unknown') ok(`${label}: clank's unknown is its why`, said === `Outcome unknown: ${why} — check ${check} before retrying`, said);
  else ok(`${label}: an honest unknown`, said === `Outcome unknown: ${UNKNOWN[mode]} — check ${check} before retrying`, said);
};

(async () => {
  try {
    // ---- a block answer
    {
      const { browser, page, errors } = await open();
      await page.evaluate(STUB, EDGE_502);
      const frame = facts([agent('claude', 'reviewer')], {
        ledger: { plan: 'foo', gate: 'unreviewed', dirty: null, queue: [], stash: 0,
          blocks: [{ agent: 'claude', name: 'which-option', question: 'Which option?' }], rows: [] },
      });
      await page.evaluate((d) => window.__send('status', d), frame);
      for (const mode of ['edge', 'refuse', 'unknown', 'reject']) {
        await page.evaluate(([m, w]) => { window.__mode = m; window.__why = w; }, [mode, 'the question changed']);
        await page.evaluate(() => { document.querySelector('#strip .block-error').textContent = ''; });
        const before = await attempts(page, '/blocks/answer');
        await page.fill('#strip textarea', 'Use the first option.');
        await page.click('#strip button[type=submit]');
        await settle(page, '#strip .block-error');
        await page.waitForTimeout(100);
        const label = `block answer, ${mode}`;
        judge(label, await page.textContent('#strip .block-error'), mode, 'the block list', 'the question changed');
        ok(`${label}: the answer and the block stay`, await page.inputValue('#strip textarea') === 'Use the first option.'
           && await page.locator('#strip form.block').count() === 1);
        ok(`${label}: exactly one request`, await attempts(page, '/blocks/answer') === before + 1);
        ok(`${label}: it can be answered again by hand`, await page.isEnabled('#strip button[type=submit]'));
      }
      ok('block answer: no script errors', errors.length === 0, errors.join('; '));
      await browser.close();
    }

    // ---- a new queued plan
    {
      const { browser, page, errors } = await open();
      await page.evaluate(STUB, EDGE_502);
      await page.evaluate((d) => window.__send('status', d), facts([], { ledger: {
        plan: 'foo', gate: 'unreviewed', dirty: null, queue: [], stash: 0, blocks: [], rows: [] } }));
      await page.click('#mode-timeline');
      await page.click('#queue-new');
      await page.fill('#queue-name', 'later');
      await page.fill('#queue-priority', '500');
      await page.fill('#queue-body', '# later\nFirst draft\n');
      for (const mode of ['edge', 'refuse', 'reject', 'lost']) {
        await page.evaluate(([m, w]) => { window.__mode = m; window.__why = w; }, [mode, 'a draft of that name is already queued']);
        const before = await attempts(page, '/queue', 'add');
        await page.click('#queue-edit-form button[type=submit]');
        await settle(page, '#qwhy');
        await page.waitForTimeout(100);
        const label = `queue add, ${mode}`;
        judge(label, await page.textContent('#qwhy'), mode, 'the queue', 'a draft of that name is already queued');
        ok(`${label}: the editor keeps the plan`, await page.isVisible('#queue-editor')
           && await page.inputValue('#queue-name') === 'later' && await page.inputValue('#queue-body') === '# later\nFirst draft\n');
        ok(`${label}: exactly one request`, await attempts(page, '/queue', 'add') === before + 1);
      }
      ok('queue add: no script errors', errors.length === 0, errors.join('; '));
      await browser.close();
    }

    // ---- a stash restore
    {
      const { browser, page, errors } = await open();
      await page.route('**/html/stash/**', (route) => route.fulfill({ status: 200, contentType: 'text/html', body: '<main><h1>Stashed</h1></main>' }));
      await page.evaluate(STUB, EDGE_502);
      await page.evaluate((d) => window.__send('status', d), facts([], { ledger: {
        plan: null, gate: null, dirty: null, queue: [], stash: 1, blocks: [], rows: [],
        stash_entries: [{ stem: 'foo', commits: 1, waiting_for: null, ready: true, page: 'stash/foo.html' }] } }));
      await page.click('#mode-timeline');
      await page.click('#stash-list .item[data-stem="foo"] a.name');
      for (const mode of ['edge', 'refuse', 'reject']) {
        await page.evaluate(([m, w]) => { window.__mode = m; window.__why = w; }, [mode, 'stashed plan changed since it was opened']);
        await page.waitForFunction(() => !document.querySelector('#stash-restore').disabled);
        const before = await attempts(page, '/stash', 'restore');
        await page.click('#stash-restore');
        await page.click('#stash-restore');
        await page.waitForFunction(() => !document.querySelector('#stash-why').textContent.includes('confirm'), null, { timeout: 3000 }).catch(() => {});
        await page.waitForTimeout(100);
        const label = `stash restore, ${mode}`;
        judge(label, await page.textContent('#stash-why'), mode, 'the stash list', 'stashed plan changed since it was opened');
        ok(`${label}: the page stays, not a result`, await page.isVisible('#plan-frame') && await page.isHidden('#stash-result'));
        ok(`${label}: Restore waits for a fresh open`, await page.isDisabled('#stash-restore') && await page.isEnabled('#stash-refresh'));
        ok(`${label}: exactly one request`, await attempts(page, '/stash', 'restore') === before + 1);
        await page.click('#stash-refresh');
      }
      ok('stash restore: no script errors', errors.length === 0, errors.join('; '));
      await browser.close();
    }

    // ---- reopening a pane
    {
      const { browser, page, errors } = await open();
      await page.evaluate(STUB, EDGE_502);
      await page.evaluate((d) => window.__send('status', d), facts([
        { ...agent('codex', 'master'), tool: 'codex', session: 's' },
        { ...agent('grok', 'commit'), tool: 'grok', session: null },
      ]));
      await page.evaluate((d) => window.__send('panes', d), panes(['codex']));
      await page.click('#who');
      await page.click('.picker .opt[data-key="pin:grok"]');
      await page.click('#mode-settings');
      for (const mode of ['edge', 'refuse', 'unknown', 'reject', 'lost']) {
        await page.evaluate(([m, w]) => { window.__mode = m; window.__why = w; }, [mode, 'zellij refused to create a pane']);
        const before = await attempts(page, '/agents/reopen');
        await page.click('#settings-rows .member[data-label="grok"] button[data-do="reopen"]');
        await settle(page, '#settings-why');
        await page.waitForTimeout(100);
        const label = `reopen, ${mode}`;
        judge(label, await page.textContent('#settings-why'), mode, "grok's row", 'zellij refused to create a pane');
        ok(`${label}: reopen is still offered`, await page.locator('#settings-rows .member[data-label="grok"] button[data-do="reopen"]').count() === 1);
        ok(`${label}: exactly one request`, await attempts(page, '/agents/reopen') === before + 1);
      }
      ok('reopen: no script errors', errors.length === 0, errors.join('; '));
      await browser.close();
    }
  } catch (e) {
    out.push(`FAIL  crashed: ${e.stack || e}`);
  }
  try { await done(); } catch (err) {}
  console.log(out.join('\n'));
  process.exit(out.some((l) => l.startsWith('FAIL')) ? 1 : 0);
})();
