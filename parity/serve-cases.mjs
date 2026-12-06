// Cases for parity/serve-cmds.mjs: { name, cmds: [cmd | ({home,work,frames}) => cmd], setup?, env?, model?, scripts?, inspect? }
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { say } from './lib.mjs';

const each = (name, list) => list.map((c) => ({ cmd: name, ...c }));

export const CASES = [
  {
    name: 'settings',
    cmds: [
      ...each('set_theme', [{ theme: 'light' }, { theme: 'bad' }, {}]),
      ...each('set_clipboard', [{ clipboard: 'osc52' }, { clipboard: 3 }]),
      ...each('set_nvim_viewer', [{ mode: 'internal' }, { mode: 'x' }]),
      ...each('set_bubble', [{ bubble: false }, { bubble: 'no' }, {}]),
      ...each('set_bubble_fill', [{ fill: true }, { fill: 1 }]),
      ...each('set_animations', [{ animations: false }, { animations: null }]),
      ...each('set_ascii', [{ ascii: true }, { ascii: [1, 2] }]),
      ...each('set_mouse', [{ mouse: false }, { mouse: {} }]),
      ...each('set_snapshot_ask', [{ snapshotAsk: false }, { snapshotAsk: 'x' }]),
      ...each('set_language', [{ language: 'en_US.UTF-8' }, { language: 'fr' }, { language: 'AUTO' }, { language: 'zh-CN' }]),
      ...each('set_statusline', [{ template: '{model}' }, { template: 'plain' }, { template: null }]),
      ...each('set_autocompact', [{ value: 'off' }, { value: 0.5 }, { value: 50 }, { value: '60%' }, { value: '0.4' }, { value: 'x' }, { value: 101 }, { value: 2.5 }]),
      { cmd: 'status' }
    ]
  },
  {
    name: 'config-trust',
    setup: async ({ work }) => {
      await mkdir(join(work, '.tango'), { recursive: true });
      await writeFile(join(work, '.tango', 'config.json'), JSON.stringify({ permissions: { allow: ['bash:ls'] }, theme: 'dark' }));
    },
    cmds: [
      { cmd: 'config_show' },
      { cmd: 'trust_status' },
      { cmd: 'set_trust', trusted: 'yes' },
      { cmd: 'set_trust', trusted: true },
      { cmd: 'trust_status' },
      { cmd: 'permissions_list' }
    ]
  },
  {
    name: 'trust-no-project',
    cmds: [{ cmd: 'trust_status' }, { cmd: 'set_trust', trusted: false }, { cmd: 'config_show' }]
  },
  {
    name: 'permissions',
    cmds: [
      { cmd: 'permissions_add', rule: 'bash:git status' },
      { cmd: 'permissions_add', rule: 'nope:' },
      { cmd: 'permissions_add', rule: 'tool:web_fetch' },
      { cmd: 'permissions_list' },
      { cmd: 'permissions_remove', rule: 'bash:git status' },
      { cmd: 'permissions_remove', rule: 'bash:missing' },
      { cmd: 'permissions_list' }
    ]
  },
  {
    name: 'dirs',
    setup: async ({ work }) => mkdir(join(work, 'sub'), { recursive: true }),
    cmds: [
      { cmd: 'pwd' },
      { cmd: 'cd', dir: 'nope' },
      { cmd: 'cd', dir: 'sub' },
      { cmd: 'pwd' },
      { cmd: 'add_dir', dir: '..' },
      { cmd: 'add_dir', dir: 'missing' },
      { cmd: 'cwds' }
    ]
  },
  {
    name: 'queue-goal',
    cmds: [{ cmd: 'queue' }, { cmd: 'goal' }, { cmd: 'goal', text: 'ship it' }, { cmd: 'goal' }, { cmd: 'goal', text: 'off' }, { cmd: 'goal' }]
  },
  {
    name: 'set-mode-plan',
    cmds: [{ cmd: 'set_mode', mode: 'auto' }, { cmd: 'set_mode' }, { cmd: 'set_plan', on: true }, { cmd: 'status' }, { cmd: 'set_plan', on: false }]
  },
  {
    name: 'set-model',
    model: { efforts: ['low', 'high'] },
    cmds: [{ cmd: 'set_model', modelId: 'mock/mock' }, { cmd: 'set_model', modelId: 'mock/mock', effort: 'high' }, { cmd: 'set_model', modelId: 'mock/mock', effort: 'ultra' }, { cmd: 'set_model', modelId: 'zzz-none' }, { cmd: 'status' }]
  },
  {
    name: 'session-reads',
    scripts: [() => say('first answer'), () => say('second answer')],
    cmds: [
      { cmd: 'prompt', text: 'hello world\nsecond line' },
      { cmd: 'prompt', text: 'needle here' },
      { cmd: 'undo' },
      { cmd: 'find', text: 'NEEDLE' },
      { cmd: 'find', text: '' },
      { cmd: 'transcript' },
      { cmd: 'export' },
      { cmd: 'export', format: 'html' },
      { cmd: 'rename', name: '  my name ' },
      { cmd: 'rename', name: ' ' },
      { cmd: 'tree' },
      ({ frames }) => ({ cmd: 'session_preview', session: frames.find((f) => f.type === 'hello').sessionId.slice(0, 8) }),
      { cmd: 'session_preview', session: 'ffffffff' },
      ({ frames }) => ({ cmd: 'session_resolve', session: ' ' + frames.find((f) => f.type === 'hello').sessionId.slice(-12) }),
      { cmd: 'session_resolve', session: 'nope' },
      ({ frames }) => ({ cmd: 'session_rename', session: frames.find((f) => f.type === 'hello').sessionId, name: 'renamed' }),
      { cmd: 'sessions' },
      { cmd: 'usage' },
      { cmd: 'stats' },
      { cmd: 'handoff_list' },
      { cmd: 'handoff_cancel', queueId: '' },
      { cmd: 'handoff_cancel', queueId: 'zz' }
    ],
    inspect: async ({ home }) => {
      const { readdir, readFile } = await import('node:fs/promises');
      const dir = join(home, 'exports');
      const out = {};
      for (const f of (await readdir(dir).catch(() => [])).sort()) out[f.replace(/-[0-9a-f]{8}\./, '-<id>.')] = await readFile(join(dir, f), 'utf8');
      return out;
    }
  }
  ,{
    name: 'agents-mcp-plugins',
    cmds: [
      { cmd: 'agents_show' },
      { cmd: 'agents_set', role: 'boss', model: 'mock/mock' },
      { cmd: 'agents_set', role: 'plan', model: 'nope' },
      { cmd: 'agents_set', role: 'subagent', model: 'mock/mock' },
      { cmd: 'agents_show' },
      { cmd: 'mcp_list' },
      { cmd: 'mcp_add', name: 'zzz' },
      { cmd: 'mcp_add', name: 'DeepWiki' },
      { cmd: 'mcp_add', name: 'deepwiki' },
      { cmd: 'plugins_list' },
      { cmd: 'autorun' },
      { cmd: 'autorun', policy: 'off' },
      { cmd: 'autorun', policy: 'bogus' }
    ]
  },
  {
    name: 'memory-init-presets',
    ignore: ['node'],
    setup: async ({ work, home }) => {
      await writeFile(join(work, 'package.json'), JSON.stringify({ name: 'demo' }));
      await writeFile(join(work, 'Cargo.toml'), '');
      await mkdir(join(work, 'src', 'deep', 'deeper'), { recursive: true });
      await writeFile(join(work, 'src', 'b.ts'), '');
      await writeFile(join(work, 'src', 'A.ts'), '');
      await mkdir(join(home, 'skills', 'alpha'), { recursive: true });
      await writeFile(join(home, 'skills', 'alpha', 'SKILL.md'), '---\nname: alpha\ndescription: the alpha skill\n---\nbody');
    },
    cmds: [
      { cmd: 'memory' },
      { cmd: 'remember', text: '  use pnpm ' },
      { cmd: 'remember', text: 'second' },
      { cmd: 'remember', text: '' },
      { cmd: 'memory' },
      { cmd: 'init' },
      { cmd: 'init' },
      { cmd: 'init', force: true },
      { cmd: 'skills' },
      { cmd: 'preset_list' },
      { cmd: 'preset_save', name: 'b', text: 'second\nline' },
      { cmd: 'preset_save', name: 'A', text: 'first' },
      { cmd: 'preset_save', name: 'a', text: 'lower' },
      { cmd: 'preset_save', name: 'b', text: 'again' },
      { cmd: 'preset_save', name: '', text: 'x' },
      { cmd: 'preset_list' },
      { cmd: 'preset_get', name: 'b' },
      { cmd: 'preset_get', name: 'zz' },
      { cmd: 'preset_get' },
      { cmd: 'hygiene' },
      { cmd: 'hygiene_set', kind: 'skill', name: 'alpha', enabled: false },
      { cmd: 'hygiene_set', kind: 'mcp', name: 'none', enabled: false },
      { cmd: 'hygiene_set', kind: 'x' },
      { cmd: 'hygiene' },
      { cmd: 'hygiene_set', kind: 'skill', name: 'alpha', enabled: true },
      { cmd: 'hygiene_close_all' },
      { cmd: 'version' }
    ],
    inspect: async ({ home, work }) => {
      const { readFile } = await import('node:fs/promises');
      const r = (p) => readFile(p, 'utf8').catch(() => null);
      return { agents: await r(join(work, 'AGENTS.md')), memory: await r(join(home, 'AGENTS.md')), presets: await r(join(home, 'templates.json')) };
    }
  }
  ,{
    name: 'goal-continue',
    scripts: [() => say('worked on it'), () => say('NO'), () => say('more work'), () => say('YES')],
    cmds: [
      { cmd: 'goal', text: 'finish the thing' },
      { cmd: 'prompt', text: 'start' }
    ],
    // the continuation runs async: only the settled sequence is compared
    timeout: 20000,
    settle: (frames) => frames.some((f) => f.type === 'notice' && /目标完成/.test(f.text))
  }
  ,{
    name: 'tools-git-shell',
    env: { TANGO_TEST_LOOP_FLOOR: '1', GIT_AUTHOR_DATE: '2026-01-01T00:00:00Z', GIT_COMMITTER_DATE: '2026-01-01T00:00:00Z' },
    // the loop's first tick races the immediate status reply: keep only results
    keepTypes: ['result'],
    setup: async ({ work }) => {
      const { execFileSync } = await import('node:child_process');
      const env = { ...process.env, GIT_AUTHOR_DATE: '2026-01-01T00:00:00Z', GIT_COMMITTER_DATE: '2026-01-01T00:00:00Z' };
      const g = (...a) => execFileSync('git', ['-C', work, ...a], { stdio: 'ignore', env });
      g('init', '-q', '-b', 'main');
      g('config', 'user.email', 't@t');
      g('config', 'user.name', 't');
      await writeFile(join(work, 'a.txt'), 'one\n');
      g('add', '-A');
      g('commit', '-q', '-m', 'init');
      await writeFile(join(work, 'a.txt'), 'two\n');
    },
    cmds: [
      { cmd: 'diff' },
      { cmd: 'diff', staged: true },
      { cmd: 'git_state' },
      { cmd: 'git_commit', message: '' },
      { cmd: 'git_commit', message: 'second' },
      { cmd: 'git_state' },
      { cmd: 'diff', paths: ['a.txt'] },
      { cmd: 'shell', command: 'echo hi; exit 3' },
      { cmd: 'shell', command: 'echo err 1>&2' },
      { cmd: 'shell', command: 'nonexistent-cmd-xyz' },
      { cmd: 'shell', command: '  ' },
      { cmd: 'context' },
      { cmd: 'snapshot' },
      { cmd: 'snapshot', action: 'prune' },
      { cmd: 'snapshot', action: 'prune', arg: '3d' },
      { cmd: 'snapshot', action: 'prune', arg: 'all' },
      { cmd: 'snapshot', action: 'prune', arg: 'zz' },
      { cmd: 'snapshot', action: 'nuke' },
      { cmd: 'loop', prompt: '', everySec: 30 },
      { cmd: 'loop', prompt: 'tick', everySec: 0.5 },
      { cmd: 'loop', prompt: 'tick', everySec: 'x' },
      { cmd: 'loop', prompt: 'tick', everySec: 60 },
      { cmd: 'loop', off: true },
      { cmd: 'queue' }
    ]
  }
  ,{
    name: 'import-doctor-skill',
    ignoreChecks: ['proxy', 'node', 'runtime'],
    scripts: [() => say('side answer'), () => say('the recap'), () => say('review findings')],
    setup: async ({ work, home }) => {
      await mkdir(join(work, '.claude'), { recursive: true });
      await writeFile(join(work, '.claude', 'settings.json'), JSON.stringify({ permissions: { allow: ['Bash(npm run:*)', 'Bash(git:*)', 'Write(/tmp/**)', 'Edit(src/**)', 'Read', 'Bogus', 'WebFetch(domain:example.com)', 'Bash()', 'Write(*)'] } }));
      await mkdir(join(home, '.grok'), { recursive: true });
      await writeFile(join(home, '.grok', 'settings.json'), JSON.stringify({ permissions: { allow: ['Grep', 'Bash(ls:*)'] } }));
      await mkdir(join(home, '.codex'), { recursive: true });
      await writeFile(join(home, '.codex', 'config.toml'), '[mcp_servers.x]\ncommand = "npx y"\n\n[projects."/a"]\ntrust_level = "trusted"\n\n[shell_environment_policy]\ncommand = "zsh"\n');
      await mkdir(join(work, 'src'), { recursive: true });
      await writeFile(join(work, 'src', 'b.ts'), '');
    },
    cmds: [
      { cmd: 'import', source: 'nope' },
      { cmd: 'import', source: 'claude-code' },
      { cmd: 'import', source: 'grok' },
      { cmd: 'import', source: 'codex' },
      { cmd: 'permissions_list' },
      { cmd: 'doctor' },
      { cmd: 'prompt', text: 'do the thing with files' },
      { cmd: 'btw', text: 'side question' },
      { cmd: 'btw', text: ' ' },
      { cmd: 'recap' },
      { cmd: 'save_skill' },
      { cmd: 'save_skill', arg: 'my flow' },
      { cmd: 'save_skill', arg: 'finish' },
      { cmd: 'save_skill', arg: 'finish my-flow.draft.md' },
      { cmd: 'review', paths: ['src'] },
      { cmd: 'security_review', paths: ['src'] }
    ],
    timeout: 30000
  }
  ,{
    name: 'bg-worktrees',
    scripts: [() => say('parent answer'), () => say('child done: all set')],
    setup: async ({ work }) => {
      const { execFileSync } = await import('node:child_process');
      const g = (...a) => execFileSync('git', ['-C', work, ...a], { stdio: 'ignore' });
      g('init', '-q', '-b', 'main');
      g('config', 'user.email', 't@t');
      g('config', 'user.name', 't');
      await writeFile(join(work, 'a.txt'), 'one\n');
      g('add', '-A');
      g('commit', '-q', '-m', 'init');
    },
    cmds: [
      { cmd: 'worktree_create', name: 'wt-a' },
      { cmd: 'worktree_create', name: 'wt-a' },
      { cmd: 'worktree_list' },
      { cmd: 'worktree_remove', name: 'wt-a' },
      { cmd: 'worktree_remove', name: 'nope' },
      { cmd: 'worktree_merge', name: 'nope' },
      { cmd: 'bg', prompt: ' ' },
      { cmd: 'bg', prompt: 'run in the background', name: 'my bg' },
      { cmd: 'tasks' },
      { cmd: 'stop_task', task: 'no-such' }
    ],
    // wait for the child's write-back (SubagentStop) / TaskCompleted check, bounded
    settle: (frames) => frames.some((f) => f.type === 'notice' && /subagent|bg|⇢|✓/.test(f.text ?? '')),
    timeout: 60000
  }
  ,{
    // session warming: one real turn, then a keep-alive inside the window; the mock's usage
    // (no cacheRead) trips the cache-miss guard, so warming halts after the first one
    name: 'warming',
    scripts: [() => say('real answer'), () => say('OK')],
    setup: async ({ home }) => {
      await writeFile(join(home, 'config.json'), JSON.stringify({ model: 'mock/mock', warming: { interval: 1, duration: 4 } }) + '\n');
    },
    cmds: [{ cmd: 'prompt', text: 'hello' }],
    keepTypes: ['turn_end', 'result'],
    settle: (frames) => frames.filter((f) => f.type === 'turn_end').length >= 2,
    timeout: 12000
  }
];
export { say };
