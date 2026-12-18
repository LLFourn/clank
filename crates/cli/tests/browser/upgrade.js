// What the page says, and lets a person do, when a newer clank is
// installed under the TUI it talks to.
const { open, done, facts, agent, panes } = require('./harness');
const out = [];
const ok = (name, cond, detail = '') => out.push(`${cond ? 'PASS' : 'FAIL'}  ${name}${detail ? '  — ' + detail : ''}`);

const BADGE = 'newer clank installed · restart to upgrade';
const intersects = (a, b) => a && b && a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;

(async () => {
  try {
    const { browser, page, errors } = await open();
    const frame = (upgrade) => {
      const f = facts([{ ...agent('claude', 'master', null, null, true), session: 's1', tool: 'claude' }]);
      if (upgrade === undefined) delete f.upgrade; else f.upgrade = upgrade;
      return f;
    };
    const status = (upgrade) => page.evaluate((d) => window.__send('status', d), frame(upgrade));
    const said = () => page.evaluate(() => window.__frames.filter(([u]) => u === '/say').length);
    const strip = async () => (await page.isVisible('#strip')) ? (await page.textContent('#strip')) : '';
    await status({ reach: 'everything' });
    await page.evaluate((d) => window.__send('panes', d), panes(['claude']));

    // ---- current: nothing to say, everything usable
    ok('current: no notice', await strip() === '', await strip());
    ok('current: attach works', await page.isEnabled('#attach'));

    // ---- kept up for the remote: chat works, the rest waits for a restart
    await status({ reach: 'input_only', badge: BADGE });
    const kept = await strip();
    ok('input only: the TUI bar\'s words', kept.includes(BADGE), kept);
    ok('input only: chat still works', kept.includes('Chat and Stop still reach the agents'), kept);
    ok('input only: the rest needs a restart', /the queue, the stash, the team, block answers, attachments, reopening a pane\) is refused until the TUI is restarted/.test(kept), kept);
    ok('input only: what a restart costs', kept.includes('a quick tunnel comes back at a new address'), kept);
    ok('input only: stop is offered', await page.isVisible('#stop'));
    ok('input only: attach is not offered', await page.isDisabled('#attach'));
    await page.fill('#text', 'carry on');
    ok('input only: send is enabled', await page.isEnabled('#send'));
    const before = await said();
    await page.click('#send');
    await page.waitForTimeout(50);
    ok('input only: a message goes', await said() === before + 1);
    const box = await page.locator('#strip').boundingBox();
    ok('input only: the notice stays off the composer at 390px',
       !intersects(box, await page.locator('#text').boundingBox()) && !intersects(box, await page.locator('#send').boundingBox()));

    // ---- stale with nothing keeping it up: no composer that pretends
    await status({ reach: 'nothing', badge: BADGE });
    const refusing = await strip();
    ok('nothing: the TUI bar\'s words', refusing.includes(BADGE), refusing);
    ok('nothing: says chat is refused too', refusing.includes('takes nothing from this page, not even Chat or Stop'), refusing);
    ok('nothing: what a restart costs', refusing.includes('a quick tunnel comes back at a new address'), refusing);
    await page.fill('#text', 'are you there');
    ok('nothing: send is disabled', await page.isDisabled('#send'));
    ok('nothing: stop is not offered', await page.isHidden('#stop'));
    const held = await said();
    await page.press('#text', 'Enter');
    await page.evaluate(() => document.querySelector('#say').requestSubmit());
    await page.waitForTimeout(50);
    ok('nothing: a keyboard submit sends nothing', await said() === held);
    ok('nothing: the draft stays', await page.inputValue('#text') === 'are you there');

    // ---- a frame that does not say: never claim input works
    await status(undefined);
    const unknown = await strip();
    ok('unreported: says it cannot tell', unknown.includes('did not say whether a newer build has replaced it'), unknown);
    ok('unreported: warns sends may be refused', unknown.includes('refused until the TUI is restarted'), unknown);

    // ---- and back on the installed build, the notice goes
    await status({ reach: 'everything' });
    ok('current again: no notice', await strip() === '', await strip());
    ok('current again: send is enabled', await page.isEnabled('#send'));
    ok('current again: attach works', await page.isEnabled('#attach'));

    ok('no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  } catch (err) {
    out.push(`FAIL  the check crashed  — ${err.stack || err}`);
  }
  await done();
  console.log(out.join('\n'));
  const failed = out.filter((l) => l.startsWith('FAIL')).length;
  console.log(`\n${out.length - failed} passed, ${failed} failed`);
  process.exit(failed ? 1 : 0);
})();
