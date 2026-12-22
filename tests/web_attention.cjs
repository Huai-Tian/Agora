// Exercise the shipped script with deterministic replies, without a browser or network.
const {readFileSync} = require('node:fs');
const vm = require('node:vm');
const assert = require('node:assert/strict');
const elements = new Map();
function element() {
  return {value:'', style:{}, classList:{add(){},remove(){},toggle(){}},
    focus(){},addEventListener(){},appendChild(){},querySelector(){return null}};
}
const document = {
  getElementById(id) {
    if (!elements.has(id)) elements.set(id,element());
    return elements.get(id);
  },
  createElement:element,querySelectorAll(){return []}
};
const requests=[];
const ctx = vm.createContext({document, location:{protocol:'http:',host:'local'},
  WebSocket:class {}, setTimeout(){}, clearTimeout(){}, confirm:()=>true,
  fetch(path, options) {
    return new Promise(resolve => requests.push({
      path, body:JSON.parse(options.body),
      respond(data){resolve({ok:data.ok !== false,json:async()=>data})}
    }));
  }});
const run = script=>vm.runInContext(script, ctx);
run(readFileSync(__dirname+'/../web/index.html','utf8').split('<script>')[1].split('</script>')[0]);
const status = {peers:[2,3].map(id=>({id, name:String(id)})),circles:[],pending_files:[],seat_offers:[]};
ctx.initial=status;
run('updateStatus(initial)');
const input=document.getElementById('msgInput');
async function check(){
  assert.equal(run('state.activeKey'),'system');
  document.getElementById('dialAddr').value='example';
  const dial=run('submitDial()');
  const circle=run('submitCircle()');
  run("switchChannel('dm:2')");
  input.value='draft';
  const cid='18446744073709551614';
  const next={...status,circles:[{circle_id:cid,members:2}]};
  requests[1].respond({status:next,invited:1}); await circle;
  requests[0].respond({status:next,id:3}); await dial;
  assert.deepEqual(requests.map(r=>r.path),['/api/dial','/api/circle']);
  assert.equal(run('state.activeKey'),'dm:2');
  assert.equal(input.value,'draft');
  const sent=run('sendMessage()');
  run("switchChannel('dm:3')");
  input.value='other';
  assert.equal(requests[2].body.peer,'2');
  requests[2].respond({ok:false,error:'gone'}); await sent;
  assert.equal(input.value,'other');
  run("switchChannel('dm:2')");
  assert.equal(input.value,'draft');
  run("switchChannel('circle:"+cid+"')");
  input.value='group';
  const group=run('sendMessage()');
  assert.equal(requests[3].body.circle_id,cid);
  requests[3].respond({ok:true}); await group;
  assert.equal(run("viewFor({event:{kind:'heard',id:2}})"),'system');
  ctx.incoming = {seq:1,channel:'heard', event:{kind:'heard',id:2,name:'relayed',text:'hello'}};
  run('ingestEvent(incoming); ingestEvent(incoming)');
  assert.equal(run('state.allEvents.length'), 1);
  assert.equal(run('state.unread.size'),1);
  assert.equal(run("unreadCounts().get('system')"),1);
  assert.equal(run("unreadCounts().get('dm:2')"),1);
  assert.ok(run("visibleIn(incoming, 'system') && visibleIn(incoming, 'dm:2')"));
  assert.ok(!run("visibleIn(incoming, 'dm:3')"));
  run("switchChannel('dm:2')");
  assert.equal(run('state.unread.size'),0);
  assert.equal(input.value,'draft');
  run("ingestEvent({...incoming,seq:2})");
  assert.equal(run('state.unread.size'),0);
  run("switchChannel('circle:"+cid+"')");
  assert.equal(run('state.activeKey'),'circle:'+cid);
  const solo=run('submitCircle(true)');
  assert.equal(requests[4].body.solo,true);
  assert.equal(requests[4].body.members.length,0);
  requests[4].respond({status:next,invited:0}); await solo;
  assert.equal(run('state.activeKey'),'circle:'+cid);
  assert.match(run("buildEventNode({event:{kind:'key_lock_degraded'}}).textContent"), /内存/);
  ctx.mumble={channel:'circle:'+cid,event:{kind:'circle_mumble',circle_id:cid,from:'Alice'}};
  assert.equal(run('viewFor(mumble)'), 'circle:'+cid);
  run('updateStatus(initial)');
  assert.equal(run('viewFor(mumble)'), 'system');
  run("state.knownCircles.clear()");
  assert.equal(run('viewFor(mumble)'), 'system');
  assert.ok(run('buildEventNode(mumble).textContent').includes(cid));
  assert.ok(run("isCountableUnread({kind:'key_lock_degraded'})"));
  console.log('PASS: solo, old table notice, delayed replies, drafts, destination and circle precision');
}
check().catch(e=>{console.error(e);process.exitCode=1});
