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
  }
];
export { say };
