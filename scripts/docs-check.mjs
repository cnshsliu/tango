#!/usr/bin/env node
/**
 * Docs coverage: everything a user or another agent can touch must be named in the docs.
 * Inventories come from the Rust source — the only implementation since the TS deletion
 * (2026-12-06; the TS version of this script is in the `ts-final` tag). "Documented" means the
 * name appears in backticks (or in a fenced block) in the doc section listed for it. Slash
 * commands are checked by the cargo test `slash_commands_stay_in_sync_with_help_and_docs`;
 * hook-event tests by hook-guard.
 *
 *   node scripts/docs-check.mjs          → prints gaps, exit 1 when any
 *   node scripts/docs-check.mjs --json   → {gaps:[{kind,name,where}]}
 *
 * The inventories are read off the source by pattern (arms of `match name { … }`, `"type": "x"`
 * frames, `cfg["key"]` reads), so they are only as exact as those patterns; the `ts-final`
 * serve command and frame lists were compared against them when this was written.
 */
import { readFileSync, readdirSync, realpathSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
// Run directly? `import.meta.url === file://…argv[1]` never holds on Windows (backslashes, drive
// letter), so real paths are compared.
const isMain = (() => {
  try {
    return realpathSync.native(fileURLToPath(import.meta.url)) === realpathSync.native(process.argv[1]);
  } catch {
    return false;
  }
})();

const root = process.env.DOCS_CHECK_ROOT ?? join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (p) => readFileSync(join(root, p), 'utf8');
const uniq = (xs) => [...new Set(xs)].sort();
const grab = (text, re) => [...text.matchAll(re)].map((m) => m[1]);

/** names that are deliberately undocumented, with the reason */
export const EXEMPT = {
  env: {
    TANGO_TEST_LOOP_FLOOR: 'test-only knob'
  },
  // the system's own, read to detect the terminal or the editor; not configured by tango
  systemEnv: ['EDITOR', 'HOME', 'STY', 'TERM', 'TMUX', 'VISUAL']
};

/** Text of `## title` up to the next `## ` heading (whole file when title is null). */
export function section(md, title) {
  if (!title) return md;
  const start = md.search(new RegExp(`^## ${title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\s*$`, 'm'));
  if (start < 0) return '';
  const rest = md.slice(start + 3);
  const end = rest.search(/^## /m);
  return end < 0 ? rest : rest.slice(0, end);
}

/** `name` in backticks, or a fenced block line that contains it as a word. */
export function mentions(text, name) {
  const esc = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  if (new RegExp('`[^`\\n]*(?<![\\w-])' + esc + '(?![\\w-])[^`\\n]*`').test(text)) return true;
  const fences = text.match(/```[\s\S]*?```/g) ?? [];
  return fences.some((f) => new RegExp('(?<![\\w-])' + esc + '(?![\\w-])').test(f));
}

/**
 * A Rust file without its test modules. `#[cfg(test)] mod x { … }` blocks are cut by brace
 * matching: a regex "to the end of the file" would drop the code after a mid-file test module
 * (serve.rs has one near the top).
 */
export function withoutTests(src) {
  const re = /\n#\[cfg\(test\)\]\nmod [a-z_]+ \{/g;
  let out = '';
  let at = 0;
  let m;
  while ((m = re.exec(src))) {
    if (m.index < at) continue;
    let j = m.index + m[0].length;
    let depth = 1;
    while (j < src.length && depth > 0) {
      const c = src[j++];
      if (c === '{') depth++;
      else if (c === '}') depth--;
    }
    out += src.slice(at, m.index);
    at = j;
  }
  return out + src.slice(at);
}

const rustFile = (p) => withoutTests(read(p));
const rustDir = (dir) =>
  readdirSync(join(root, dir), { recursive: true })
    .map(String)
    .filter((f) => f.endsWith('.rs'))
    .sort()
    .map((f) => rustFile(join(dir, f)))
    .join('\n');

const CORE = 'crates/tango-core/src';

/**
 * Serve command names: the arms of every `match name { … }` / `match cmd["cmd"].as_str()
 * { … }` in serve*.rs whose body handles a
 * `cmd` (listener blocks that dispatch on event names are skipped), plus the `[..].contains(&n)`
 * and `n == "x"` forms and the `const …: &[&str]` lists the dispatcher in serve.rs uses.
 */
export function serveCommands() {
  const names = new Set();
  for (const f of readdirSync(join(root, CORE)).filter((f) => /^serve.*\.rs$/.test(f)).sort()) {
    const s = rustFile(join(CORE, f));
    const re = /^[ \t]*match (?:name(?:\.as_str\(\))?|cmd\["cmd"\]\.as_str\(\)(?:\.unwrap_or\(" "\)|\.unwrap_or\(""\))?) \{\n/gm;
    let m;
    while ((m = re.exec(s))) {
      let i = m.index + m[0].length;
      let depth = 1;
      let j = i;
      while (j < s.length && depth > 0) {
        const c = s[j++];
        if (c === '{') depth++;
        else if (c === '}') depth--;
      }
      const body = s.slice(i, j - 1);
      if (!/\bcmd\b/.test(body)) continue; // an event listener, not a command handler
      for (const a of body.matchAll(/^\s*(?:Some\()?(?:"([a-z_]+)"(?:\s*\|\s*"[a-z_]+")*)(?: if [^=>]*)?\)?\s*=>/gm)) for (const q of a[0].matchAll(/"([a-z_]+)"/g)) names.add(q[1]);
      for (const l of body.matchAll(/\[("[a-z_]+"(?:, "[a-z_]+")*)\]\.contains\(&n\)/g)) for (const q of l[1].matchAll(/"([a-z_]+)"/g)) names.add(q[1]);
      for (const e of body.matchAll(/\bn == "([a-z_]+)"/g)) names.add(e[1]);
    }
  }
  const serve = rustFile(join(CORE, 'serve.rs'));
  for (const c of serve.matchAll(/const [A-Z_]+: &\[&str\] = &\[([^\]]*)\]/g)) for (const q of c[1].matchAll(/"([a-z_]+)"/g)) names.add(q[1]);
  return [...names].sort();
}

/**
 * Serve frames: `"type": "x"` in serve*.rs and host.rs, minus the types of content blocks and
 * schema values nested inside events (not top-level frames).
 */
export function serveFrames() {
  const src = readdirSync(join(root, CORE)).filter((f) => /^serve.*\.rs$/.test(f) || f === 'host.rs').sort().map((f) => rustFile(join(CORE, f))).join('\n');
  // `permission_prompt` is a Notification hook payload's notification_type, not a frame
  const nested = new Set(['string', 'object', 'number', 'boolean', 'array', 'text', 'thinking', 'tool_use', 'tool_call', 'image', 'permission_prompt']);
  return [...new Set(grab(src, /"type": "([a-z_]+)"/g))].filter((t) => !nested.has(t)).sort();
}

/** What the source exposes, by kind: where it must be documented and what is in it. */
export function inventory() {
  const core = rustDir(CORE);
  const tuiRust = rustDir('tui/src');
  const schemas = JSON.parse(read(join(CORE, 'tool_schemas.json')));
  const cli = rustFile(join(CORE, 'cli.rs'));
  const launch = rustFile('tui/src/launch.rs');
  const hooks = read(join(CORE, 'hooks.rs'));
  return [
    { kind: 'tool', doc: 'README.md', section: null, names: schemas.map((t) => t.name) },
    // tango's own flags, as the two arg parsers quote them
    { kind: 'cli flag', doc: 'README.md', section: 'CLI', names: [...grab(cli, /'(--[a-z][a-z-]*)'/g), ...grab(cli, /"(--[a-z][a-z-]*)"/g), ...grab(launch, /"(--[a-z][a-z-]*)"/g)] },
    // `"task"`-style first arguments the CLI and the launcher take
    { kind: 'cli subcommand', doc: 'README.md', section: 'CLI', names: [...grab(cli, /Some\(&"([a-z-]+)"\) => a\./g), ...grab(launch, /Some\(&"([a-z-]+)"\) =>/g)] },
    // keys read from ~/.tango/config.json (`cfg["key"]` in the core)
    { kind: 'config key', doc: 'README.md', section: 'Config', names: grab(core, /\bcfg\["([a-zA-Z]+)"\]/g) },
    { kind: 'serve command', doc: 'README.md', section: 'Serve protocol (the UI seam)', names: serveCommands() },
    { kind: 'serve frame', doc: 'README.md', section: 'Serve protocol (the UI seam)', names: serveFrames() },
    { kind: 'env var', doc: 'README.md', section: null, names: grab(core + tuiRust, /env::(?:var|var_os)\("([A-Z][A-Z0-9_]+)"/g).filter((n) => !EXEMPT.env[n] && !EXEMPT.systemEnv.includes(n)) },
    { kind: 'hook event', doc: 'README.md', section: 'Hooks', names: grab(hooks, /HOOK_EVENTS: &\[&str\] = &\[([^\]]*)\]/g).flatMap((s) => grab(s, /"([A-Za-z]+)"/g)) },
    { kind: 'key action', doc: 'README.md', section: null, names: grab(read('tui/src/keys.rs'), /Action::[A-Za-z]+ => "([a-zA-Z]+)"/g) }
  ].map((k) => ({ ...k, names: uniq(k.names) }));
}

/** Config keys the README's table names that the Rust source never mentions: documentation of something gone. */
export function staleConfigKeys() {
  const src = rustDir(CORE) + rustDir('tui/src');
  return grab(section(read('README.md'), 'Config'), /^\| `([a-zA-Z]+)` \|/gm).filter((k) => !src.includes('"' + k + '"'));
}

export function gaps() {
  const docs = new Map();
  const out = [];
  for (const k of inventory()) {
    if (!docs.has(k.doc)) docs.set(k.doc, read(k.doc));
    const text = section(docs.get(k.doc), k.section);
    const where = k.section ? `${k.doc} "## ${k.section}"` : k.doc;
    for (const name of k.names) if (!mentions(text, name)) out.push({ kind: k.kind, name, where });
  }
  for (const name of staleConfigKeys()) out.push({ kind: 'stale config key', name, where: 'README.md "## Config"' });
  return out;
}

if (isMain) {
  const found = gaps();
  if (process.argv.includes('--json')) console.log(JSON.stringify({ gaps: found }));
  else if (!found.length) console.log('docs coverage ok');
  else {
    console.log(`docs coverage: ${found.length} undocumented`);
    for (const g of found) console.log(`  ${g.kind.padEnd(18)} ${g.name.padEnd(22)} → ${g.where}`);
  }
  process.exitCode = found.length ? 1 : 0;
}
