// agy's permission dialog as the page shows it, from the window
// agy_questions.rs publishes (agy_window.json, which its Rust test pins).
const assert=require('node:assert/strict');
const {open,done,facts,agent,panes}=require('./harness');
const window=require('./agy_window.json');
const status=facts([{...agent('ag','master',null,null,true),tool:'agy',session:window.session}]);
(async()=>{try {
 const {page,errors}=await open();await page.setViewportSize({width:390,height:900});
 await page.evaluate(d=>window.__send('status',d),status);
 await page.evaluate(d=>window.__send('panes',d),panes(['ag']));
 await page.evaluate(d=>window.__send('questions',{agents:{ag:d}}),window);
 await page.locator('#mode-transcript').click();
 const card=page.locator('.question-card'), submit=card.locator('.question-submit');
 assert.equal(await card.count(),1);
 assert.equal(await card.locator('.question-caption').textContent(),'agy permission');
 const asked=await card.locator('h3').textContent();
 assert(asked.includes('clank send --to discussion -m "the `discussion` agent\nsecond line"'),asked);
 assert(asked.includes('In the terminal only:'));
 assert.equal(await card.locator('h3').evaluate(el=>getComputedStyle(el).whiteSpace),'pre-wrap');
 const radios=card.locator('input[type=radio]');
 assert.equal(await radios.count(),2,'only the answers clank can give are choices');
const choices=await card.locator('fieldset label').allTextContents();
 assert(choices[0].includes('Yes, run command')&&choices[1].includes('No, cancel'),choices.join('|'));
 await page.evaluate(()=>{window.__answers=[];window.fetch=async(url,opts)=>{
   if(String(url).endsWith('/questions/answer')){window.__answers.push(JSON.parse(opts.body));
     return {ok:true,status:202,json:async()=>({state:'submitted',message:'Answer sent'})};}
   return {ok:true,status:200,json:async()=>({})};};});
 await radios.first().check();await submit.click();
 await page.waitForFunction(()=>window.__answers.length===1);
 const sent=await page.evaluate(()=>window.__answers[0]);
 assert.deepEqual(sent.answers,{permission:['Yes, run command']});
 assert.equal(sent.id,'4');assert.equal(sent.item,'agy:4:call:0');
 assert.equal(sent.owner,window.owner);assert.equal(sent.session,window.session);
 await page.waitForFunction(()=>document.querySelector('.question-note').textContent.includes('Acceptance is unconfirmed'));
 // While the dialog covers agy's input, the ordinary Send is off and a
 // keyboard submit sends nothing and keeps the draft; once the dialog is
 // gone the same words go.
 await page.evaluate(()=>{window.__says=[];const answer=window.fetch;window.fetch=async(url,opts)=>{
   if(String(url).endsWith('/say')){window.__says.push(JSON.parse(opts.body));return {ok:true,status:200,json:async()=>({}),text:async()=>'ok'};}
   return answer(url,opts);};});
 await page.locator('#text').fill('carry on');
 assert(await page.locator('#send').isDisabled(),'Send is off over the dialog');
 await page.locator('#text').press('Enter');
 await page.locator('#say').evaluate(f=>f.requestSubmit());
 assert.equal(await page.evaluate(()=>window.__says.length),0,'no words go into the dialog');
 assert.equal(await page.locator('#text').inputValue(),'carry on','the draft is kept');
 assert((await page.locator('#sent').textContent()).includes('agy is asking permission'));
 await page.evaluate(d=>window.__send('questions',{agents:{ag:{...d,covers_input:false,available:false,reason:"agy's pane does not show this dialog now. Answer in the terminal."}}}),window);
 await page.waitForFunction(()=>!document.querySelector('#send').disabled);
 await page.locator('#text').press('Enter');
 await page.waitForFunction(()=>window.__says.length===1);
 assert.equal(await page.evaluate(()=>window.__says[0].text),'carry on');
 // Refused: shown, nothing to choose or send, the reason on the page, no reconnect.
 const refused={...window,owner:'agy:epoch:1',available:false,reason:'agy has recorded no call for this dialog, so the command shown may not be the whole of it. Answer in the terminal.',
   pending:[{...window.pending[0],id:'null',item:'agy:dialog',question:{...window.pending[0].question,fields:[{...window.pending[0].question.fields[0],options:[]}]}}]};
 await page.evaluate(d=>window.__send('questions',{agents:{ag:d}}),refused);
 await page.waitForFunction(()=>document.querySelector('.native-recovery span')?.textContent.includes('recorded no call'));
 assert(await page.locator('.native-recovery').isVisible());
 assert(!(await page.locator('.native-recovery button').isVisible()),'no reconnect for a pane-read dialog');
 assert(await card.last().locator('.question-submit').isDisabled());
 assert.equal(await page.evaluate(()=>window.__answers.length),1);
 assert.deepEqual(errors,[]);
 await done();console.log('agy questions: ok');
} catch(e){console.error(e);process.exit(1);}})();
