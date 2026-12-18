// Large browser decoding and retained display, paired with the Rust
// large_harness_turns test for the real Feed/RepoSession/socket path.
const assert = require('node:assert/strict');
const { open, done, facts, agent, panes, turns, text } = require('./harness');
(async () => {
  try {
    const { browser, page, errors } = await open();
    await page.evaluate(d => window.__send('status', d), facts([agent('grok', 'master', null, null, true)]));
    await page.evaluate(d => window.__send('panes', d), panes(['grok']));
    const large = '🦀 "quote" \\\n'.repeat(100000);
    const first = text('large', 'person', large, `<p>${large}</p>`);
    await page.evaluate(d => window.__send('turns', d), turns('grok', [first]));
    await page.locator('#mode-transcript').click();
    await page.waitForFunction(n => document.querySelector('.turns').textContent.length >= n, large.length);
    assert((await page.locator('.turns').textContent()).includes(large));
    // An open socket is not proof of a current repo attachment.
    await page.evaluate(() => window.__sock.onopen());
    assert((await page.locator('#doing').textContent()).includes('reconnecting'));
    await page.evaluate(() => window.__send('connection', { connected: false }));
    assert((await page.locator('.turns').textContent()).includes(large));
    await page.evaluate(() => { window.__before = window.__sock; window.__send('connection', { connected: true }); });
    assert(!(await page.locator('#doing').textContent()).includes('reconnecting'));
    assert(await page.evaluate(() => window.__before === window.__sock));
    const second = text('large-two', 'agent', large, `<p>${large}</p>`);
    await page.evaluate(d => window.__send('turn', { agent: 'grok', session: 's1', generation: 1, turn: d }), second);
    assert.equal(await page.locator('.turn').count(), 2);
    assert.equal(errors.length, 0, errors.join('; '));
    console.log('PASS large browser frames, full display, stale/live connection notices, same-socket recovery');
    await browser.close();

    // A first visit: uncached assets put `pageshow` after the socket
    // opened, so the page closes it with the replay still in flight.
    // The stub plays the browser (nothing more is delivered on a socket
    // the page closed) and the tunnel (whose edge never reports it closed).
    const fresh = await open();
    await fresh.page.waitForFunction(() => document.querySelector('#doing').textContent.includes('waiting'));
    await fresh.page.evaluate(() => {
      const first = window.__sock;
      first.readyState = 1;
      first.close = () => { first.readyState = 2; first.onmessage = () => {}; };
      dispatchEvent(new Event('pageshow'));
    });
    await fresh.page.evaluate(d => window.__send('status', d), facts([agent('grok', 'master')]));
    assert.notEqual(await fresh.page.locator('#empty').textContent(), 'Waiting for this session…');
    assert.equal(fresh.errors.length, 0, fresh.errors.join('; '));
    console.log('PASS a page that closes its own socket hears its session without that socket closing');
    await fresh.browser.close();
  } finally { await done(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
