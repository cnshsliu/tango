// M5 parity: context (system prompt, AGENTS.md, skills), skills drafts, handoff fullTranscript.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync, mkdirSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const root = mkdtempSync(join(tmpdir(), 'tango-ctx-'));
const home = join(root, 'home', '.tango');
mkdirSync(home, { recursive: true });
process.env.TANGO_HOME = home;
const C = await import('../src/core/context.ts');
const S = await import('../src/core/skills.ts');
const H = await import('../src/core/handoff.ts');
const bin = join(ROOT, 'target/debug/tools');
const rust = (tool, input, cwd) => { const r = spawnSync(bin, [], { input: JSON.stringify({ tool, input, cwd }), encoding: "utf8", env: process.env, maxBuffer: 1 << 26 }); try { return JSON.parse(r.stdout.trim()); } catch { return { crash: tool, stderr: r.stderr.slice(0, 300) }; } };
let pass = 0, fail = 0;
const eq = (label, a, b) => {
  const sa = JSON.stringify(a), sb = JSON.stringify(b);
  if (sa === sb) pass++;
  else { fail++; console.log(`MISMATCH ${label}\n TS: ${sa.slice(0, 400)}\n RS: ${sb.slice(0, 400)}`); }
};
const skill = (dir, name, body) => { mkdirSync(join(dir, name), { recursive: true }); writeFileSync(join(dir, name, 'SKILL.md'), body); };
try {
  const proj = join(root, 'work', 'proj');
  const sub = join(proj, 'sub');
  mkdirSync(sub, { recursive: true });
  writeFileSync(join(root, 'work', 'AGENTS.md'), '  parent rules  \n');
  writeFileSync(join(proj, 'AGENTS.md'), 'proj rules');
  writeFileSync(join(proj, 'AGENTS.override.md'), 'override wins');
  writeFileSync(join(sub, 'AGENTS.md'), '   \n');
  writeFileSync(join(home, 'AGENTS.md'), 'global rules');
  skill(join(home, 'skills'), 'alpha', '---\nname: alpha\ndescription: "Use when alpha"\n---\nbody');
  skill(join(home, 'skills'), 'zeta', 'no frontmatter');
  skill(join(proj, '.tango', 'skills'), 'alpha', '---\nname: alpha\ndescription: dup loses\n---');
  skill(join(proj, '.tango', 'skills'), 'beta', '---\r\nname: beta\r\ndescription: \'crlf quoted\'\r\n---\r\n');
  skill(join(proj, '.agents', 'skills'), 'gamma', '---\ndescription: no name: colon inside\nx\n---');
  skill(join(root, 'home', '.agents', 'skills'), 'delta', '---\nname: off\ndescription: disabled one\n---');
  skill(join(root, 'home', '.agents', 'skills'), 'Émoji', '---\nname: 中文技能\ndescription: 中文 描述\n---');
  writeFileSync(join(home, 'config.json'), JSON.stringify({ disabledSkills: ['off'] }));
  for (const src of ['---\na: 1\n---', '---\na: "x\'\n---', "---\nk: 'q'\nk: later\n:bad\n---", 'x---\na:1\n---', '---\n---', '---\na: b\n']) eq('fm ' + src, Object.entries(((s) => { const m = /^---\r?\n([\s\S]*?)\r?\n---/.exec(s); const o = {}; if (m) for (const l of m[1].split('\n')) { const i = l.indexOf(':'); if (i > 0) o[l.slice(0, i).trim()] = /^(["']).*\1$/.test(l.slice(i + 1).trim()) ? l.slice(i + 1).trim().slice(1, -1) : l.slice(i + 1).trim(); } return o; })(src)), rust('frontmatter', { src }, root));
  for (const cwd of [sub, proj, root]) {
    eq('agentsFiles ' + cwd, C.findAgentsFiles(cwd), rust('find_agents_files', {}, cwd));
    eq('loadAgents ' + cwd, await C.loadAgentsFiles(cwd), rust('load_agents_files', {}, cwd));
    eq('skills ' + cwd, await C.discoverSkills(cwd), rust('discover_skills', {}, cwd));
    eq('skills+dis ' + cwd, await C.discoverSkills(cwd, true), rust('discover_skills', { includeDisabled: true }, cwd));
    const ts = await C.buildContext(cwd);
    const date = new Date().toISOString().slice(0, 10);
    eq('buildContext ' + cwd, ts, rust('build_context', { date }, cwd));
  }
  // skills.ts
  for (const n of ['  Hello World  ', 'a__b  c', '中文 技能!!', '---', '', 'Ünïcode_Ω 42', 'x/y\\z', 'ﬁ İ', 'a\u00a0b', '😀 smile', 'हिंदी नाम', 'Ⅻ roman', '①②', 'ǅ'] ) eq('slugify ' + n, S.slugify(n), rust('slugify', { name: n }, root));
  const big = 'y'.repeat(150);
  const msgs = [
    { role: 'user', content: [{ type: 'text', text: '<summary of earlier conversation>\nold stuff' }] },
    { role: 'user', content: [{ type: 'text', text: '  fix   the\n\tbug 😀 ' + 'z'.repeat(500) }] },
    { role: 'assistant', content: [{ type: 'thinking', text: 'hmm' }, { type: 'text', text: 'ok' }, { type: 'tool_call', id: 'a', name: 'bash', input: { command: 'npm   test\n' } }, { type: 'tool_call', id: 'b', name: 'edit', input: { path: 'src/x.ts', old: 'a' } }] },
    { role: 'user', content: [{ type: 'tool_result', toolCallId: 'a', content: [{ type: 'text', text: 'out' }] }] },
    { role: 'assistant', content: [{ type: 'tool_call', id: 'c', name: 'x', input: { n: 1, s: big } }, { type: 'tool_call', id: 'd', name: 'web', input: { url: big + '😀' } }] },
    { role: 'assistant', content: [{ type: 'text', text: 'done' }] },
    { role: 'user', content: [{ type: 'image', mimeType: 'image/png', data: 'AA' }, { type: 'text', text: 'look' }] },
    { role: 'assistant', content: [{ type: 'tool_call', id: 'e', name: 'grep', input: { pattern: '   ', name: 'nm' } }, { type: 'tool_call', id: 'f', name: 'q', input: {} }] }
  ];
  eq('extractSteps', S.extractSteps(msgs), rust('extract_steps', { messages: msgs }, root));
  for (const mt of [40000, 30, 10, 1, 0]) eq('fullTranscript ' + mt, H.fullTranscript(msgs, mt), rust('full_transcript', { messages: msgs, maxTokens: mt }, root));
  eq('fullTranscript empty', H.fullTranscript([]), rust('full_transcript', { messages: [] }, root));
  eq('fullTranscript tools-only', H.fullTranscript([msgs[3]]), rust('full_transcript', { messages: [msgs[3]] }, root));
  // drafts: TS and Rust write into separate homes, then compare files
  const run = async (label, fn) => { try { return await fn(); } catch (e) { return { error: e.message }; } };
  const homes = ['ts', 'rs'].map((k) => { const h = join(root, 'dh-' + k, '.tango'); mkdirSync(h, { recursive: true }); return h; });
  const out = { ts: [], rs: [] };
  const norm = (v, h) => JSON.parse(JSON.stringify(v).split(h).join('<home>'));
  const steps = [
    ['save', { title: 'My Flow', messages: msgs, cwd: '/w' }],
    ['save', { title: 'My Flow', messages: msgs, cwd: '/w' }],
    ['save', { title: '中文 流程', description: '  描述  ', messages: [], cwd: '/w' }],
    ['promote', { draft: 'my-flow.draft.md' }],
    ['list', {}]
  ];
  for (const [k, home2] of [['ts', homes[0]], ['rs', homes[1]]]) {
    process.env.TANGO_HOME = home2;
    const sroot = join(home2, 'skills');
    for (const [op, a] of steps) {
      const r = k === 'ts'
        ? await run(op, () => (op === 'save' ? S.saveDraft(a) : op === 'promote' ? S.promoteDraft(a.draft, sroot) : S.listDrafts()))
        : rust(op === 'save' ? 'save_draft' : op === 'promote' ? 'promote_draft' : 'list_drafts', { ...a, root: sroot }, root);
      out[k].push(norm(r, home2));
    }
    // fill in a description, then promote; also name-derived slug and a path-form draft
    const d = join(home2, 'skill-drafts', 'my-flow.draft.md');
    writeFileSync(d, readFileSync(d, 'utf8').replace(/^description: .*$/m, 'description: Use when flowing'));
    const d2 = join(home2, 'skill-drafts', 'Raw Name.draft.md');
    writeFileSync(d2, '---\ndescription:   real one  \n---\nbody');
    for (const draft of ['my-flow.draft.md', d2, 'my-flow.draft.md', 'missing.draft.md']) {
      const r = k === 'ts' ? await run('p', () => S.promoteDraft(draft, sroot)) : rust('promote_draft', { draft, root: sroot }, root);
      out[k].push(norm(r, home2));
    }
    out[k].push(norm(k === 'ts' ? await S.listDrafts() : rust('list_drafts', {}, root), home2));
    for (const f of ['skills/my-flow/SKILL.md', 'skill-drafts/中文-流程.draft.md']) {
      try { out[k].push(readFileSync(join(home2, f), 'utf8')); } catch (e) { out[k].push('missing ' + f); }
    }
  }
  out.ts.forEach((v, i) => eq('drafts#' + i, v, out.rs[i]));
} finally {
  rmSync(root, { recursive: true, force: true });
}
console.log(`context parity: ${pass}/${pass + fail} match`);
process.exit(fail ? 1 : 0);
