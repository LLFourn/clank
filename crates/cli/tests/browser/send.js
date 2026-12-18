// Whether a failed /say was clank's refusal or an answer from something
// between the browser and clank, and that either stays readable on a phone.
const { open, done, facts, agent, panes, text, turns } = require('./harness');
const out = [];
const ok = (name, cond, detail = '') => out.push(`${cond ? 'PASS' : 'FAIL'}  ${name}${detail ? '  — ' + detail : ''}`);

// What a Cloudflare tunnel sends when it cannot reach the origin.
const EDGE_502 = `<!DOCTYPE html>
<!--[if lt IE 7]> <html class="no-js ie6 oldie" lang="en-US"> <![endif]-->
<html lang="en-US"><head><title>example.com | 502: Bad gateway</title>
<meta charset="UTF-8" /><style>body{margin:0}</style></head>
<body><div id="cf-wrapper"><h1><span>Bad gateway</span> <span>Error code 502</span></h1>
<p>Visit <a href="https://www.cloudflare.com/5xx-error-landing">cloudflare.com</a> for more information.</p>
${'<div class="cf-section">The web server reported a bad gateway error.</div>'.repeat(40)}
</div></body></html>`;

const intersects = (a, b) => a && b && a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;

(async () => {
  try {
    const { browser, page, errors } = await open();
    const said = () => page.evaluate(() => window.__frames.filter(([u]) => u === '/say').length);
    // Each reply is built in the page: a real Response carries real headers.
    const reply = (make) => page.evaluate((src) => {
      window.__make = new Function(`return (${src})`)();
      window.__hold = null;
      window.fetch = (url, opts) => {
        window.__frames.push([url, opts && opts.body]);
        if (url !== '/say') return Promise.resolve(new Response(null, { status: 204 }));
        return new Promise((resolve) => { window.__hold = () => resolve(window.__make()); });
      };
    }, make.toString());
    const settle = async () => { await page.evaluate(() => window.__hold()); await page.waitForTimeout(40); };
    const send = async (words) => { await page.fill('#text', words); await page.click('#send'); await page.waitForTimeout(20); };
    const dismissAll = async () => {
      while (await page.locator('.turn.outgoing .dismiss:visible').count()) await page.locator('.turn.outgoing .dismiss:visible').first().click();
    };

    await page.evaluate((d) => window.__send('status', d), facts([{ ...agent('grok', 'master', null, null, true), session: 's1', tool: 'grok' }]));
    await page.evaluate((d) => window.__send('panes', d), panes(['grok']));
    await page.evaluate((d) => window.__send('turns', d), turns('grok', [
      text('a', 'person', 'earlier question', 'earlier question'),
      text('b', 'agent', 'earlier answer '.repeat(30), 'earlier answer '.repeat(30)),
    ]));

    // ---- a proxy's HTML 502 is an unknown outcome, never "Not sent"
    await page.evaluate((html) => { window.__edge = html; }, EDGE_502);
    await reply(() => new Response(window.__edge, { status: 502, headers: { 'content-type': 'text/html; charset=UTF-8' } }));
    const before = await said();
    await send('run the migration');
    await page.fill('#text', 'typed while it was pending');
    await settle();
    const status = await page.textContent('#sent');
    ok('an HTML 502 reads as delivery unknown', status.startsWith('Delivery unknown'), status);
    ok('which names only its status', status.includes('the connection answered 502 Bad Gateway')
       && !/cloudflare|tunnel/i.test(status), status);
    ok('and carries no markup', !/[<>]|DOCTYPE|cf-wrapper/i.test(status), status);
    ok('the outbox entry is uncertain, not failed',
       await page.locator('.turn.outgoing.uncertain').count() === 1 && await page.locator('.turn.outgoing.failed').count() === 0);
    const row = await page.textContent('.turn.outgoing.uncertain .delivery');
    ok('the row says the same, without markup', row.includes('502 Bad Gateway') && !/[<>]/.test(row), row);
    ok('the row offers no retry', await page.isHidden('.turn.outgoing.uncertain .retry'));
    ok('nothing is given back to the draft, and what was typed meanwhile stays',
       await page.inputValue('#text') === 'typed while it was pending', await page.inputValue('#text'));
    await page.waitForTimeout(100);
    ok('nothing is sent again', await said() === before + 1);
    await dismissAll();
    await page.fill('#text', '');

    // ---- only application/json with a string `why` is clank's refusal
    const unknowns = [
      ['malformed JSON', () => new Response('{"why": "half', { status: 409, headers: { 'content-type': 'application/json' } })],
      ['JSON without why', () => new Response('{"error":"nope"}', { status: 409, headers: { 'content-type': 'application/json' } })],
      ['a non-string why', () => new Response('{"why":5}', { status: 409, headers: { 'content-type': 'application/json' } })],
      ['an empty why', () => new Response('{"why":"  "}', { status: 409, headers: { 'content-type': 'application/json' } })],
      ['an unrecognised code', () => new Response('{"why":"x","code":"other"}', { status: 409, headers: { 'content-type': 'application/json' } })],
      ['a why that is not served as JSON', () => new Response('{"why":"pane is gone"}', { status: 409, headers: { 'content-type': 'text/plain' } })],
      ['an empty 502', () => new Response('', { status: 502 })],
      ['a body that cannot be read', () => ({ ok: false, status: 502, statusText: '', headers: new Headers(), text: async () => { throw new TypeError('reset'); } })],
    ];
    for (const [name, make] of unknowns) {
      await reply(make);
      await send(`about ${name}`);
      await settle();
      const s = await page.textContent('#sent');
      ok(`${name} is delivery unknown`, s.startsWith('Delivery unknown')
         && await page.locator('.turn.outgoing.uncertain').count() === 1
         && await page.locator('.turn.outgoing.failed').count() === 0
         && await page.inputValue('#text') === '', s);
      await dismissAll();
    }
    await reply(() => new Response('{"code":"outcome_unknown","why":"outcome unknown after dispatch; check the agent before retrying"}', { status: 500, headers: { 'content-type': 'application/json' } }));
    await send('clank lost track');
    await settle();
    ok('clank\'s outcome_unknown says clank\'s reason',
       (await page.textContent('#sent')).includes('outcome unknown after dispatch')
       && !(await page.textContent('#sent')).includes('the connection answered')
       && await page.locator('.turn.outgoing.uncertain').count() === 1, await page.textContent('#sent'));
    await dismissAll();

    // ---- clank's own JSON refusal is "Not sent", and gives the words back
    await reply(() => window.__refuse('the pane is gone'));
    await send('please run the tests');
    await page.fill('#text', 'and then');
    await settle();
    ok('a clank refusal says Not sent with its why', await page.textContent('#sent') === 'Not sent: the pane is gone',
       await page.textContent('#sent'));
    ok('and gives the words back ahead of what was typed since',
       await page.inputValue('#text') === 'please run the tests and then', await page.inputValue('#text'));
    ok('its row is failed and offers a retry',
       await page.locator('.turn.outgoing.failed').count() === 1 && await page.isVisible('.turn.outgoing.failed .retry'));
    await dismissAll();
    await page.fill('#text', '');

    // ---- the transcript's proof outranks an error that arrives after it
    await reply(() => new Response(window.__edge, { status: 502, headers: { 'content-type': 'text/html' } }));
    await send('already delivered');
    await page.evaluate((d) => window.__send('turn', d), { agent: 'grok', session: 's1', generation: 1, turn: text('c', 'person', 'already delivered', 'already delivered') });
    await settle();
    ok('a late 502 after transcript proof stays delivered',
       await page.locator('.turn.outgoing').count() === 0
       && await page.textContent('#sent') === 'Recorded in Chat history'
       && await page.inputValue('#text') === '', await page.textContent('#sent'));

    // ---- a long reason beside a long draft, at phone width
    const geometry = async (label) => page.evaluate(() => {
      const box = (el) => { if (!el) return null; const r = el.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height }; };
      const sent = document.getElementById('sent');
      const view = document.querySelector('.view.transcript.on');
      const row = document.querySelector('.turn.outgoing.failed, .turn.outgoing.uncertain');
      const delivery = row?.querySelector('.delivery');
      delivery?.scrollIntoView({ block: 'nearest' });
      return {
        sent: box(sent), text: box(document.getElementById('text')), view: box(view),
        send: box(document.getElementById('send')),
        stop: document.getElementById('stop').hidden ? null : box(document.getElementById('stop')),
        sentFont: parseFloat(getComputedStyle(sent).fontSize),
        deliveryFont: delivery ? parseFloat(getComputedStyle(delivery).fontSize) : 0,
        sentScrolls: (() => { if (sent.scrollHeight <= sent.clientHeight) return false; sent.scrollTop = 1e6; const moved = sent.scrollTop > 0; sent.scrollTop = 0; return moved; })(),
        deliveryScrolls: delivery ? (() => { if (delivery.scrollHeight <= delivery.clientHeight) return false; delivery.scrollTop = 1e6; const moved = delivery.scrollTop > 0; delivery.scrollTop = 0; return moved; })() : false,
        delivery: box(delivery),
        texts: [...view.querySelectorAll('.turn .text')].map(box).filter((b) => b.height > 0),
        sentLine: parseFloat(getComputedStyle(sent).lineHeight) || 1.2 * parseFloat(getComputedStyle(sent).fontSize),
        deliveryLine: delivery ? parseFloat(getComputedStyle(delivery).lineHeight) || 1.2 * parseFloat(getComputedStyle(delivery).fontSize) : 0,
        sentTitle: sent.title, sentText: sent.textContent,
        deliveryTitle: delivery?.title, deliveryText: delivery?.textContent,
        scroll: document.documentElement.scrollWidth, width: innerWidth,
      };
    });
    const contained = (g, label) => {
      ok(`${label}: #sent is at most two lines`, g.sent.height <= 2 * g.sentLine + 1, `${g.sent.height} vs line ${g.sentLine}`);
      ok(`${label}: #sent does not touch the input`, !intersects(g.sent, g.text), JSON.stringify([g.sent, g.text]));
      ok(`${label}: #sent does not touch the transcript`, !intersects(g.sent, g.view), JSON.stringify([g.sent, g.view]));
      ok(`${label}: the input stays visible`, g.text.height >= 20 && g.text.y >= 0 && g.text.y + g.text.height <= 780, JSON.stringify(g.text));
      ok(`${label}: the row's reason is at most two lines`, g.delivery.height <= 2 * g.deliveryLine + 1, `${g.delivery.height} vs line ${g.deliveryLine}`);
      ok(`${label}: the row's reason is inside the transcript`, g.delivery.y >= g.view.y && g.delivery.y + g.delivery.height <= g.view.y + g.view.height + 1, JSON.stringify([g.delivery, g.view]));
      ok(`${label}: the row's reason touches no transcript text`, !g.texts.some((t) => intersects(g.delivery, t)), JSON.stringify(g.delivery));
      ok(`${label}: the row's reason does not touch the input`, !intersects(g.delivery, g.text));
      ok(`${label}: the whole status is in its title`, g.sentTitle === g.sentText && g.sentText.length > 200);
      ok(`${label}: the whole reason is in the row's title`, g.deliveryTitle === g.deliveryText && g.deliveryText.length > 200);
      ok(`${label}: no sideways scroll`, g.scroll <= g.width, `${g.scroll} > ${g.width}`);
    };
    // Below this the conversation is no longer something you can read.
    const MIN_TRANSCRIPT = 120;
    const inView = (b) => b && b.y >= 0 && b.y + b.height <= 780 && b.x >= 0 && b.x + b.width <= 390;
    const opened = async (label, rowSel) => {
      await page.click('#sent');
      let g = await geometry();
      ok(`${label}, status opened: stays within its bound`, g.sent.height <= 6.5 * g.sentFont + 1, `${g.sent.height} vs ${6.5 * g.sentFont}`);
      ok(`${label}, status opened: scrolls to the rest`, g.sentScrolls);
      ok(`${label}, status opened: the transcript keeps ${MIN_TRANSCRIPT}px`, g.view.height >= MIN_TRANSCRIPT, `${g.view.height}`);
      ok(`${label}, status opened: touches neither transcript nor input`, !intersects(g.sent, g.view) && !intersects(g.sent, g.text), JSON.stringify([g.sent, g.view, g.text]));
      ok(`${label}, status opened: input and Send stay visible and clear of it`,
         g.text.height >= 20 && inView(g.text) && inView(g.send) && !intersects(g.sent, g.send)
         && (!g.stop || (inView(g.stop) && !intersects(g.sent, g.stop))), JSON.stringify([g.text, g.send, g.stop, g.sent]));
      ok(`${label}, status opened: no sideways scroll`, g.scroll <= g.width, `${g.scroll} > ${g.width}`);
      await page.click('#sent');
      await page.click(`${rowSel} .delivery`);
      g = await geometry();
      ok(`${label}, reason opened: stays within its bound`, g.delivery.height <= 6.5 * g.deliveryFont + 1, `${g.delivery.height} vs ${6.5 * g.deliveryFont}`);
      ok(`${label}, reason opened: scrolls to the rest`, g.deliveryScrolls);
      ok(`${label}, reason opened: the transcript keeps ${MIN_TRANSCRIPT}px`, g.view.height >= MIN_TRANSCRIPT, `${g.view.height}`);
      ok(`${label}, reason opened: stays inside the transcript`, g.delivery.y >= g.view.y - 1 && g.delivery.y + g.delivery.height <= g.view.y + g.view.height + 1, JSON.stringify([g.delivery, g.view]));
      ok(`${label}, reason opened: touches no transcript text, input or Send`,
         !g.texts.some((t) => intersects(g.delivery, t)) && !intersects(g.delivery, g.text) && !intersects(g.delivery, g.send), JSON.stringify(g.delivery));
      ok(`${label}, reason opened: input and Send stay visible`, inView(g.text) && inView(g.send) && (!g.stop || inView(g.stop)));
      ok(`${label}, reason opened: no sideways scroll`, g.scroll <= g.width, `${g.scroll} > ${g.width}`);
      await page.click(`${rowSel} .delivery`);
    };
    const longWhy = 'the pane refused the input because the target moved '.repeat(40).trim();
    const longDraft = 'Please rework the parser so that every token keeps its span. '.repeat(25).trim();
    await page.evaluate((why) => { window.__why = why; }, longWhy);
    await reply(() => window.__refuse(window.__why));
    await send(longDraft);
    await settle();
    ok('the long draft comes back whole', await page.inputValue('#text') === longDraft);
    contained(await geometry(), 'refused');
    ok('the refusal is about 2 KB', longWhy.length >= 2000, String(longWhy.length));
    await opened('refused', '.turn.outgoing.failed');
    await dismissAll();
    await page.fill('#text', '');

    await reply(() => new Response(JSON.stringify({ code: 'outcome_unknown', why: window.__why }), { status: 500, headers: { 'content-type': 'application/json' } }));
    await send(longDraft);
    await page.fill('#text', longDraft);
    await settle();
    contained(await geometry(), 'uncertain');
    await opened('uncertain', '.turn.outgoing.uncertain');

    // ---- Stop and team actions use the same classifier
    await page.evaluate(() => {
      window.fetch = async (url) => { window.__frames.push([url, null]); return new Response(window.__edge, { status: 502, headers: { 'content-type': 'text/html' } }); };
    });
    await page.evaluate((d) => window.__send('status', d), facts([{ ...agent('grok', 'master', { verb: 'working', object: 'it', since: Math.floor(Date.now()/1000) - 5 }, null, true), session: 's1', tool: 'grok' }]));
    if (await page.isVisible('#stop')) {
      await page.click('#stop');
      await page.waitForTimeout(40);
      const s = await page.textContent('#sent');
      ok('a Stop answered by a proxy is an unknown outcome, without markup', s.startsWith('Stop outcome unknown') && !/[<>]/.test(s), s);
    } else ok('Stop is offered to a working agent', false);
    await page.click('#mode-team');
    await page.waitForTimeout(40);
    const library = await page.textContent('#team-why');
    ok('a proxy page never reaches the library error', library.includes('502 Bad Gateway') && !/[<>]/.test(library), library);
    await page.fill('#team-add-name', 'codex');
    await page.click('#team-add button');
    await page.waitForTimeout(40);
    const team = await page.textContent('#team-why');
    ok('a team action answered by a proxy is an unknown outcome', team.startsWith('Outcome unknown') && !/[<>]/.test(team), team);
    ok('no script errors', errors.length === 0, errors.join('; '));
    await browser.close();
  } catch (e) {
    out.push(`FAIL  crashed: ${e.stack || e}`);
  }
  await done();
  console.log(out.join('\n'));
  process.exit(out.some((l) => l.startsWith('FAIL')) ? 1 : 0);
})();
