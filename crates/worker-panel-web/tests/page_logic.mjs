import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { createContext, runInContext } from 'node:vm';

const html = readFileSync(new URL('../src/page.html', import.meta.url), 'utf8');
const script = html.match(/<script>([\s\S]*?)<\/script>/)[1];

// Exercise the embedded script and its change listeners with in-memory controls.
class Control extends EventTarget {
  children = [];
  value = '';
  append(...children) { this.children.push(...children); }
  focus() {}
  setAttribute(key, value) { this[key] = value; }
  replaceChildren(...children) { this.children = children; }
  get options() { return this.children; }
}

async function page(overrides = {}, {visible = false} = {}) {
  const elements = new Map([...html.matchAll(/\bid="([^"]+)"/g)].map(([, id]) => [id, new Control()]));
  const document = Object.assign(new EventTarget(), {
    hidden: !visible,
    getElementById: id => elements.get(id),
    createElement: tag => Object.assign(new Control(), {tag}),
    createTextNode: text => text,
  });
  const context = createContext({
    document, AbortController, setTimeout, clearTimeout, setInterval, clearInterval, URLSearchParams, location: {hash:''},
    fetch: async () => ({ ok: true, json: async () => [] }), ...overrides
  });
  await runInContext(script, context);
  const load = runInContext('loadMirror', context);
  return {
    document,
    load(mode, blocks = {}, pending_nonce = null) {
      load({ settings: { mode, workflow: 'revision', main: {}, claude: [], gpt: [], ...blocks }, pending_nonce });
    },
    element: id => elements.get(id),
    request: () => JSON.parse(runInContext('JSON.stringify(requestSettings(settings))', context))
  };
}

test('usage shows remaining values and local resets, suppresses expired bars, and polls only while visible', async () => {
  let now = Date.parse('2026-12-03T12:00:00Z');
  const reset = new Date(2026,11,10,19,25).toISOString();
  const active = {label:'주간 · <Fable>',remaining_percent:96,used_percent:4,resets_at:reset,expired:false};
  const providers = [
    {name:'ChatGPT (Codex)',available:true,source:'t3',as_of:'2026-12-03T11:30:00Z',
      windows:[active,{...active,resets_at:new Date(now+30000).toISOString()}]},
    {name:'Claude',available:true,source:'claude-cache',as_of:'2026-12-03T10:30:00Z',stale:true,note:'probeFailed',
      windows:[{...active,label:'5시간',expired:true}]},
    {name:'Gemini',available:false,note:'unsupported',windows:[]}
  ];
  let poll, expire, requests=0;
  const ui = await page({
    Date:class extends Date {static now(){return now;}},
    setTimeout(fn,delay){if(delay===30000){expire=fn;return 0;}return setTimeout(fn,delay);},
    setInterval(fn,delay){assert.equal(delay,60000);poll=fn;return 1;},
    clearInterval(){poll=null;},
    async fetch(url){
      if(url==='/api/usage')requests++;
      return {ok:true,json:async()=>url==='/api/usage'?{providers}:[]};
    }
  },{visible:true});
  const flush=()=>new Promise(resolve=>setImmediate(resolve));
  await flush();
  const [gpt,claude,gemini]=ui.element('usage-cards').children;
  assert.equal(gpt.children[1].textContent,'T3 Code 기준 · 값 변경 30분 전');
  assert.equal(gpt.children[1].children.length,0);
  assert.equal(claude.children[1].textContent,'Claude Code 캐시 기준 · 90분 전');
  const [label,bar,detail]=gpt.children[2].children;
  assert.equal(label.textContent,'주간 · <Fable>');
  assert.equal(bar.tag,'progress');
  assert.equal(bar.value,96);
  assert.equal(detail.textContent,'남은 96% · 12/10 19:25 초기화');
  assert.equal(claude.children[1].children[0].textContent,'오래된 값');
  assert.equal(claude.children[2].textContent,'T3가 사용량을 가져오지 못했습니다.');
  const expired=claude.children[3].children;
  assert.deepEqual(expired.map(n=>n.textContent),['5시간','초기화됨 · 새 값 대기']);
  assert.equal(gemini.children[1].textContent,'T3가 이 서비스의 사용량 조회를 지원하지 않습니다.');
  now+=30000;expire();
  assert.equal(ui.element('usage-cards').children[0].children[1].children[0].textContent,'오래된 값');
  const resetRow=ui.element('usage-cards').children[0].children[3];
  assert.deepEqual(resetRow.children.map(n=>n.textContent),['주간 · <Fable>','초기화됨 · 새 값 대기']);
  assert.equal(requests,1);
  await poll();assert.equal(requests,2);
  ui.element('usage-refresh').dispatchEvent(new Event('click'));await flush();
  assert.equal(requests,3);
  const oldTick=poll;
  ui.document.hidden=true;ui.document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(poll,null);await oldTick();assert.equal(requests,3);
  ui.document.hidden=false;ui.document.dispatchEvent(new Event('visibilitychange'));await flush();
  assert.equal(requests,4);assert.equal(typeof poll,'function');
});

test('an expired usage poll stops across visibility changes and manual refresh still opens login', async () => {
  let poll, requests=0;
  const redirects=[];
  const ui=await page({
    location:{hash:'',assign:path=>redirects.push(path)},
    setInterval(fn){poll=fn;return 1;},clearInterval(){poll=null;},
    async fetch(url){
      if(url==='/api/usage'&&++requests>1)return {status:401};
      return {ok:true,json:async()=>url==='/api/usage'?{providers:[]}:[]};
    }
  },{visible:true});
  const queuedTick=poll;
  await queuedTick();
  assert.equal(poll,null);
  assert.equal(ui.element('usage-status').textContent,'로그인이 만료되었습니다. 새로 고침하세요.');
  for(const hidden of [true,false]){
    ui.document.hidden=hidden;ui.document.dispatchEvent(new Event('visibilitychange'));
  }
  await queuedTick();
  assert.equal(poll,null);
  assert.equal(requests,2);
  assert.deepEqual(redirects,[]);
  ui.element('usage-refresh').dispatchEvent(new Event('click'));
  await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(redirects,['/login']);
});

test('a legacy mirror produces a general settings request', async () => {
  const ui = await page();
  ui.load('study', {workflow:'crit', study:{exam:true}, air:{}, profile_request:{}});
  assert.deepEqual(ui.request(), {mode:'general',workflow:'revision',main:{},claude:[],gpt:[]});
});


test('shared preset editor saves aliases, applies a saved preset and restores defaults', async () => {
  const installed = {main_provider:'claude',main_model:'small',main_effort:'medium',claude_slots:['small'],gpt_slots:[]};
  const models = {claude:{small:'claude-small'},gpt:{fast:'gpt-fast',deep:'gpt-deep'}};
  let effective = installed, selected = null;
  const posts = [];
  let accept=false;
  const prompts=[];
  const ui = await page({confirm(message){prompts.push(message);return accept;},async fetch(url, init) {
    let data;
    if (init.method === 'POST') {
      const body = JSON.parse(init.body);
      posts.push([url, body]);
      assert.equal(init.headers['X-WPW'], '1');
      assert.equal(init.headers['Content-Type'], 'application/json');
      if (url === '/api/presets') selected = body.name;
      else if (body.reset) effective = installed;
      else { const {name, ...fields} = body; effective = fields; }
      data = {reapplied:selected === body.name,warning:url==='/api/presets'?'설치 기본값을 사용합니다.':null};
    } else if (url === '/api/presets') {
      data = {names:['basic','other'],selected,models,presets:{basic:{installed,effective,overridden:effective!==installed},
        other:{installed,effective:installed,overridden:false}}};
    } else {
      data = url === '/api/models' ? models : url === '/api/sessions' ? [] :
        {mode:'general',main:{model:'fast',effort:'high'},gpt_slots:[],claude_slots:[]};
    }
    return {ok:true,json:async()=>data};
  }});
  const element = ui.element;
  const change = (control,value) => { control.value=value;control.dispatchEvent(new Event('change')); };
  const click = async id => { element(id).dispatchEvent(new Event('click'));await new Promise(resolve=>setImmediate(resolve)); };
  assert.equal(element('preset-reset').disabled,true);
  change(element('preset-provider'),'gpt');
  change(element('installed-presets'),'other');
  assert.equal(element('installed-presets').value,'basic');
  assert.equal(element('preset-provider').value,'gpt');
  assert.match(element('preset-status').textContent,/전환을 취소/);
  await click('use-preset');
  assert.match(element('preset-status').textContent,/적용을 취소/);
  assert.equal(posts.length,0);
  assert.equal(prompts.length,2);
  assert.equal(element('preset-model').options[1].textContent, 'deep (gpt-deep)');
  change(element('preset-model'),'deep');
  change(element('preset-effort'),'max');
  element('preset-claude-slots').children[0].children[1].dispatchEvent(new Event('click'));
  for (let i=0;i<6;i++) await click('preset-gpt-add');
  assert.equal(element('preset-gpt-add').disabled, true);
  change(element('preset-gpt-slots').children[0].children[0].children[1],'deep');
  await click('preset-save');
  assert.deepEqual(posts.at(-1), ['/api/presets/models',{name:'basic',main_provider:'gpt',main_model:'deep',
    main_effort:'max',claude_slots:[],gpt_slots:['deep','fast','fast','fast','fast','fast']}]);
  assert.equal(element('installed-presets').options[0].textContent, 'basic (수정됨)');
  await click('use-preset');
  assert.deepEqual(posts.at(-1), ['/api/presets',{name:'basic'}]);
  assert.match(element('preset-status').textContent,/설치 기본값/);
  assert.equal(element('preset-reset').disabled,false);
  await click('preset-reset');
  assert.deepEqual(posts.at(-1), ['/api/presets/models',{name:'basic',reset:true}]);
  assert.equal(element('installed-presets').options[0].textContent, 'basic');
  assert.equal(element('preset-provider').value, 'claude');
  assert.equal(element('preset-model').value, 'small');
  assert.match(element('preset-status').textContent, /다시 적용/);
  accept=true;
  await click('preset-gpt-add');
  await click('use-preset');
  assert.deepEqual(posts.slice(-2).map(([url])=>url),['/api/presets/models','/api/presets']);
  assert.deepEqual(posts.at(-2)[1].gpt_slots,['fast']);
  change(element('preset-effort'),'max');
  change(element('installed-presets'),'other');
  assert.equal(element('preset-effort').value,installed.main_effort);
  assert.equal(element('preset-reset').disabled,true);
});

test('store recovery asks for confirmation even when no preset is installed', async () => {
  let warning='수정값을 읽을 수 없습니다.', accept=false;
  const posts=[];
  const ui=await page({confirm:()=>accept,async fetch(url,init){
    if(init.method==='POST'){posts.push(JSON.parse(init.body));warning=null;}
    const data=url==='/api/presets'?{names:[],presets:{},warning}:url==='/api/models'?{claude:{},gpt:{}}:[];
    return {ok:true,json:async()=>data};
  }});
  const button=ui.element('preset-reset-all');
  assert.equal(button.disabled,false);
  assert.match(ui.element('preset-status').textContent,/수정값을 읽을 수 없습니다/);
  button.dispatchEvent(new Event('click'));
  assert.match(ui.element('preset-status').textContent,/초기화를 취소/);
  assert.equal(posts.length,0);
  accept=true;
  button.dispatchEvent(new Event('click'));
  await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(posts,[{reset_all:true}]);
  assert.equal(button.disabled,true);
});

test('default slots can be edited with custom registry keys before any session exists', async () => {
  const calls = [];
  const ui = await page({async fetch(url, init) {
    calls.push({url, init});
    const data = {
      '/api/sessions': [],
      '/api/presets': {names:[], selected:null},
      '/api/models': {claude:{custom:'provider-c'}, gpt:{batch:'provider-g'},warning:'Invalid models.toml'},
      '/api/sessions/default': {main:{model:'old',effort:'low',fast:true},mode:'arch',workflow:'crit',
        claude_slots:[{model:'retired',effort:'low',trait:'auto'}], gpt_slots:[]},
    }[url];
    assert.ok(data);
    return {ok:true, json:async()=>data};
  }});
  assert.equal(ui.element('session').value, 'default');
  assert.match(ui.element('notice').textContent, /새 T3 스레드.*panel-default.*실시간/);
  assert.ok(ui.element('session').children.some(o => o.value === 'default' && /새 T3 스레드 기본값.*panel-default/.test(o.textContent)));
  assert.equal(ui.element('registry-warning').hidden, false);
  assert.equal(ui.element('registry-warning').textContent, 'Invalid models.toml');
  // The main model is picked in T3, so the template hides the main card and keeps the saved value.
  assert.equal(ui.element('main-section').hidden, true);
  const stale = ui.element('claude-slots').children[0].children[1].children[0].children[1];
  assert.equal(stale.value, 'retired');
  assert.match(stale.options.at(-1).textContent, /retired.*변경 필요/);
  stale.value='custom';stale.dispatchEvent(new Event('change'));
  ui.element('gpt-plus').dispatchEvent(new Event('click'));
  const field = ui.element('gpt-slots').children[0].children[1].children[0];
  assert.equal(field.children[1].options[0].textContent, 'batch (provider-g)');
  ui.element('apply').dispatchEvent(new Event('click'));
  await new Promise(resolve=>setImmediate(resolve));
  const last = calls.at(-1);
  assert.equal(last.url, '/api/sessions/default');
  assert.equal(last.init.headers['X-WPW'], '1');
  assert.deepEqual(JSON.parse(last.init.body), {
    mode:'general', workflow:'revision',
    main:{model:'old',effort:'low',fast:true},
    claude_slots:[{model:'custom',effort:'low',trait:'auto'}],
    gpt_slots:[{model:'batch', effort:'high', fast:false, trait:'auto'}],
  });
  assert.match(ui.element('status').textContent, /저장했습니다.*panel-default/);
});

test('a T3 deep link selects an editable template row before its file exists', async () => {
  const posts = [], id = 't3-thread-one', route = '/api/codex-sessions/' + id;
  const ui = await page({
    location: {hash:'#session='+id}, localStorage: {getItem:()=> 'other'},
    async fetch(url, init) {
      if (init.method === 'POST') posts.push([url, JSON.parse(init.body)]);
      const data = {
        '/api/presets': {names:[]}, '/api/models': {gpt:{mid:'model'},claude:{}},
        '/api/sessions': [{session_id:id,project:'other',label:'mirror'}],
        [route]: {mode:'general',main:{model:'mid',effort:'high'},gpt_slots:[],claude_slots:[]},
      }[url];
      assert.ok(data);
      return {ok:true,json:async()=>data};
    }
  });
  assert.equal(ui.element('session').value, 'codex:'+id);
  assert.equal(ui.element('slot-editor').hidden, false);
  // T3 picks the thread's main model itself, so the panel hides the main card.
  assert.equal(ui.element('main-section').hidden, true);
  ui.element('gpt-plus').dispatchEvent(new Event('click'));
  ui.element('apply').dispatchEvent(new Event('click'));
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(posts[0][0], route);
  assert.equal(posts[0][1].gpt_slots[0].model, 'mid');
});

test('Codex file and mirror with the same ID are distinct', async () => {
  const id = 'session-01', posts = [];
  const ui = await page({async fetch(url, init) {
    if (init.method === 'POST') posts.push([url, JSON.parse(init.body)]);
    const data = {
      '/api/presets': {names:[]}, '/api/models': {gpt:{},claude:{}},
      '/api/sessions': [
        {session_id:id,project:'',label:'Codex · '+id,codex:true},
        {session_id:id,project:'',label:'Claude 세션',has_state:true}
      ],
      ['/api/codex-sessions/'+id]: {mode:'research',research:{workflow:'analysis'},study:{workflow:'explore'}},
      '/api/sessions/default': {mode:'general',main:{model:'high',effort:'high',fast:false},claude_slots:[],gpt_slots:[]}
    }[url];
    assert.ok(data);
    return {ok:true,json:async()=>data};
  }});
  const select=ui.element('session'), apply=ui.element('apply');
  assert.deepEqual(select.options.map(o=>o.value), ['codex:'+id,id,'default']);
  assert.ok(ui.element('slot-editor').hidden);
  assert.ok(apply.disabled);
  select.value='default';select.dispatchEvent(new Event('change'));
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(ui.element('slot-editor').hidden,false);
  assert.deepEqual(posts, []);
});
