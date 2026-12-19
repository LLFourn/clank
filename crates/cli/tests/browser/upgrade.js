// What the page says, and lets a person do, when a newer clank is
// installed under the TUI it talks to.
const { open, done, facts, agent, panes } = require('./harness');
const out = [];
const ok = (name, cond, detail = '') => out.push(`${cond ? 'PASS' : 'FAIL'}  ${name}${detail ? '  — ' + detail : ''}`);

const BADGE = 'newer clank installed · restart to upgrade';
const intersects = (a, b) => a && b && a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;

const statusOf = (page, upgrade, blocks = []) => {
  const f = facts([{ ...agent('claude', 'master', null, null, true), session: 's1', tool: 'claude' }]);
  if (upgrade === undefined) delete f.upgrade; else f.upgrade = upgrade;
  f.facts.ledger.blocks = blocks;
  return page.evaluate((d) => window.__send('status', d), f);
};
const noticeUp = (page) => page.isVisible('#upgrade');
const stripUp = (page) => page.isVisible('#strip');

// The notice is news, not work: it can be put away, and only its reach
// or its going away brings it back.
async function dismissal() {
  const { browser, page, errors } = await open();
  await statusOf(page, { reach: 'input_only', badge: BADGE });
  await page.evaluate((d) => window.__send('panes', d), panes(['claude']));
  ok('dismiss: the notice shows', await noticeUp(page) && await stripUp(page));
  const button = page.getByRole('button', { name: 'Dismiss the upgrade notice' });
  ok('dismiss: the × is a labelled button', await button.count() === 1 && await button.textContent() === '×');
  await button.focus();
  await page.keyboard.press('Enter');
  ok('dismiss: the keyboard dismisses it', !await noticeUp(page));
  ok('dismiss: the strip hides when the notice was all of it', !await stripUp(page));

  ok('dismiss: attach still refused', await page.isDisabled('#attach'));

  await page.reload();
  await page.waitForFunction(() => !!window.__sock, null, { timeout: 5000 });
  await statusOf(page, { reach: 'input_only', badge: BADGE });
  ok('dismiss: a reload keeps it hidden', !await noticeUp(page) && !await stripUp(page));

  await statusOf(page, { reach: 'nothing', badge: BADGE });
  ok('dismiss: a different reach shows it again', await noticeUp(page)
     && (await page.textContent('#upgrade')).includes('not even Chat or Stop'));
  await page.evaluate((d) => window.__send('panes', d), panes(['claude']));
  await page.click('#upgrade-dismiss');
  ok('dismiss: dismissed at nothing', !await noticeUp(page));
  await page.fill('#text', 'are you there');
  ok('dismiss: send still refused', await page.isDisabled('#send'));
  ok('dismiss: stop still withdrawn', await page.isHidden('#stop'));
  const held = await page.evaluate(() => window.__frames.filter(([u]) => u === '/say').length);
  await page.press('#text', 'Enter');
  await page.evaluate(() => document.querySelector('#say').requestSubmit());
  await page.waitForTimeout(50);
  ok('dismiss: a keyboard submit still sends nothing',
     await page.evaluate(() => window.__frames.filter(([u]) => u === '/say').length) === held);

  await statusOf(page, { reach: 'everything' });
  ok('dismiss: gone while current', !await noticeUp(page));
  await statusOf(page, { reach: 'nothing', badge: BADGE });
  ok('dismiss: the notice coming back shows it again', await noticeUp(page));

  const blocks = [{ agent: 'claude', name: 'typed', question: 'Typed?' }, { agent: 'claude', name: 'flying', question: 'Flying?' }];
  await statusOf(page, { reach: 'input_only', badge: BADGE }, blocks);
  await page.evaluate(() => {
    const real = window.fetch;
    window.fetch = (url, opts) => String(url).includes('/blocks/answer')
      ? new Promise((resolve) => { window.__land = () => resolve(real(url, opts)); })
      : real(url, opts);
  });
  const typed = page.locator('#strip form.block[data-name="typed"] textarea');
  const flying = page.locator('#strip form.block[data-name="flying"]');
  await typed.fill('half an answer');
  await flying.locator('textarea').fill('on its way');
  await flying.locator('button').click();
  await page.waitForFunction(() => typeof window.__land === 'function');
  await page.evaluate(() => { for (const f of document.querySelectorAll('#strip form.block')) f.__drawn = true; });
  await page.click('#upgrade-dismiss');
  ok('dismiss with blocks: the notice hides', !await noticeUp(page));
  ok('dismiss with blocks: the strip stays for the blocks', await stripUp(page));
  ok('dismiss with blocks: the forms are the same forms',
     await page.evaluate(() => [...document.querySelectorAll('#strip form.block')].every((f) => f.__drawn)));
  ok('dismiss with blocks: a typed answer stays', await typed.inputValue() === 'half an answer');
  ok('dismiss with blocks: an answer in flight stays in flight',
     await flying.locator('button').isDisabled() && await flying.locator('textarea').inputValue() === 'on its way');
  await page.evaluate(() => window.__land());
  await page.waitForFunction(() => !document.querySelector('#strip form.block[data-name="flying"]'));
  const left = await page.locator('#strip form.block').count(), still = await typed.inputValue();
  ok('dismiss with blocks: the answer in flight lands', left === 1, `${left} forms, typed: ${JSON.stringify(still)}`);

  ok('dismiss: no script errors', errors.length === 0, errors.join('; '));
  await browser.close();
}

async function dismissalWithoutStorage() {
  const { browser, page, errors } = await open(true);
  await statusOf(page, { reach: 'input_only', badge: BADGE });
  ok('no storage: the notice shows', await noticeUp(page));
  await page.click('#upgrade-dismiss');
  ok('no storage: × still hides it', !await noticeUp(page));
  await statusOf(page, { reach: 'input_only', badge: BADGE });
  ok('no storage: it stays hidden for the page\'s life', !await noticeUp(page) && !await stripUp(page));
  ok('no storage: no script errors', errors.length === 0, errors.join('; '));
  await browser.close();
}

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

    await dismissal();
    await dismissalWithoutStorage();
  } catch (err) {
    out.push(`FAIL  the check crashed  — ${err.stack || err}`);
  }
  await done();
  console.log(out.join('\n'));
  const failed = out.filter((l) => l.startsWith('FAIL')).length;
  console.log(`\n${out.length - failed} passed, ${failed} failed`);
  process.exit(failed ? 1 : 0);
})();
