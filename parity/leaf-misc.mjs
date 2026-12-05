// M5 parity: cwds, images, goal verdicts, mcp catalog, checkpoint gate, npm-bin, path resolve in read.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync, mkdirSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const root = mkdtempSync(join(tmpdir(), 'tango-misc-'));
const bin = join(ROOT, 'target/debug/tools');
const rust = (tool, input, cwd = root) => { const r = spawnSync(bin, [], { input: JSON.stringify({ tool, input, cwd }), encoding: 'utf8', env: process.env, maxBuffer: 1 << 26 }); try { return JSON.parse(r.stdout.trim()); } catch { return { crash: tool, stderr: r.stderr.slice(0, 300) }; } };
let pass = 0, fail = 0;
const eq = (label, a, b) => {
  const sa = JSON.stringify(a), sb = JSON.stringify(b);
  if (sa === sb) pass++;
  else { fail++; console.log(`MISMATCH ${label}\n TS: ${sa.slice(0, 400)}\n RS: ${sb.slice(0, 400)}`); }
};
const tryTs = async (fn) => { try { return await fn(); } catch (e) { return { error: e.message }; } };
try {
  const G = await import('../src/core/goal.ts');
  for (const ans of ['YES', 'yes', 'YES.', 'DONE', 'done!', '是', '是，已完成', '已达成', '已完成', '达成', '目标完成', '目标已达成', 'NO', 'NO，尚未完成', 'YES but NOT really', 'YESNO', 'YES中', 'NO中文', '中NO', 'yes, not yet', '', '   ', '剩余 M5/M6 未动', 'Yesterday', 'DONEZO', '  YES  ', '\u00a0YES', 'incomplete YES', 'Nothing', 'not done', '否', '没有完成', 'YES 无法']) eq('goal ' + ans, G.goalAchieved(ans), rust('goal_achieved', { ans }));
  eq('goalPrompt', G.goalPrompt('全量 Rust'), rust('goal_prompt', { text: '全量 Rust' }));
  const MC = await import('../src/core/mcp-catalog.ts');
  eq('mcp catalog', MC.MCP_CATALOG, rust('mcp_catalog', {}));
  const CP = await import('../src/core/checkpoint.ts');
  for (const cfg of [{}, { checkpoint: 'off' }, { checkpoint: 'on' }, { checkpoint: 'OFF' }]) eq('checkpoint ' + JSON.stringify(cfg), CP.checkpointEnabled(cfg), rust('checkpoint_enabled', { cfg }));
  const IM = await import('../src/core/images.ts');
  for (const p of ['a.PNG', 'x.jpeg', 'x.Jpg', 'a.gif', 'b.webp', 'c.bmp', 'noext', '.png', 'dir.png/file']) eq('mime ' + p, IM.imageMimeFor(p) ?? null, rust('image_mime', { path: p }));
  writeFileSync(join(root, 'p.png'), Buffer.from([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4, 5]));
  writeFileSync(join(root, 'big.gif'), Buffer.alloc(10 * 1024 * 1024 + 7));
  mkdirSync(join(root, 'd.png'));
  mkdirSync(join(root, 'sub'));
  for (const paths of [['p.png'], ['sub/../p.png', './p.png'], ['x.bmp'], ['missing.png'], ['d.png'], ['big.gif'], ['p.png', 'x.txt'], []]) eq('images ' + paths, await tryTs(() => IM.loadImages(paths, root)), rust('load_images', { paths }));
  // cwds (TANGO_HOME isolated per side)
  const out = {};
  for (const k of ['ts', 'rs']) {
    process.env.TANGO_HOME = join(root, 'home-' + k, '.tango');
    const CW = await import('../src/core/cwds.ts?' + k);
    const o = (out[k] = []);
    const dirs = [join(root, 'sub'), root, join(root, 'missing'), join(root, 'sub'), ''];
    for (const d of dirs) {
      if (k === 'ts') CW.rememberCwd(d); else rust('remember_cwd', { dir: d });
      o.push(k === 'ts' ? CW.listCwds([root, join(root, 'nope'), join(root, 'sub', '..', 'sub')]) : rust('list_cwds', { extra: [root, join(root, 'nope'), join(root, 'sub', '..', 'sub')] }));
    }
    for (let n = 0; n < 35; n++) { const d = join(root, 'many', String(n)); mkdirSync(d, { recursive: true }); if (k === 'ts') CW.rememberCwd(d); else rust('remember_cwd', { dir: d }); }
    o.push(k === 'ts' ? CW.listCwds() : rust('list_cwds', {}));
    writeFileSync(join(process.env.TANGO_HOME, 'cwds.json'), JSON.stringify([root, 5, null, join(root, 'sub')]));
    o.push(k === 'ts' ? CW.listCwds() : rust('list_cwds', {}));
    writeFileSync(join(process.env.TANGO_HOME, 'cwds.json'), '{"a":1}');
    o.push(k === 'ts' ? CW.listCwds() : rust('list_cwds', {}));
    rmSync(join(root, 'many'), { recursive: true, force: true });
  }
  out.ts.forEach((v, i) => eq('cwds#' + i, v.map((x) => x.split(join(root, 'home-ts')).join('<h>')), out.rs[i].map((x) => x.split(join(root, 'home-rs')).join('<h>'))));
  // npm bin (POSIX shim form)
  if (process.platform !== 'win32') {
    const NB = await import('../src/core/npm-bin.ts');
    mkdirSync(join(root, 'proj', 'node_modules', '.bin'), { recursive: true });
    writeFileSync(join(root, 'proj', 'node_modules', '.bin', 'tsc'), '#!/bin/sh\n');
    for (const name of ['tsc', 'nope']) eq('npmBin ' + name, NB.npmBinCommand(join(root, 'proj'), name) ?? null, rust('npm_bin', { name }, join(root, 'proj')));
  }
  // read tool resolves .. like path.resolve
  const T = await import('../src/core/tools/fs.ts');
  writeFileSync(join(root, 'sub', 'f.txt'), 'hi\n');
  const ctx = { cwd: join(root, 'sub'), sessionId: 's', callId: 'c', signal: new AbortController().signal };
  for (const path of ['../sub/./f.txt', '../p.png', '../nope/../missing.txt']) {
    const ts = await T.readTool.execute({ path }, ctx);
    const rs = rust('read', { path }, join(root, 'sub'));
    eq('read ' + path, { c: ts.content, e: !!ts.isError }, { c: rs.content, e: !!rs.isError });
  }
} finally {
  rmSync(root, { recursive: true, force: true });
}
console.log(`misc parity: ${pass}/${pass + fail} match`);
process.exit(fail ? 1 : 0);
