// Real page -> HTTP -> native Cordis test, with a private server and browser profile.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { copyFile, mkdir, mkdtemp, readFile, readdir, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, join, relative, resolve } from 'node:path';
import { setTimeout as pause } from 'node:timers/promises';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = fileURLToPath(new URL('../../../../', import.meta.url));
const browser = process.env.CODEAGENT_TEST_CHROME;
const executable = process.env.CORDIS_HOTPLUG_BINARY;
const output = join(root, 'output/cordis-hotplug');
const sha = bytes => createHash('sha256').update(bytes).digest('hex');

async function sources() {
  const files = ['docs/rust-cordis-api/index.html','Cargo.toml','Cargo.lock','crates/cordis/cordis-rs/Cargo.toml',
    'examples/plugins/cordis-hotplug/Cargo.toml','examples/plugins/cordis-hotplug/ui/index.html',
    'examples/plugins/cordis-hotplug/tests/browser.test.mjs'];
  for (const directory of ['crates/cordis/cordis-rs/src','examples/plugins/cordis-hotplug/src']) {
    files.push(...(await readdir(join(root,directory),{recursive:true}))
      .filter(file => file.endsWith('.rs')).map(file => directory+'/'+file.replaceAll('\\','/')));
  }
  return Object.fromEntries(await Promise.all(files.sort().map(async file => [file,sha(await readFile(join(root,file)))])));
}

async function waitFor(label, condition, limit = 10000) {
  const deadline = Date.now()+limit;
  while (Date.now()<deadline) {
    const value = await condition();
    if (value) return value;
    await pause(50);
  }
  throw new Error('Timed out: '+label);
}

async function stop(child) {
  if (!child || child.exitCode!==null || child.signalCode!==null) return;
  const closed = once(child,'exit').catch(()=>{});
  child.kill();
  await Promise.race([closed,pause(2000)]);
}

async function connect(chrome) {
  let text = '';
  const address = await new Promise((resolve,reject) => {
    const timeout = setTimeout(()=>reject(new Error('Chrome did not start: '+text)),7000);
    chrome.stderr.on('data',chunk => {
      text=(text+chunk).slice(-16000);
      const match=/DevTools listening on (ws:\/\/\S+)/.exec(text);
      if (match) { clearTimeout(timeout);resolve(new URL(match[1])); }
    });
    chrome.once('error',error=>{clearTimeout(timeout);reject(error);});
    chrome.once('exit',()=>{clearTimeout(timeout);reject(new Error(text));});
  });
  const targets = await (await fetch(`http://${address.host}/json/list`,{signal:AbortSignal.timeout(4000)})).json();
  const socket = new WebSocket(targets.find(target=>target.type==='page').webSocketDebuggerUrl);
  await once(socket,'open',{signal:AbortSignal.timeout(4000)});
  let next = 0;
  const pending = new Map();
  socket.addEventListener('message',({data})=>{
    const packet=JSON.parse(data),finish=pending.get(packet.id);
    pending.delete(packet.id);finish?.(packet);
  });
  const send = (method,params={}) => new Promise((resolve,reject)=>{
    const id=++next;
    const timeout=setTimeout(()=>{pending.delete(id);reject(new Error('CDP timeout: '+method));},5000);
    pending.set(id,packet=>{clearTimeout(timeout);packet.error?reject(new Error(packet.error.message)):resolve(packet.result);});
    socket.send(JSON.stringify({id,method,params}));
  });
  const evaluate = async expression => {
    const result=await send('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true});
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description??'Page script failed');
    return result.result.value;
  };
  return {socket,send,evaluate,close(){socket.send(JSON.stringify({id:++next,method:'Browser.close'}));}};
}

test('真实页面完成换版、失败保留和禁用，并等待旧调用结束', {
  skip: !browser || !executable, timeout:45000,
}, async t => {
  const before=await sources();
  const temporaryRoot=await realpath(tmpdir());
  const directory=await mkdtemp(join(temporaryRoot,'cordis-hotplug-browser-'));
  const originalDirectory=await realpath(directory);
  let server,chrome,cdp;
  t.after(async()=>{
    if (cdp?.socket.readyState===WebSocket.OPEN && chrome?.exitCode===null) {
      const exited=once(chrome,'exit').catch(()=>{});
      cdp.close();await Promise.race([exited,pause(2000)]);
    }
    await stop(chrome);cdp?.socket.close();await stop(server);
    const actual=await realpath(directory);
    if (actual!==originalDirectory || dirname(actual)!==temporaryRoot || !basename(actual).startsWith('cordis-hotplug-browser-')) {
      throw new Error('Refusing unexpected temporary cleanup target');
    }
    await rm(actual,{recursive:true,force:true,maxRetries:5,retryDelay:100});
  });
  await mkdir(output,{recursive:true});
  const binary=join(directory,process.platform==='win32'?'host.exe':'host');
  const binarySha=sha(await readFile(executable));
  await copyFile(executable,binary);
  assert.equal(sha(await readFile(binary)),binarySha);
  server=spawn(binary,['0'],{cwd:root,stdio:['ignore','pipe','pipe'],windowsHide:true});
  let serverOutput='';
  server.stdout.on('data',data=>{serverOutput=(serverOutput+data).slice(-16000);});
  server.stderr.on('data',data=>{serverOutput=(serverOutput+data).slice(-16000);});
  let serverError;
  server.once('error',error=>{serverError=error;});
  const origin=await waitFor('server URL',()=>{
    if (serverError) throw serverError;
    if (server.exitCode!==null) throw new Error(serverOutput);
    return /Cordis hotplug: (http:\/\/127\.0\.0\.1:\d+)/.exec(serverOutput)?.[1];
  });
  chrome=spawn(browser,['--headless','--disable-gpu','--no-first-run','--no-default-browser-check',
    '--disable-background-networking','--no-proxy-server','--remote-debugging-port=0',
    `--user-data-dir=${join(directory,'chrome')}`,'about:blank'],
    {stdio:['ignore','ignore','pipe'],windowsHide:true});
  cdp=await connect(chrome);
  const browserVersion=await cdp.send('Browser.getVersion');
  await cdp.send('Emulation.setDeviceMetricsOverride',{width:1280,height:1080,deviceScaleFactor:1,mobile:false});
  await cdp.send('Page.navigate',{url:pathToFileURL(join(root,'docs/rust-cordis-api/index.html')).href+'#%'});
  await waitFor('invalid API fragment opens overview',()=>cdp.evaluate(`document.querySelector('#search-data') && document.querySelector('[data-page="overview"]')?.hidden===false`));
  await cdp.evaluate(`location.hash='tutorial'`);
  await waitFor('API tutorial navigation',()=>cdp.evaluate(`document.querySelector('[data-page="tutorial"]')?.hidden===false`));
  for (const fragment of ['%E0%A4%A','unknown-review-fragment']) {
    await cdp.evaluate(`location.hash='tutorial'`);
    await waitFor('API tutorial before fallback',()=>cdp.evaluate(`document.querySelector('[data-page="tutorial"]')?.hidden===false`));
    await cdp.evaluate(`location.hash=${JSON.stringify(fragment)}`);
    await waitFor('API fragment fallback '+fragment,()=>cdp.evaluate(`document.querySelector('[data-page="overview"]')?.hidden===false`));
  }
  await cdp.send('Page.navigate',{url:origin});
  await waitFor('initial page',()=>cdp.evaluate(`document.readyState==='complete' && document.querySelector('#process')?.textContent.includes('PID ${server.pid}')`));
  const state=()=>cdp.evaluate(`fetch('/api/state').then(response=>response.json())`);
  const click=async selector=>{
    const point=await cdp.evaluate(`(()=>{const node=document.querySelector(${JSON.stringify(selector)});if(!node||node.disabled)throw new Error('Button unavailable');const r=node.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2};})()`);
    await cdp.send('Input.dispatchMouseEvent',{type:'mousePressed',button:'left',clickCount:1,...point});
    await cdp.send('Input.dispatchMouseEvent',{type:'mouseReleased',button:'left',clickCount:1,...point});
  };
  const uiVersion=value=>waitFor('UI version '+value,()=>cdp.evaluate(`document.querySelector('#version').textContent===${JSON.stringify(value)} && !document.querySelector('[data-version="1"]').disabled`));
  const screenshots={};
  const screenshot=async name=>{
    const result=await cdp.send('Page.captureScreenshot',{format:'png',captureBeyondViewport:true});
    const bytes=Buffer.from(result.data,'base64'),path=join(output,name+'.png');
    await writeFile(path,bytes);screenshots[name]={path:relative(root,path).replaceAll('\\','/'),sha256:sha(bytes)};
  };
  await cdp.evaluate(`document.querySelector('#text').value='CodeAgent'`);
  await click('[data-version="1"]');await uiVersion('v1');
  await click('#slow');await waitFor('first slow call',async()=>((await state()).calls===1));
  await click('[data-version="2"]');await uiVersion('v2');
  await click('#invoke');
  await waitFor('new call uses v2',()=>cdp.evaluate(`document.querySelector('#results').textContent.includes('tnegAedoC')`));
  const cutover=await state();
  assert.equal(cutover.pid,server.pid);assert.equal(cutover.version,2);
  assert.equal(cutover.calls,1);assert.equal(cutover.resources,2);
  await screenshot('during-cutover');
  await waitFor('old call uses v1',()=>cdp.evaluate(`document.querySelector('#results').textContent.includes('CODEAGENT')`));
  await waitFor('old version cleaned',async()=>((await state()).resources===1));
  const beforeFailure=await state();
  await click('#fail');
  await waitFor('candidate failure shown',()=>cdp.evaluate(`document.querySelector('#notice').textContent.includes('候选插件未激活') && !document.querySelector('#fail').disabled`));
  const failedUpgrade=await state();
  assert.equal(failedUpgrade.version,2);assert.equal(failedUpgrade.revision,beforeFailure.revision);
  await click('#slow');await waitFor('second slow call',async()=>((await state()).calls===1));
  await click('#disable');await uiVersion('未启用');
  const draining=await state();assert.equal(draining.calls,1);assert.equal(draining.resources,1);
  await click('#invoke');
  await waitFor('new call rejected',()=>cdp.evaluate(`document.querySelector('#results .error')?.textContent.includes('插件已停用')`));
  const final=await waitFor('all resources cleaned',async()=>{
    const value=await state();return value.calls===0&&value.resources===0&&value.retiring===0?value:false;
  });
  assert.equal(final.pid,server.pid);assert.equal(final.version,null);
  await waitFor('final UI metrics',()=>cdp.evaluate(`document.querySelector('#resources').textContent==='0' && document.querySelector('#calls').textContent==='0'`));
  await waitFor('both v2 calls returned',()=>cdp.evaluate(`document.querySelectorAll('#results .meta').length===3 && document.querySelector('#results').innerText.split('tnegAedoC').length===3`));
  await screenshot('after-disable');
  const results=await cdp.evaluate(`document.querySelector('#results').innerText`);
  assert.match(results,/v1/);assert.match(results,/v2/);
  assert.equal(results.split('tnegAedoC').length-1,2);
  assert.deepEqual(await sources(),before);assert.equal(sha(await readFile(executable)),binarySha);
  const evidence={complete:true,measured_at:new Date().toISOString(),node:process.version,
    server_binary:resolve(executable),server_sha256:binarySha,browser:browserVersion,
    checks:['invalid/unknown API fragments recover navigation','real mouse clicks','old v1 and new v2 calls overlap','failed upgrade preserves v2',
      'disabled route rejects a new call','inflight call finishes','owned resources reach zero','same server process'],
    cutover,failed_upgrade:failedUpgrade,draining,final,results,screenshots,source_sha256:before};
  await writeFile(join(output,'hotplug-browser-evidence.json'),JSON.stringify(evidence,null,2)+'\n');
  console.log('Native demo browser flow passed; evidence and screenshots saved.');
});
