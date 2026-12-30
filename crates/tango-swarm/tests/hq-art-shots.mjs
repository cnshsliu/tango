// Node 22 + local Chrome. No Dashboard, tokens, npm packages or network assets.
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { readFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { once } from 'node:events';
import { gunzipSync } from 'node:zlib';
import { fileURLToPath } from 'node:url';

process.chdir(fileURLToPath(new URL('../', import.meta.url)));
const output = 'hq-shots';
mkdirSync(output, {recursive:true});
const base = process.argv[2] || '6f8e58e3';
const chrome = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const profile = mkdtempSync(process.cwd() + '/hq-shots/profile-');
const files = new Map();
const child = spawn(chrome, ['--headless', '--disable-background-networking', '--no-first-run',
  '--enable-unsafe-swiftshader', '--remote-debugging-pipe', '--user-data-dir='+profile, 'about:blank'],
  {stdio:['ignore','ignore','inherit','pipe','pipe'],
    env:{PATH:process.env.PATH, HOME:profile, CFFIXED_USER_HOME:profile, TMPDIR:profile+'/'}});
const timeout = setTimeout(() => child.kill(), 60000);
try {
  const pending = new Map();
  let id = 0, loaded, sessionId, buffer = '';
  const call = (method, params = {}) => new Promise((resolve, reject) => {
    pending.set(++id, msg => msg.error ? reject(msg.error) : resolve(msg.result));
    child.stdio[3].write(JSON.stringify({id, method, params, sessionId}) + '\0');
  });
  child.stdio[4].setEncoding('utf8').on('data', chunk => {
    const messages = (buffer + chunk).split('\0');
    buffer = messages.pop();
    for (const data of messages) {
      const msg = JSON.parse(data);
      if (msg.method === 'Page.loadEventFired') loaded?.();
      if (msg.method === 'Fetch.requestPaused') {
        const {requestId, request} = msg.params;
        const url = new URL(request.url);
        const path = url.pathname === '/hq/demo' ? '/hq.html' : url.pathname;
        const body = files.get(path);
        const type = path.endsWith('.html') ? 'text/html' : path.endsWith('.css') ? 'text/css' : 'text/javascript';
        call('Fetch.fulfillRequest', {requestId, responseCode:body ? 200 : 404,
          responseHeaders:[{name:'Content-Type', value:type},{name:'Cache-Control', value:'no-store'}], body:body?.toString('base64')});
      }
      pending.get(msg.id)?.(msg);
      pending.delete(msg.id);
    }
  });
  child.on('exit', () => { for (const done of pending.values()) done({error:'Chrome closed'}); });
  const {targetId} = await call('Target.createTarget', {url:'about:blank'});
  ({sessionId} = await call('Target.attachToTarget', {targetId, flatten:true}));
  await call('Page.enable');
  await call('Fetch.enable');
  await call('Emulation.setDeviceMetricsOverride', {width:1440,height:900,deviceScaleFactor:1,mobile:false});
  for (const version of ['before','after']) {
    for (const name of ['hq.html','hq.js','hq-scene.js','hq-data.js','hq-console.js','owner.css','owner.js','hq-engine.js']) {
      const engine = name === 'hq-engine.js';
      const path = engine ? 'vendor/hq-engine.js.gz' : 'src/'+name;
      const bytes = version === 'before' ? execFileSync('git',['show',`${base}:crates/tango-swarm/${path}`], {maxBuffer:8000000}) : readFileSync(path);
      files.set('/'+name, engine ? gunzipSync(bytes) : bytes);
    }
    const ready = new Promise(done => { loaded = done; });
    await call('Page.navigate', {url:`http://hq.invalid/hq/demo?${version}`});
    await ready;
    for (const [view, position, target] of [['aisle',[0,2.38,-4.55],[0,1.55,0]], ['desk',[3.8,1.76,-1.85],[2.95,1.22,0]]]) {
      const result = await call('Runtime.evaluate', {awaitPromise:true, returnByValue:true, expression:`(async()=>{
        const {Engine, Vector3} = await import('/hq-engine.js');
        const scene = Engine.LastCreatedScene;
        if (!scene?.activeCamera || document.querySelector('#error').textContent) throw Error(document.querySelector('#error').textContent);
        await scene.whenReadyAsync();
        const engine = scene.getEngine();
        engine.stopRenderLoop();
        engine.setHardwareScalingLevel(1);
        const camera = scene.activeCamera;
        camera.position.set(${position}); camera.setTarget(new Vector3(${target}));
        scene.render();
        return {count: scene.meshes.length, png: engine.getRenderingCanvas().toDataURL().split(',')[1]};
      })()`});
      assert.ok(!result.exceptionDetails, result.exceptionDetails?.exception?.description);
      const {count, png} = result.result.value;
      console.log(version, view, count, 'meshes');
      assert.ok(png.length > 20000, 'empty canvas');
      writeFileSync(`${output}/${version}-${view}.png`, Buffer.from(png,'base64'));
    }
  }
} finally {
  clearTimeout(timeout);
  if (child.exitCode === null && !child.signalCode) { child.kill(); await once(child, 'exit'); }
  rmSync(profile, {recursive:true, force:true});
}
