// Optional Playwright smoke test. Uses a loopback dashboard and synthetic RPC
// responses only. No credentials, real project data or running workers required.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
const { chromium } = createRequire(resolve('package.json'))('playwright');
const host = `http://127.0.0.1:${Number(process.argv[2] || 17868)}`;
const shots = process.argv[3];
if (shots) mkdirSync(shots, { recursive: true });
const browser = await chromium.launch({
  channel: process.env.CHROME_CHANNEL || undefined,
  args: ['--enable-unsafe-swiftshader'],
});
try {
  const page = await browser.newPage({
    viewport: { width: 1440, height: 900 },
    reducedMotion: 'reduce',
    hasTouch: true,
  });
  page.setDefaultTimeout(12000);
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const shot = async (name) => {
    if (!shots) return;
    await page.evaluate(
      () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(() => done(true)))),
    );
    await page.screenshot({ path: resolve(shots, name + '.png') });
  };
  let offline = false,
    calls = 0;
  const swarm = { swarmId: 'sw-test', goal: 'Offline QA', state: 'running', spentCny: 2.5 };
  await page.route('**/api/rpc', async (r) => {
    calls++;
    if (offline) return r.abort();
    const { method } = r.request().postDataJSON();
    const data = {
      'runtime.status': { lastEventSeq: 1, activeProcesses: 0 },
      'resource.status': { activeLeases: 0, queuedTasks: 2, globalMaxConcurrency: 3 },
      'coordinator.status': { swarmId: swarm.swarmId, pendingTasks: 2 },
      'budget.status': { swarmId: swarm.swarmId, budgetCny: 5, spentCny: 2.5 },
      'swarm.define': { definition: { goal: '新项目', acceptance: [{ text: '完成' }] }, warnings: [], suggestedBudgetCny: 10 },
      'swarm.list': { swarms: [swarm] },
      'approval.list': { approvals: [] },
      'action.list': { actions: [{ swarmId: swarm.swarmId, actor: 'm-test', actionKind: 'tool.read', state: 'done', result: 'PRIVATE' }] },
      'swarm.get': {
        swarm,
        members: [{ memberId: 'm-test', name: 'Rin', role: 'Tester', status: 'busy', lastHeartbeatMs: Date.now() }],
        tasks: [
          {
            taskId: 't-test',
            status: 'in_progress',
            title: 'Offline QA task',
            assigneeMemberId: 'm-test',
          },
        ],
      },
      'audit.query': {
        events: [
          {
            seq: 1,
            occurredAtMs: Date.now(),
            kind: 'task.progress',
            payload: { swarmId: 'sw-test', memberId: 'm-test', taskId: 't-test', message: 'Running QA' },
          },
        ],
      },
    };
    assert.ok(Object.hasOwn(data, method), method);
    await r.fulfill({ json: { ok: true, result: data[method] } });
  });
  await page.goto(host + '/hq/demo');
  await page.waitForFunction(() => document.querySelector('#aim').textContent.includes('白板'));
  await page.mouse.move(720, 450);
  await page.waitForSelector('#hover:not([hidden])');
  assert.match(await page.innerText('#hover'), /白板/);
  await page.mouse.down();
  await page.mouse.move(750, 450);
  await page.mouse.move(720, 450);
  await page.mouse.up();
  assert.equal(await page.locator('dialog[open]').count(), 0, 'drag back is not a click');
  await page.mouse.move(0,0);
  assert.equal(await page.locator('#floor [data-seat]').count(), 3, 'one teleport marker per member');
  await shot('office');
  await page.locator('[data-seat="1"]').click();
  await page.waitForFunction(
    () =>
      location.pathname.endsWith('/agent/1') &&
      document.querySelector('#aim').textContent.includes('Mika'),
  );
  await shot('desk');
  await page.keyboard.press('f');
  await page.waitForSelector('#record[open]');
  assert.match(await page.innerText('#details'), /实现快捷传送/);
  await page.keyboard.press('Escape');
  await page.click('#floor-board');
  await page.waitForSelector('#record[open]');
  assert.equal(await page.innerText('#title'), '项目白板');
  await page.keyboard.press('Escape');
  await page.keyboard.press('m');
  assert.equal(await page.inputValue('#query'), '');
  await page.fill('#query', 'Nora');
  assert.equal(await page.locator('#results .selected').getAttribute('data-dest'), '/hq/demo/agent/3');
  await page.keyboard.press('Enter');
  assert.equal(new URL(page.url()).pathname, '/hq/demo/agent/3');
  await page.keyboard.press('Alt+ArrowLeft');
  await page.waitForURL('**/demo/board');
  await page.waitForSelector('#record[open]');
  await page.keyboard.press('Escape');
  await page.click('#floor-door');
  const size = page.locator('#demo-size');
  assert.equal(await size.inputValue(), '3');
  const sizes = ['1', '3', '6', '8', '12', '16', '32'];
  assert.deepEqual(await size.locator('option').evaluateAll((opts) => opts.map((o) => o.value)), sizes);
  const checkSize = async (value) => {
    await size.selectOption(value);
    const n = Number(value);
    assert.equal(await page.locator('#floor [data-seat]').count(), n);
    const counts = await page.evaluate(async () => {
      const { Engine } = await import('/hq-engine.js');
      const scene = Engine.LastCreatedScene;
      const tally = (nodes) => [nodes.length, new Set(nodes.map(({ position: p }) => `${p.x},${p.z}`)).size];
      return [
        tally(scene.transformNodes.filter((node) => node.name.startsWith('hq_person_'))),
        tally(scene.meshes.filter((mesh) => mesh.name === 'seat')),
        tally(scene.meshes.filter((mesh) => mesh.name.startsWith('电脑 · '))),
      ];
    });
    assert.deepEqual(counts, [[n, n], [n, n], [n, n]], 'distinct people, seats and monitors');
    await page.locator('#world').focus();
    await page.keyboard.press('Tab');
    assert.equal(await page.locator('#results [data-dest]').count(), n);
    await page.keyboard.press('Escape');
    await page.keyboard.press('m');
    for (const type of ['agent', 'screen'])
      assert.equal(await page.locator(`[data-dest^="/hq/demo/${type}/"]`).count(), n);
    await page.keyboard.press('Escape');
  };
  const checkMap = async () => {
    const clear = await page.locator('#floor-grid button').evaluateAll((buttons) => {
      const boxes = buttons.map((b) => b.getBoundingClientRect());
      return boxes.every((a, i) => a.width && a.height && boxes.slice(i + 1).every((b) =>
        a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top));
    });
    assert.ok(clear, 'floor destinations must not overlap');
  };
  const cameraPosition = () => page.evaluate(async () => {
    const { Engine } = await import('/hq-engine.js');
    return Engine.LastCreatedScene.activeCamera.position.asArray();
  });
  await checkSize('1');
  const entrance = await cameraPosition();
  for (const value of sizes.slice(1)) await checkSize(value);
  await checkMap();
  await shot('office-32');
  await page.click('[data-seat="32"]');
  await page.waitForURL('**/demo/agent/32');
  await page.waitForFunction(() => document.querySelector('#aim').textContent.includes('32'));
  await page.keyboard.press('f');
  await page.waitForSelector('#record[open]');
  assert.match(await page.innerText('#title'), /32/);
  await page.keyboard.press('Escape');
  await page.keyboard.press('m');
  await page.click('[data-dest="/hq/demo/screen/32"]');
  await page.waitForSelector('#record[open]');
  assert.match(await page.innerText('#title'), /32/);
  await page.keyboard.press('Escape');
  await checkSize('1');
  assert.equal(new URL(page.url()).pathname, '/hq/demo');
  assert.deepEqual(await cameraPosition(), entrance, 'removed monitor returns to entrance');
  // Back now targets the removed desk, including its saved 32-person camera pose.
  await page.goBack();
  // goBack resolves at the stale URL, before popstate's replaceState reaches Playwright.
  await page.waitForURL(host + '/hq/demo');
  assert.equal(new URL(page.url()).pathname, '/hq/demo');
  assert.deepEqual(await cameraPosition(), entrance, 'stale history cannot restore a removed desk');
  assert.equal(await page.locator('dialog[open]').count(), 0);
  assert.ok(await page.locator('#manage').isDisabled());
  await page.keyboard.press('c');
  assert.equal(await page.locator('.hq-panel[open]').count(), 0);
  assert.equal(calls, 0, 'demo must not contact Runtime');
  await page.goto(host + '/hq/swarm/sw-test/screen/m-test');
  await page.waitForSelector('#record[open]');
  await page.waitForFunction(() => document.querySelector('#details').textContent.includes('tool.read'));
  assert.match(await page.innerText('#details'), /Running QA/);
  assert.doesNotMatch(await page.innerText('#details'), /PRIVATE/);
  assert.equal(await page.locator('#floor-approval').count(), 1);
  assert.ok(await size.isHidden());
  assert.equal(await page.locator('#floor [data-seat]').count(), 1);
  offline = true;
  await page.waitForFunction(() => document.querySelector('#live').textContent === 'OFFLINE');
  assert.doesNotMatch(await page.innerText('#details'), /工作中/);
  offline = false;
  await page.waitForFunction(() => document.querySelector('#live').textContent.includes('1/1'));
  await page.keyboard.press('Escape');
  await page.keyboard.press('Home');
  await page.waitForURL('**/hq');
  await page.locator('#dock button').first().waitFor();
  await shot('lobby');
  await page.keyboard.press('m');
  await page.click('[data-dest="/hq/ceo"]');
  await page.waitForFunction(() => document.querySelector('#place').textContent.includes('总裁室'));
  await shot('ceo');
  await page.keyboard.press('c');
  const panel = page.locator('.hq-panel[open]');
  const press = name => panel.getByRole('button', { name, exact: true }).click();
  await panel.getByText(/排队 2/).waitFor();
  await press('管理与诊断');
  const checkPanel = async name => {
    await panel.getByText('项目诊断', { exact: true }).waitFor();
    assert.ok(await panel.evaluate(node => {
      const box = node.getBoundingClientRect();
      return box.left >= 0 && box.right <= innerWidth && box.top >= 0 && box.bottom <= innerHeight &&
        node.scrollWidth <= node.clientWidth;
    }), `${name}: management panel must fit without horizontal scrolling`);
    await shot(name);
  };
  await checkPanel('management-desktop');
  await page.setViewportSize({ width: 390, height: 844 });
  await checkPanel('management-mobile');
  await panel.getByLabel('暂停或调整预算原因').fill('维护');
  await press('暂停');
  await panel.getByText(/确认暂停？/).waitFor();
  assert.match(await panel.innerText(), /sw-test/);
  await shot('pause-confirm-mobile');
  await press('返回修改');
  await page.setViewportSize({ width: 1440, height: 900 });
  await press('全部项目');
  await press('新建项目');
  await panel.getByLabel('项目目标').fill('新项目');
  await press('只读预览');
  await press('创建并启动');
  await panel.getByText(/请明确选择权限模式/).waitFor();
  await panel.getByLabel('权限模式').selectOption('guarded');
  await panel.getByLabel('硬预算（元）').fill('5');
  await press('创建并启动');
  await panel.getByText(/确认创建并启动？/).waitFor();
  await page.keyboard.press('Escape');
  assert.equal(new URL(page.url()).pathname, '/hq/ceo');
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(host + '/hq/demo');
  await page.waitForFunction(() => document.querySelector('#live').textContent.includes('DEMO'));
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 390);
  await page.click('#floor-toggle');
  await page.waitForSelector('#floor [data-seat="2"]');
  await shot('mobile');
  await size.click({ trial: true });
  await size.selectOption('32');
  await checkMap();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 390);
  await shot('mobile-32');
  const origin = await cameraPosition();
  await page.tap('[data-seat="32"]');
  await page.waitForURL('**/demo/agent/32');
  assert.ok(await page.locator('#floor-grid').isHidden());
  await page.waitForFunction(() => document.querySelector('#aim').textContent.includes('32'));
  assert.equal(await page.evaluate(() => document.activeElement.id), 'world');
  await page.touchscreen.tap(195,422);
  await page.waitForSelector('#record[open]');
  assert.match(await page.innerText('#title'), /32/);
  await page.tap('#record [data-dismiss]');
  await page.tap('#return-view');
  assert.deepEqual(await cameraPosition(),origin);
  console.log('32 人 390×844 FPS', await page.evaluate(async () => {
    const { Engine } = await import('/hq-engine.js');
    const scene = Engine.LastCreatedScene;
    return new Promise(resolve => {
      let frames = 0;
      const start = performance.now();
      const observer = scene.onAfterRenderObservable.add(() => {
        frames++;
        const elapsed = performance.now() - start;
        if (elapsed < 3000) return;
        scene.onAfterRenderObservable.remove(observer);
        resolve(frames * 1000 / elapsed);
      });
    });
  }));
  assert.deepEqual(errors, []);
  console.log('HQ browser checks passed');
} finally {
  await browser.close();
}
