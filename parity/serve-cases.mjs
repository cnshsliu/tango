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
      return { agents: await r(join(work, 'AGENTS.md')), memory: await r(join(home, 'AGENTS.md')), presets: await r(join(home, 'presets.json')) };
    }
  }
  ,{
    name: 'goal-continue',
    scripts: [() => say('worked on it'), () => say('NO'), () => say('more work'), () => say('YES')],
    cmds: [
      { cmd: 'goal', text: 'finish the thing' },
      { cmd: 'prompt', text: 'start' },
      { cmd: 'queue' }
    ],
    timeout: 20000,
    settle: (frames) => frames.some((f) => f.type === 'notice' && /目标完成/.test(f.text))
  }
];
export { say };
