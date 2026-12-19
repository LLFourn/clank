// A block's form belongs to its ask: whatever else the block list does,
// a form still pending keeps its node, draft, focus and in-flight answer.
const { open, done, facts, agent } = require('./harness');
const out = [];
const ok = (name, cond, detail = '') => out.push(`${cond ? 'PASS' : 'FAIL'}  ${name}${detail ? '  — ' + detail : ''}`);

const ask = (name, question, occurrence) => ({ agent: 'claude', name, question, ...(occurrence ? { occurrence } : {}) });
const status = (page, blocks, correction = null) => {
  const f = facts([agent('claude', 'master')], { correction });
  f.facts.ledger.blocks = blocks;
  return page.evaluate((d) => window.__send('status', d), f);
};
// Answers to the asks named in `hold` wait for `window.__land[key]()`;
// the rest succeed at once.
const answering = (page, hold) => page.evaluate((hold) => {
  window.__land = {};
  window.fetch = (url, opts) => {
    window.__frames.push([url, opts && opts.body]);
    const sent = JSON.parse(opts.body);
    const key = `${sent.name}/${sent.occurrence ?? ''}`;
    if (!hold.includes(key)) return Promise.resolve({ ok: true, status: 204 });
    return new Promise((resolve) => { window.__land[key] = () => resolve({ ok: true, status: 204 }); });
  };
}, hold);
const form = (name) => `#strip form.block[data-name="${name}"]`;
const mark = (page, name) => page.evaluate((s) => { document.querySelector(s).__mark = true; }, form(name));
const marked = (page, name) => page.evaluate((s) => document.querySelector(s)?.__mark === true, form(name));
const focusedIn = (page, name) => page.evaluate((s) => document.activeElement === document.querySelector(s + ' textarea'), form(name));
const submit = (page, name) => page.evaluate((s) => document.querySelector(s).requestSubmit(), form(name));
const gone = (page, name) => page.waitForFunction((s) => !document.querySelector(s), form(name));
const settled = (page) => page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));

async function anAnswerKeepsTheOthersDraft() {
  const { browser, page, errors } = await open();
  await answering(page, []);
  await status(page, [ask('a', 'A?'), ask('b', 'B?')]);
  await page.fill(`${form('a')} textarea`, 'yes');
  await page.fill(`${form('b')} textarea`, 'half an answer');
  await mark(page, 'b');
  await submit(page, 'a');
  await gone(page, 'a');
  ok('answer: the other form is the same node', await marked(page, 'b'));
  ok('answer: its draft stays', await page.inputValue(`${form('b')} textarea`) === 'half an answer');
  ok('answer: its focus stays', await focusedIn(page, 'b'));
  ok('answer: no script errors', errors.length === 0, errors.join('; '));
  await browser.close();
}

async function anAnswerLandsBesideOneInFlight() {
  const { browser, page, errors } = await open();
  await answering(page, ['b/']);
  await status(page, [ask('a', 'A?'), ask('b', 'B?')]);
  await page.fill(`${form('b')} textarea`, 'on its way');
  await submit(page, 'b');
  await page.waitForFunction(() => typeof window.__land['b/'] === 'function');
  await mark(page, 'b');
  await page.fill(`${form('a')} textarea`, 'yes');
  await submit(page, 'a');
  await gone(page, 'a');
  ok('in flight: the form in flight is the same node', await marked(page, 'b'));
  ok('in flight: it is still in flight',
     await page.isDisabled(`${form('b')} button`)
     && await page.inputValue(`${form('b')} textarea`) === 'on its way');
  await page.evaluate(() => window.__land['b/']());
  await gone(page, 'b');
  ok('in flight: its answer lands and clears it', await page.isHidden('#strip'));
  ok('in flight: no script errors', errors.length === 0, errors.join('; '));
  await browser.close();
}

async function aReaskOutlivesTheOldAnswer() {
  const { browser, page, errors } = await open();
  await answering(page, ['x/one']);
  await status(page, [ask('x', 'X?', 'one'), ask('y', 'Y?')]);
  await page.fill(`${form('x')} textarea`, 'the first');
  await submit(page, 'x');
  await page.waitForFunction(() => typeof window.__land['x/one'] === 'function');
  await mark(page, 'x');
  await status(page, [ask('x', 'X again?', 'two'), ask('y', 'Y?')]);
  const fresh = form('x');
  ok('re-ask: a fresh form for the new ask',
     !await marked(page, 'x') && await page.getAttribute(fresh, 'data-occurrence') === 'two',
     await page.getAttribute(fresh, 'data-occurrence'));
  ok('re-ask: with fresh state',
     await page.inputValue(`${fresh} textarea`) === '' && await page.isEnabled(`${fresh} button`)
     && await page.textContent(`${fresh} .block-question`) === 'X again?');
  await page.fill(`${fresh} textarea`, 'the second');
  await mark(page, 'x');
  await page.evaluate(() => window.__land['x/one']());
  await settled(page);
  ok('re-ask: the old answer landing leaves it in place',
     await marked(page, 'x') && await page.getAttribute(fresh, 'data-occurrence') === 'two'
     && await page.locator('#strip form.block').count() === 2);
  ok('re-ask: and leaves it untouched',
     await page.locator(fresh).count() === 1 && await page.inputValue(`${fresh} textarea`) === 'the second' && await focusedIn(page, 'x')
     && await page.isEnabled(`${fresh} button`) && await page.textContent(`${fresh} .block-error`) === '');
  ok('re-ask: no script errors', errors.length === 0, errors.join('; '));
  await browser.close();
}

async function aStatusKeepsTheSurvivors() {
  const { browser, page, errors } = await open();
  await answering(page, ['c/']);
  await status(page, [ask('a', 'A?'), ask('b', 'B?'), ask('c', 'C?')]);
  await page.fill(`${form('c')} textarea`, 'on its way');
  await submit(page, 'c');
  await page.waitForFunction(() => typeof window.__land['c/'] === 'function');
  await page.fill(`${form('b')} textarea`, 'half an answer');
  await mark(page, 'b');
  await mark(page, 'c');
  await status(page, [ask('b', 'B?'), ask('c', 'C, put differently?'), ask('d', 'D?')], 'The gate is stuck.');
  const names = await page.evaluate(() => [...document.querySelectorAll('#strip form.block')].map((f) => f.dataset.name).join(','));
  ok('status: the list follows the frame', names === 'b,c,d', names);
  ok('status: a typed form is the same node with its draft and focus',
     await marked(page, 'b') && await page.inputValue(`${form('b')} textarea`) === 'half an answer'
     && await focusedIn(page, 'b'));
  ok('status: a form in flight is the same node, still in flight',
     await marked(page, 'c') && await page.isDisabled(`${form('c')} button`)
     && await page.inputValue(`${form('c')} textarea`) === 'on its way');
  ok('status: its question follows the frame', await page.textContent(`${form('c')} .block-question`) === 'C, put differently?');
  const said = await page.textContent('#strip .correction');
  ok('status: the correction shows', said.includes('The gate is stuck.') && said.includes("claude's to repair."), said);

  await status(page, [ask('b', 'B, again?'), ask('c', 'C, put differently?'), ask('d', 'D?')], 'The gate is still stuck.');
  ok('status: a new correction replaces the old', (await page.textContent('#strip .correction')).includes('The gate is still stuck.')
     && await page.locator('#strip .correction').count() === 1);
  ok('status: a changed question keeps the form',
     await marked(page, 'b') && await page.textContent(`${form('b')} .block-question`) === 'B, again?'
     && await page.inputValue(`${form('b')} textarea`) === 'half an answer' && await focusedIn(page, 'b'));
  await page.evaluate(() => window.__land['c/']());
  await gone(page, 'c');
  ok('status: the answer in flight lands beside them',
     await marked(page, 'b') && await focusedIn(page, 'b') && await page.locator('#strip form.block').count() === 2);
  await status(page, [ask('b', 'B, again?'), ask('d', 'D?')]);
  ok('status: a cleared correction goes', await page.locator('#strip .correction').count() === 0);
  ok('status: no script errors', errors.length === 0, errors.join('; '));
  await browser.close();
}

(async () => {
  try {
    await anAnswerKeepsTheOthersDraft();
    await anAnswerLandsBesideOneInFlight();
    await aReaskOutlivesTheOldAnswer();
    await aStatusKeepsTheSurvivors();
  } catch (e) {
    out.push(`FAIL  crashed — ${e.message.split('\n')[0]}`);
  }
  await done();
  console.log(out.join('\n'));
  process.exit(out.some((l) => l.startsWith('FAIL')) ? 1 : 0);
})();
