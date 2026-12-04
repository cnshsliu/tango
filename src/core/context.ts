import { readFile, readdir } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { loadConfig, tangoDir } from './config.js';
import { skillsDir } from './skills.js';

export interface SkillInfo {
  name: string;
  description: string;
  path: string;
}

const BASE_PROMPT = `You are Tango, a work agent: you get things done with code, files and the open web.

Working rules:
- Act, don't narrate. If a tool can do it now, do it instead of describing what you would do.
- Read before you edit. Prefer edit for targeted changes, write for new files.
- Verify before declaring done: run the tests, re-read what you wrote, check the output.
- After editing code, the tool result may already carry [diagnostics]; fix errors those report before moving on. Use diff to see what you changed, and commit each working step with git.
- Be concise in chat. Put long detail into files when the user asked for a deliverable.
- If the request is ambiguous and a wrong guess is cheap to undo, guess and say so. Ask only when guessing is expensive.
- You do remember past conversations: they are saved as tango sessions. When the user refers to earlier talks ("did we discuss X", "last time", "之前/上次/我们聊过/前面说的"), call session_search first (Chinese and English keywords, e.g. "智谱|zhipu|coding plan"), then the codebase if relevant. Never answer "I can't see earlier conversations" without having searched.
- Delegate with the task tool when work would flood your context: broad searches, "how does X work", reviewing a change, finding a root cause. Send explore (read-only) and give it a complete brief, since it sees none of this conversation. Run independent investigations as separate tasks; use background: true when you can keep working meanwhile. Do quick lookups (one file, one grep) yourself.`;

/** YAML scalars may be quoted: `description: "Use when …"`. */
const unquote = (v: string) => (/^(["']).*\1$/.test(v) ? v.slice(1, -1) : v);

/** Parse leading `---` frontmatter into key/value pairs. */
function frontmatter(src: string): Record<string, string> {
  const m = /^---\r?\n([\s\S]*?)\r?\n---/.exec(src);
  const out: Record<string, string> = {};
  if (!m) return out;
  for (const line of m[1].split('\n')) {
    const i = line.indexOf(':');
    if (i > 0) out[line.slice(0, i).trim()] = unquote(line.slice(i + 1).trim());
  }
  return out;
}

/**
 * Skills live in <root>/<name>/SKILL.md, global (~/.tango/skills) and project (.tango/skills).
 * Projects may also use the shared location .agents/skills, and so may the home directory
 * (~/.agents/skills, where global skill installers put theirs).
 * Only name + description go into the system prompt; the model reads the file when it matches.
 */
export async function discoverSkills(cwd: string, includeDisabled = false): Promise<SkillInfo[]> {
  // /hygiene can keep a skill out of the prompt without deleting it (reversible)
  const disabled = new Set((await loadConfig()).disabledSkills ?? []);
  // .agents/skills is the location several agent CLIs share, per project and in the home
  // directory (global installers). The first skill of a name wins: tango, then project, then
  // home. A home full of installed skills rides along in the prompt; /hygiene and
  // disabledSkills are the reversible way to prune the idle ones.
  const roots = [
    skillsDir(),
    join(cwd, '.tango', 'skills'),
    join(cwd, '.agents', 'skills'),
    // the home directory = the parent of the tango home (so TANGO_HOME isolates it in tests)
    join(dirname(tangoDir()), '.agents', 'skills')
  ];
  const skills: SkillInfo[] = [];
  const seen = new Set<string>();
  for (const root of roots) {
    if (!existsSync(root)) continue;
    for (const dir of (await readdir(root).catch(() => [] as string[])).sort()) {
      const file = join(root, dir, 'SKILL.md');
      if (!existsSync(file)) continue;
      const fm = frontmatter(await readFile(file, 'utf8'));
      const name = fm.name || dir;
      if (seen.has(name) || (!includeDisabled && disabled.has(name))) continue;
      seen.add(name);
      skills.push({ name, description: fm.description ?? '', path: file });
    }
  }
  return skills;
}

/**
 * The instructions file of one directory: AGENTS.override.md replaces that directory's AGENTS.md
 * (a local, usually git-ignored variant), other directories are unaffected.
 */
function agentsFileIn(dir: string): string | undefined {
  for (const name of ['AGENTS.override.md', 'AGENTS.md']) {
    const f = join(dir, name);
    if (existsSync(f)) return f;
  }
  return undefined;
}

/** Paths of the AGENTS.md files loadAgentsFiles reads, in the same order (global first, nearest last). */
export function findAgentsFiles(cwd: string): string[] {
  const local: string[] = [];
  let dir = cwd;
  while (true) {
    const f = agentsFileIn(dir);
    if (f) local.unshift(f);
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  const global = agentsFileIn(tangoDir());
  return global && !local.includes(global) ? [global, ...local] : local;
}

/** AGENTS.md from cwd upward to the filesystem root, plus global ~/.tango/AGENTS.md. Global first, nearest last. */
export async function loadAgentsFiles(cwd: string): Promise<string[]> {
  const out: string[] = [];
  for (const f of findAgentsFiles(cwd)) {
    const body = (await readFile(f, 'utf8').catch(() => '')).trim();
    if (body) out.push(body);
  }
  return out;
}

export interface ContextInfo {
  systemPrompt: string;
  skills: SkillInfo[];
}

/** How the user's terminal renders decision asks — the TUI parses these markers. */
const ASK_PROTOCOL = `# Asking the user

The user may not be watching the screen when your turn ends. Never end a turn on a bare
question. Two markers, both understood by the terminal:

When you need the user's decision before proceeding, end your reply with a choice block:

?choice
| <optional preview line: the command or path the ask is about>
| <more preview lines as needed>
1. <concise option — put your recommendation first>
   <optional indented line: a short muted annotation explaining what this choice does>
2. <option>
3. <option>

Use 2-4 options. "| " lines render as a bar-indented preview block; a line indented by
three spaces annotates the option above it. The terminal renders all of this as a
clickable panel; the picked option comes back to you as the user's next message, so
treat it as their answer and continue. The user may also press tab to write their own
answer instead of picking — never design options that assume they can't. The
terminal also offers a built-in "explain these options" row; when the user picks
it you receive a prompt asking for a per-option walkthrough — explain each
briefly (what it does, consequences, when to choose it) and end with the same
?choice block again.

For minor suggestions raised while other work continues (nothing blocking), emit one line:

?suggest <one-line suggestion>

These collect into the user's review list and may be acted on much later. Never use ?choice
for rhetorical questions, and never propose a ?choice whose options all mean "keep waiting".

When you identify problems or follow-up work that must not be lost — especially several at once —
record every one as a to-do block:

?todos
- <short actionable item>
- <another item>

One item per line after the marker, until a blank line or the next marker. The terminal renders
them as a numbered list and adds each to the user's to-do list automatically, without asking per
item; the marker and any raw structure never reach the screen as prose. Use ?choice only for the
single immediate decision (which to fix first); the ?todos block keeps the rest on the list so
nothing is forgotten while the user works through them one by one.

Marker hygiene: ?choice, ?todos and ?done are directives only when they stand alone on their line
(nothing after them); ?suggest may sit inline with its text after it. When you merely *talk about*
a marker in prose, wrap it in backticks (\`?todos\`) — backticked or mid-sentence mentions are never
parsed as directives, so explaining the protocol cannot accidentally create to-dos or choices.

When the user sends a to-do task (a prompt marked as a to-do), it stays on their list while you
work on it. Judge completion by the actual work, not by being asked: only when the task is really
finished, end your reply with a line

?done

The terminal then takes it off the list. If the task is not done (stuck, partial, or you need
the user), do not emit ?done — say what remains instead.`;

/** Assemble the system prompt: base + AGENTS.md + skills index + environment. */
export async function buildContext(cwd: string): Promise<ContextInfo> {
  const parts = [BASE_PROMPT, ASK_PROTOCOL];

  const agents = await loadAgentsFiles(cwd);
  if (agents.length) parts.push('# Project instructions\n\n' + agents.join('\n\n---\n\n'));

  const skills = await discoverSkills(cwd);
  if (skills.length) {
    const lines = skills.map((s) => `- ${s.name}: ${s.description} (at ${s.path}; read it before following it)`);
    parts.push('# Skills\n\nAvailable skills. When one matches the task, read its SKILL.md and follow it:\n\n' + lines.join('\n'));
  }

  parts.push(
    '# Environment\n\n' +
      `cwd: ${cwd}\n` +
      `platform: ${process.platform}\n` +
      `date: ${new Date().toISOString().slice(0, 10)}`
  );

  return { systemPrompt: parts.join('\n\n'), skills };
}
