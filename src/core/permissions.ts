import { isAbsolute, relative, resolve, sep } from 'node:path';
import { installCommand, serverFor } from './lsp.js';
import type { EventBus } from './events.js';
import { writesWorkspace, type ToolCallBlock } from './types.js';

/**
 * - confirm: reads pass; every change asks first — file writes and every bash command
 *   (每步确认; zcode's 变更前确认 "改文件前先问我", extended to commands)
 * - ask: reads always pass; writes inside cwd pass; risky bash and writes outside cwd ask first
 * - auto: everything passes (user opted in with --yes, after the risk acknowledgement)
 * - readonly: reads pass; writes and bash are blocked
 */
export type PermissionMode = 'confirm' | 'ask' | 'auto' | 'readonly';

export type Decision = { action: 'allow' } | { action: 'ask'; reason: string } | { action: 'deny'; reason: string };

export const READ_TOOLS = new Set(['read', 'grep', 'find', 'ls', 'web_search', 'web_fetch', 'office_read', 'diff', 'session_search', 'process_logs', 'process_list', 'schedule_list', 'lsp']);
const WRITE_TOOLS = new Set(['write', 'edit', 'office_write']);

/** Commands that delete, rewrite history, publish, escalate, or run fetched code. */
const RISKY_BASH: [RegExp, string][] = [
  [/(^|[\s;&|(])rm\s/, 'deletes files'],
  [/(^|[\s;&|(])rmdir\s/, 'deletes directories'],
  [/(^|[\s;&|(])(mv|truncate|shred|dd|mkfs\S*)\s/, 'moves or overwrites data'],
  [/(^|[\s;&|(])sudo\s/, 'runs as root'],
  [/(^|[\s;&|(])(chmod|chown)\s/, 'changes permissions'],
  [/(^|[\s;&|(])(kill|pkill|killall)\s/, 'kills processes'],
  [/git\s+push/, 'publishes to a remote'],
  [/git\s+reset\s+--hard/, 'discards uncommitted work'],
  [/git\s+(clean|checkout\s+--|restore)\b/, 'discards local changes'],
  [/git\s+branch\s+-D/, 'deletes a branch'],
  [/git\s+checkout\s+(\.(\s|$)|-f\b|--force\b)|git\s+switch\s+.*(-f\b|--force\b|--discard-changes)/, 'discards local changes'],
  [/git\s+stash\s+(drop|clear)\b/, 'deletes stashed work'],
  [/git\s+worktree\s+remove\b/, 'deletes a worktree'],
  [/(^|[\s;&|(])find\s.*\s(-delete\b|-exec(dir)?\s+rm\b)/, 'deletes files'],
  [/(^|[\s;&|(])rsync\s.*--delete/, 'deletes files at the destination'],
  [/(docker|podman)\s+(\S+\s+)?prune\b/, 'deletes containers, images or volumes'],
  [/(npm|pnpm|yarn)\s+publish/, 'publishes a package'],
  [/(curl|wget)[^|]*\|\s*(ba|z)?sh/, 'runs a downloaded script'],
  // /dev/null is the universal sink — redirecting there is never a system write.
  // Raw devices (of=/dev/sda, > /dev/disk…) are the real danger.
  [/>\s*\/(etc|usr|bin|System)\//, 'writes to a system path'],
  [/>\s*\/dev\/(?!null\b)\S*/, 'writes to a device'],
  [/of=\/dev\/(?!null\b)\S*/, 'writes to a raw device'],
  // PowerShell and cmd, the shells behind the same tool on Windows (`rm`, `rmdir`, `mv` and
  // the git lines above already cover their aliases; `git push` is `git push` everywhere)
  [/(^|[\s;&|({.])(Remove-Item|ri|del|erase|rd|Remove-ItemProperty)\b/, 'deletes files'],
  [/(^|[\s;&|({.])(Move-Item|Clear-RecycleBin)\b/, 'deletes or moves files'],
  [/(^|[\s;&|({.])(Format-Volume|Clear-Disk|Initialize-Disk|diskpart)\b/, 'erases a disk'],
  [/(^|[\s;&|({.])(Stop-Process|spps?|taskkill|Stop-Computer|Restart-Computer|shutdown)\b/, 'stops processes or the machine'],
  [/(^|[\s;&|({.])(Set-ExecutionPolicy|Set-Acl|icacls|takeown|Set-ItemProperty|Set-MpPreference)\b/, 'changes system or security settings'],
  [/(^|[\s;&|({.])reg(\.exe)?\s+(delete|add|import|restore|unload)\b/, 'edits the registry'],
  [/(^|[\s;&|({.])(Start-Process|Start)\b[^|\n]*-Verb\s+RunAs|(^|[\s;&|({.])(gsudo|runas)\b/, 'runs with elevated rights'],
  [/(Invoke-WebRequest|iwr|Invoke-RestMethod|irm|curl|wget)[^|\n]*\|\s*(iex|Invoke-Expression)\b/, 'runs downloaded code'],
  [/\biex\s*\([^)]*(DownloadString|DownloadData|DownloadFile|Invoke-WebRequest|iwr|Invoke-RestMethod|irm)\b/, 'runs downloaded code'],
  [/(^|[\s;&|({.])(net\s+(user|localgroup)|New-LocalUser|Set-LocalUser)\b/, 'changes accounts'],
  [/(Set-Content|Out-File|Add-Content)\b[^|\n]*\b(windir|SystemRoot|C:\\Windows)\b/i, 'writes to a system path']
];

/** Drop heredoc payloads from a command: the body is data written to a file,
 * never something the shell executes — risk rules must not scan it. The body runs
 * from the line after `<<WORD` to a line that is exactly WORD (tabs allowed for <<-),
 * wherever that is: commands may follow it. An unterminated body runs to the end. */
export function stripHeredocs(cmd: string): string {
  const lines = cmd.split('\n');
  const out: string[] = [];
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    out.push(line);
    // every <<WORD / <<'WORD' / <<-"WORD" on this line opens a body, in order
    // (<<< is a here-string: no body)
    const words = [...line.matchAll(/(?<!<)<<(?!<)(-?)\s*(['"]?)([\w.-]+)\2/g)].map((m) => ({ dash: m[1] === '-', word: m[3] }));
    for (const { dash, word } of words) {
      while (i + 1 < lines.length) {
        const body = lines[++i];
        if ((dash ? body.replace(/^\t+/, '') : body) === word) break;
      }
    }
  }
  return out.join('\n');
}

export function inside(cwd: string, path: string): boolean {
  const rel = relative(resolve(cwd), resolve(cwd, path));
  return rel === '' || (!rel.startsWith('..') && !isAbsolute(rel));
}

// ---------- persistent allow rules (/permissions, design decision #6) ----------

/** A parsed allow rule: tool:<name> | path:<prefix> | bash:<prefix> */
export type AllowRule =
  | { kind: 'tool'; value: string }
  | { kind: 'path'; value: string }
  | { kind: 'bash'; value: string };

export type ParseResult = { ok: true; rule: AllowRule } | { ok: false; error: string };

export function parseRule(str: string): ParseResult {
  const s = str.trim();
  const m = /^(tool|path|bash):(.*)$/.exec(s);
  if (!m) return { ok: false, error: `rule must be tool:/path:/bash: — got "${s}"` };
  const value = m[2].trim();
  if (!value) return { ok: false, error: `empty prefix in "${s}"` };
  if (m[1] === 'tool') return { ok: true, rule: { kind: 'tool', value } };
  if (m[1] === 'bash') return { ok: true, rule: { kind: 'bash', value } };
  // '..' allowed: a path rule is an explicit user grant, including outside-cwd subtrees
  return { ok: true, rule: { kind: 'path', value: value.replace(/\/$/, '') } };
}

/** Does one rule allow this call? Path and bash match on segment/token boundaries. */
export function ruleMatches(rule: AllowRule, call: ToolCallBlock, cwd: string): boolean {
  const input = (call.input ?? {}) as Record<string, unknown>;
  if (rule.kind === 'tool') return call.name === rule.value;
  if (rule.kind === 'path') {
    if (!WRITE_TOOLS.has(call.name)) return false;
    // the rule prefix resolves against cwd (so ../sibling or absolute paths work too);
    // segment boundary: src matches src/a.ts, never src-evil/
    let target = resolve(cwd, String(input.path ?? ''));
    let prefix = resolve(cwd, rule.value);
    if (process.platform === 'darwin' || process.platform === 'win32') {
      // macOS and Windows filesystems are case-insensitive by default; rules should match like the fs does
      target = target.toLowerCase();
      prefix = prefix.toLowerCase();
    }
    // the platform's separator is the directory boundary (a `\` on Windows)
    return target === prefix || target.startsWith(prefix + sep);
  }
  // bash: the rule covers the leading real command (assignments, keywords and wrappers skipped)
  if (call.name !== 'bash') return false;
  const lead = bashSegments(String(input.command ?? '')).map((s) => bashSegmentRule(s)).find((r): r is string => !!r);
  if (!lead) return false;
  const value = lead.slice('bash:'.length);
  return value === rule.value || value.startsWith(rule.value + ' ');
}

/** Tools whose second word is a subcommand (git branch …, npm publish …). */
const SUBCOMMAND_TOOLS = new Set([
  'git', 'npm', 'pnpm', 'yarn', 'bun', 'npx', 'pip', 'pip3', 'uv', 'brew', 'cargo',
  'go', 'docker', 'kubectl', 'helm', 'apt', 'apt-get', 'dnf', 'yum', 'systemctl',
  'service', 'gh', 'tango'
]);

/** Shell grammar words: they lead a segment but name no command (`do echo x` runs echo). */
const SHELL_KEYWORDS = new Set([
  'for', 'in', 'do', 'done', 'while', 'until', 'if', 'then', 'else', 'elif', 'fi',
  'case', 'esac', 'select', 'function', 'time', '!', '{', '}', '(', ')', '((', '))', '[[', ']]',
  '&' // PowerShell's call operator: `& "C:\tools\x.exe" …` names no command of its own
]);

/** These name no effect of their own. The command after them is the one that matters
 * (`timeout 5 rm x` is `rm`; `nohup rm` must not become safe just because `nohup` was allowed). */
const SIMPLE_WRAPPERS = new Set(['nohup', 'command', 'exec', 'setsid', 'chronic', 'stdbuf']);

const INTERPRETERS = new Set([
  'bash', 'sh', 'zsh', 'dash', 'ksh', 'ash', 'fish', 'pwsh', 'powershell', 'python', 'python3', 'perl', 'ruby', 'node', 'nodejs'
]);

/** Reasons that are about the line (a redirect, a device, a download piped to a shell),
 * not about whichever word happens to be the command. */
const LINE_LEVEL = new Set(['writes to a system path', 'writes to a device', 'writes to a raw device', 'runs a downloaded script', 'runs downloaded code']);

function segmentTokens(seg: string): string[] {
  return seg.replace(/^[({]+/, '').replace(/[)}]+$/, '').split(/\s+/).filter(Boolean);
}

/** How far `toks[i]` (a wrapper) reaches, or null when it is not a wrapper. */
function wrapperSkip(toks: string[], i: number): number | null {
  const t = toks[i];
  if (SIMPLE_WRAPPERS.has(t)) return i + 1;
  if (t === 'env') {
    let j = i + 1;
    while (j < toks.length && (toks[j].startsWith('-') || /^\w+=/.test(toks[j]))) j++;
    return j;
  }
  if (t === 'nice' || t === 'ionice') {
    let j = i + 1;
    while (j < toks.length && toks[j].startsWith('-')) {
      if (toks[j] === '-n' || toks[j] === '-c' || toks[j] === '--adjustment' || toks[j] === '--classdata') j += 2;
      else j++;
    }
    return j;
  }
  if (t === 'timeout') {
    let j = i + 1;
    while (j < toks.length && toks[j].startsWith('-')) {
      if (toks[j] === '--') { j++; break; }
      if (toks[j] === '-k' || toks[j] === '-s' || toks[j] === '--kill-after' || toks[j] === '--signal') j += 2;
      else j++;
    }
    if (j < toks.length && /^[\d.]+[a-z]*$/.test(toks[j])) j++;
    return j;
  }
  return null;
}

/** Index of the program this segment actually runs, after assignments, grammar and wrappers. -1 when there is none. */
function commandIndex(toks: string[]): number {
  let i = 0;
  while (i < toks.length) {
    const t = toks[i];
    const name = t.split('=')[0];
    if (t.includes('=') && name && /^\w+$/.test(name)) { i++; continue; }
    // `for x in a b` / `case $x in`: the whole header is grammar, no command in it
    if (t === 'for' || t === 'select' || t === 'case') return -1;
    if (SHELL_KEYWORDS.has(t) || /^[)}]+$/.test(t)) { i++; continue; }
    if (t.startsWith('-')) { i++; continue; }
    const wrapped = wrapperSkip(toks, i);
    if (wrapped != null) { i = wrapped; continue; }
    if (!/^[\w./~+-][\w./~+@:-]*$/.test(t)) return -1;
    return i;
  }
  return -1;
}

/** Program and arguments of one segment. Empty when the segment is only grammar or a quote fragment. */
function effectiveArgv(seg: string): string[] {
  const toks = segmentTokens(seg);
  const i = commandIndex(toks);
  return i < 0 ? [] : toks.slice(i);
}

/** The rule for one bash command segment: the command word plus its subcommand for
 * known multi-word tools (`git branch -D x` → `bash:git branch`; `rm -rf /tmp` → `bash:rm`).
 * Leading `NAME=value` assignments, shell keywords and wrappers are skipped
 * (`F="a.docx" && python3 …` is python3; `timeout 5 rm x` is rm). */
function bashSegmentRule(seg: string): string | null {
  const argv = effectiveArgv(seg);
  const cmd = argv[0];
  if (!cmd || !/^[\w./~+-][\w./~+@:-]*$/.test(cmd)) return null;
  const sub = SUBCOMMAND_TOOLS.has(cmd) && /^\w[\w.-]*$/.test(argv[1] ?? '') ? ` ${argv[1]}` : '';
  return `bash:${cmd}${sub}`;
}

/** The rules a permission dialog's "a = always allow" saves for a call:
 * - bash: one rule per `; && || |` segment (heredoc bodies dropped, duplicates collapsed)
 *   — `osascript … && rm -f x` saves `bash:osascript` and `bash:rm`. The first rule alone
 *   would leave the risky tail uncovered, so the same command would ask again every time.
 * - write tools: the written file's directory (`path:<dir>`)
 * - anything else: the tool itself (`tool:<name>`)
 * Empty when there is nothing sensible to remember. */
export function suggestRules(call: ToolCallBlock): string[] {
  const name = call.name;
  const input = (call.input ?? {}) as Record<string, unknown>;
  if (name === 'bash') {
    const out: string[] = [];
    for (const seg of bashSegments(String(input.command ?? ''))) {
      for (const r of rulesForSegment(seg)) if (!out.includes(r)) out.push(r);
    }
    return out;
  }
  if (WRITE_TOOLS.has(name)) {
    const path = String(input.path ?? '').trim();
    if (!path) return [];
    const dir = /[/\\][^/\\]*$/.test(path) ? path.replace(/[/\\][^/\\]*$/, '') : '.';
    return [`path:${dir || '/'}`];
  }
  return [`tool:${name}`];
}

/** The first (leading-command) rule "always allow" remembers — `suggestRules(call)[0]`. */
export function suggestRule(call: ToolCallBlock): string | null {
  return suggestRules(call)[0] ?? null;
}

/** Segment a bash command into its ; && || | and newline parts, for tail re-checks.
 * Separators inside '…', "…", `…` or after a backslash are text, not separators
 * (`grep "a|b; c" f` is one segment). An `&` right after `>` belongs to the redirect
 * (`cmd 2>&1` is one segment: it used to leave a stray `1`). Heredoc bodies are dropped first. */
function bashSegments(command: string): string[] {
  const cmd = stripHeredocs(command);
  const out: string[] = [];
  let cur = '';
  let quote: string | null = null;
  for (let i = 0; i < cmd.length; i++) {
    const c = cmd[i];
    if (quote) {
      if (c === '\\' && quote !== "'" && i + 1 < cmd.length) { cur += c + cmd[++i]; continue; }
      if (c === quote) quote = null;
      cur += c;
      continue;
    }
    if (c === '\\' && i + 1 < cmd.length) { cur += c + cmd[++i]; continue; }
    if (c === "'" || c === '"' || c === '`') { quote = c; cur += c; continue; }
    if (c === '&' && cmd[i - 1] === '>') { cur += c; continue; }
    if (c === ';' || c === '|' || c === '&' || c === '\n') { out.push(cur); cur = ''; continue; }
    cur += c;
  }
  out.push(cur);
  return out.map((s) => s.trim()).filter(Boolean);
}

/** `kill -0` / `kill -l` check or list. They send no signal. */
function isSignalProbe(cmd: string, args: string[]): boolean {
  if (cmd !== 'kill' && cmd !== 'pkill' && cmd !== 'killall') return false;
  if (cmd === 'kill' && (args[0] === '-l' || args[0] === '-L')) return true;
  if (args[0] === '-0') return true;
  if ((args[0] === '-s' || args[0] === '-n' || args[0] === '--signal') && args[1] === '0') return true;
  return false;
}

/** A short-option cluster that contains `n` (`-n`, `-nfd`, `-avn`) or an explicit dry-run flag. */
function isDryRun(args: string[]): boolean {
  return args.some((a) => a === '--dry-run' || a === '-n' || /^-[A-Za-z]*n[A-Za-z]*$/.test(a));
}

/** `git -C dir <sub> …` with the global options removed, so risk rules see the subcommand. */
function gitLine(args: string[]): string {
  const rest: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (rest.length === 0 && a.startsWith('-')) {
      if (a === '-C' || a === '-c' || a === '--git-dir' || a === '--work-tree' || a === '--namespace') i++;
      continue;
    }
    rest.push(a);
  }
  return ['git', ...rest].join(' ');
}

/** `git push -n` and `git clean -n` print a plan. They do not publish or delete. */
function gitIsPreview(args: string[]): boolean {
  const parts = gitLine(args).split(/\s+/);
  const sub = parts[1] ?? '';
  if (sub !== 'push' && sub !== 'clean') return false;
  return isDryRun(parts.slice(2));
}

function runsInlineScript(cmd: string, args: string[]): boolean {
  if (cmd === 'eval') return args.length > 0;
  if (!INTERPRETERS.has(cmd)) return false;
  return args.some((a) => a === '-c' || a === '-lc' || a === '--command');
}

/** The script an interpreter runs inline, with quotes removed so `bash -c 'rm x'` reads as `rm x`. */
function inlineBody(seg: string): string | null {
  const flat = seg.replace(/['"`]/g, ' ');
  const argv = effectiveArgv(flat);
  if (!argv.length) return null;
  if (argv[0] === 'eval') return argv.slice(1).join(' ') || null;
  const i = argv.findIndex((a) => a === '-c' || a === '-lc' || a === '--command');
  if (i < 0) return null;
  const body = argv.slice(i + 1).join(' ');
  return body || null;
}

/** Drop liveness probes so an inline script is not flagged for `kill -0` alone. */
function scrubProbes(text: string): string {
  return text
    .replace(/\b(kill|pkill|killall)\s+(-0\b|-s\s+0\b|-n\s+0\b|--signal\s+0\b)/g, ' ')
    .replace(/\bkill\s+-[lL]\b/g, ' ');
}

function riskAtStart(line: string): string | null {
  for (const [re, why] of RISKY_BASH) {
    const m = re.exec(line);
    if (m && m.index === 0) return why;
  }
  return null;
}

function lineLevelRisk(seg: string): string | null {
  for (const [re, why] of RISKY_BASH) {
    if (!LINE_LEVEL.has(why)) continue;
    if (re.test(seg)) return why;
  }
  return null;
}

function riskyAnywhere(text: string): string | null {
  for (const [re, why] of RISKY_BASH) if (re.test(text)) return why;
  return null;
}

/** Risk of the program this segment runs. No recursion: substitutions and `bash -c` are separate. */
function ownRisk(seg: string): string | null {
  const argv = effectiveArgv(seg);
  if (!argv.length) return lineLevelRisk(seg);
  const [cmd, ...args] = argv;
  if (isSignalProbe(cmd, args)) return null;
  if (cmd === 'git' && gitIsPreview(args)) return null;
  if (cmd === 'rsync' && isDryRun(args)) return null;
  return riskAtStart(cmd === 'git' ? gitLine(args) : [cmd, ...args].join(' ')) ?? lineLevelRisk(seg);
}

function valueCovered(value: string, rules: AllowRule[]): boolean {
  return rules.some((r) => r.kind === 'bash' && (value === r.value || value.startsWith(r.value + ' ')));
}

/** Unquoted `$(…)`, backticks, and `<(…)` / `>(…)`. Single quotes hide them. Double quotes do not. */
function substitutionBodies(seg: string): string[] {
  const out: string[] = [];
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < seg.length; i++) {
    const c = seg[i];
    if (quote === "'") {
      if (c === "'") quote = null;
      continue;
    }
    if (quote === '"') {
      if (c === '\\' && i + 1 < seg.length) { i++; continue; }
      if (c === '"') { quote = null; continue; }
    } else {
      if (c === '\\' && i + 1 < seg.length) { i++; continue; }
      if (c === "'") { quote = "'"; continue; }
      if (c === '"') { quote = '"'; continue; }
    }
    const bang = c === '`' || (c === '$' && seg[i + 1] === '(') || (quote !== '"' && (c === '<' || c === '>') && seg[i + 1] === '(');
    if (!bang) continue;
    if (c === '`') {
      let j = i + 1;
      let body = '';
      while (j < seg.length) {
        if (seg[j] === '\\' && j + 1 < seg.length) { body += seg[j + 1]; j += 2; continue; }
        if (seg[j] === '`') break;
        body += seg[j++];
      }
      if (j < seg.length && body.trim()) out.push(body);
      i = j;
      continue;
    }
    let j = i + 2;
    let depth = 1;
    let q: string | null = null;
    let body = '';
    while (j < seg.length && depth > 0) {
      const d = seg[j];
      if (q) {
        body += d;
        if (d === '\\' && q !== "'" && j + 1 < seg.length) { body += seg[++j]; }
        else if (d === q) q = null;
        j++;
        continue;
      }
      if (d === '\\' && j + 1 < seg.length) { body += seg[j + 1]; j += 2; continue; }
      if (d === "'" || d === '"' || d === '`') { q = d; body += d; j++; continue; }
      if (d === '(') depth++;
      if (d === ')') {
        depth--;
        if (depth === 0) break;
      }
      body += d;
      j++;
    }
    if (depth === 0 && body.trim()) out.push(body);
    i = j;
  }
  return out;
}

/** A risky command word that is not itself the program of a segment (`os.system("rm -rf /")`). */
function hiddenHits(text: string): { value: string; why: string }[] {
  const hits: { value: string; why: string }[] = [];
  for (const seg of bashSegments(text)) {
    for (const h of riskyWords(seg)) {
      const cmd = effectiveArgv(seg)[0];
      if (cmd && (h.value === cmd || h.value.startsWith(`${cmd} `)) && !ownRisk(seg)) continue;
      if (!hits.some((x) => x.value === h.value)) hits.push(h);
    }
  }
  return hits;
}

function riskyWords(text: string): { value: string; why: string }[] {
  const hits: { value: string; why: string }[] = [];
  for (const [re, why] of RISKY_BASH) {
    const flags = re.flags.includes('g') ? re.flags : `${re.flags}g`;
    for (const m of text.matchAll(new RegExp(re.source, flags))) {
      const parts = m[0].replace(/^[^\w./~+-]+/, '').trim().split(/\s+/).filter(Boolean);
      const cmd = parts[0];
      if (!cmd) continue;
      const sub = SUBCOMMAND_TOOLS.has(cmd) && /^\w[\w.-]*$/.test(parts[1] ?? '') ? ` ${parts[1]}` : '';
      const value = `${cmd}${sub}`;
      if (!hits.some((h) => h.value === value)) hits.push({ value, why });
    }
  }
  return hits;
}

function scriptRisk(text: string, depth: number): string | null {
  const inners = bashSegments(text);
  for (let i = 0; i < inners.length; i++) {
    const why = segmentRisk(inners[i], depth) ?? (i > 0 ? pipesDownload(inners[i - 1], inners[i]) : null);
    if (why) return why;
  }
  return hiddenHits(text)[0]?.why ?? null;
}

function scriptCovered(text: string, rules: AllowRule[], depth: number): boolean {
  const inners = bashSegments(text);
  for (let i = 0; i < inners.length; i++) {
    const why = segmentRisk(inners[i], depth) ?? (i > 0 ? pipesDownload(inners[i - 1], inners[i]) : null);
    if (why && !segmentCovered(inners[i], rules, depth)) return false;
  }
  return hiddenHits(text).every((h) => valueCovered(h.value, rules));
}

function substitutionRisk(seg: string, depth: number): string | null {
  for (const body of substitutionBodies(scrubProbes(seg))) {
    const why = scriptRisk(body, depth + 1);
    if (why) return why;
  }
  return null;
}

/** Why this one segment is risky, or null when it is safe to run in ask mode. */
function segmentRisk(seg: string, depth = 0): string | null {
  if (depth > 6) return 'runs an inline script';
  // `echo $(rm -rf /)` runs rm. A mention (`echo rm -rf /`) does not.
  const buried = substitutionRisk(seg, depth);
  if (buried) return buried;
  const argv = effectiveArgv(seg);
  if (!argv.length) return lineLevelRisk(seg);
  const [cmd, ...args] = argv;
  // `bash -c 'rm -rf /'` hides the effect in a quoted argument. Judge the script.
  if (runsInlineScript(cmd, args)) {
    const body = inlineBody(scrubProbes(seg));
    if (body == null) return riskyAnywhere(scrubProbes(seg).replace(/['"`]/g, ' ')) ?? 'runs an inline script';
    return scriptRisk(body, depth + 1);
  }
  return ownRisk(seg);
}

/** A bash rule covers this segment when it names the program the segment runs
 * (`bash:rm` covers `timeout 5 rm x` and `do rm x`, not the raw text).
 * An inline script is covered only when each risky program inside it is covered.
 * `bash:bash` does not launder `bash -c 'rm -rf /'`. */
function segmentCovered(seg: string, rules: AllowRule[], depth = 0): boolean {
  if (depth > 6) return false;
  const argv = effectiveArgv(seg);
  if (argv.length && runsInlineScript(argv[0], argv.slice(1))) {
    const body = inlineBody(seg);
    if (body != null && scriptRisk(body, depth + 1)) return scriptCovered(body, rules, depth + 1);
  }
  if (substitutionRisk(seg, depth)) {
    for (const body of substitutionBodies(scrubProbes(seg))) {
      if (scriptRisk(body, depth + 1) && !scriptCovered(body, rules, depth + 1)) return false;
    }
    const own = ownRisk(seg);
    if (own && !valueCovered(bashSegmentRule(seg)?.slice('bash:'.length) ?? '\0', rules)) return false;
    return true;
  }
  const rule = bashSegmentRule(seg);
  if (!rule) return false;
  return valueCovered(rule.slice('bash:'.length), rules);
}

function addRule(out: string[], rule: string | null): void {
  if (rule && !out.includes(rule)) out.push(rule);
}

/** Remember the risky programs inside a script, not the words around them. */
function collectScriptRules(text: string, out: string[]): void {
  const inners = bashSegments(text);
  for (let i = 0; i < inners.length; i++) {
    const why = segmentRisk(inners[i]) ?? (i > 0 ? pipesDownload(inners[i - 1], inners[i]) : null);
    if (!why) continue;
    for (const r of rulesForSegment(inners[i])) addRule(out, r);
  }
  for (const h of hiddenHits(text)) addRule(out, `bash:${h.value}`);
}

/** Rules one segment contributes. An inline script contributes the programs inside it. */
function rulesForSegment(seg: string): string[] {
  const out: string[] = [];
  const argv = effectiveArgv(seg);
  if (argv.length && runsInlineScript(argv[0], argv.slice(1))) {
    const body = inlineBody(seg);
    if (body != null) {
      collectScriptRules(body, out);
      if (out.length) return out;
    }
  }
  addRule(out, bashSegmentRule(seg));
  for (const body of substitutionBodies(scrubProbes(seg))) collectScriptRules(body, out);
  return out;
}

/** A downloader and a shell that the splitter pulled apart (`curl x | sh`, `iwr u | iex`).
 * The reason stays the one RISKY_BASH already names for that pair. */
function pipesDownload(prev: string, seg: string): string | null {
  const joined = `${prev} | ${seg}`;
  for (const [re, why] of RISKY_BASH) {
    if (why !== 'runs a downloaded script' && why !== 'runs downloaded code') continue;
    if (re.test(joined)) return why;
  }
  return null;
}

/** Ask mode allows a shell command when every risky program in it is covered by a rule.
 * Confirm mode still asks, unless a rule covers the leading program and nothing risky is left open.
 * A rule for an earlier program never covers a later risky one. */
function bashDecision(mode: PermissionMode, call: ToolCallBlock, rules?: AllowRule[]): Decision {
  const command = String((call.input as Record<string, unknown>)?.command ?? '');
  const segs = bashSegments(command);
  const list = rules ?? [];
  let earlier = false;
  for (let i = 0; i < segs.length; i++) {
    const seg = segs[i];
    let why = segmentRisk(seg);
    if (!why && i > 0) why = pipesDownload(segs[i - 1], seg);
    if (why && !segmentCovered(seg, list)) {
      const shown = why === 'runs a downloaded script' && i > 0
        ? `${segs[i - 1]} | ${seg}`.replace(/\s+/g, ' ').slice(0, 60)
        : seg.slice(0, 60);
      if (earlier) return { action: 'ask', reason: `rule covers the prefix, but a later command ${why}: ${shown}` };
      return { action: 'ask', reason: why };
    }
    if (segmentCovered(seg, list)) earlier = true;
  }
  if (mode === 'confirm') {
    const lead = segs.find((s) => bashSegmentRule(s));
    if (lead && segmentCovered(lead, list)) return { action: 'allow' };
    return { action: 'ask', reason: '每步确认：每条命令都先问' };
  }
  return { action: 'allow' };
}

export function decide(mode: PermissionMode, call: ToolCallBlock, cwd: string, rules?: AllowRule[], extraDirs?: string[]): Decision {
  // lsp is a read, except op "install", which runs a package manager: always a question (no rule
  // skips it), refused where nobody may change the machine
  if (call.name === 'lsp' && (call.input as Record<string, unknown>)?.op === 'install') {
    if (mode === 'readonly') return { action: 'deny', reason: 'read-only mode' };
    if (mode === 'auto') return { action: 'allow' };
    return { action: 'ask', reason: `installs a language server: ${lspInstallPreview(call)}` };
  }
  if (mode === 'readonly') return readonlyDecision(call);
  if (mode === 'auto' || READ_TOOLS.has(call.name)) return { action: 'allow' };
  // bash is decided per program: a covered `rm` stays allowed after `echo &&` or inside `for`,
  // and a rule for the prefix never smuggles a later program that is still risky.
  if (call.name === 'bash') return bashDecision(mode, call, rules);
  // persistent allow rules never override readonly (checked above), but beat ask.
  if (rules?.some((r) => ruleMatches(r, call, cwd))) return { action: 'allow' };
  return decideBase(mode, call, cwd, extraDirs);
}

/** The command an lsp install call would run, for the permission dialog. */
function lspInstallPreview(call: ToolCallBlock): string {
  const path = String((call.input as Record<string, unknown>)?.path ?? '');
  const def = serverFor(path);
  return (def && installCommand(def)) ?? `(no installer for ${path || 'this file type'})`;
}

function readonlyDecision(call: ToolCallBlock): Decision {
  if (READ_TOOLS.has(call.name)) return { action: 'allow' };
  return { action: 'deny', reason: 'read-only mode' };
}

function decideBase(mode: PermissionMode, call: ToolCallBlock, cwd: string, extraDirs?: string[]): Decision {
  const input = (call.input ?? {}) as Record<string, unknown>;

  if (WRITE_TOOLS.has(call.name)) {
    if (mode === 'readonly') return { action: 'deny', reason: 'read-only mode' };
    const path = String(input.path ?? '');
    if (mode === 'confirm') return { action: 'ask', reason: `每步确认：写入 ${resolve(cwd, path)}` };
    if (inside(cwd, path)) return { action: 'allow' };
    if (extraDirs?.some((d) => inside(d, path))) return { action: 'allow' };
    return { action: 'ask', reason: `writes outside the working directory: ${resolve(cwd, path)}` };
  }

  // process_stop only ever signals processes this tango started (bash background: true)
  if (call.name === 'process_stop') return { action: 'allow' };

  // tools added later default to asking until they declare otherwise
  return mode === 'readonly' ? { action: 'deny', reason: 'read-only mode' } : { action: 'ask', reason: `runs ${call.name}` };
}

/** Return true to allow. Undefined means no one can answer (non-interactive), which denies. */
export type AskFn = (call: ToolCallBlock, reason: string) => Promise<boolean>;

export function installPermissionGate(
  events: EventBus,
  opts: {
    mode: () => PermissionMode;
    cwd: string | (() => string);
    ask?: AskFn;
    rules?: () => AllowRule[];
    extraDirs?: () => string[];
    plan?: () => boolean;
    /** runs before every decision, so rules can follow the config files and the current directory */
    refresh?: () => unknown;
  }
): () => void {
  const cwdNow = () => (typeof opts.cwd === 'function' ? opts.cwd() : opts.cwd);
  return events.on('before_tool', async ({ call, tool }) => {
    // plan mode vetoes ALL write-effect tools before rules can widen anything
    if (opts.plan?.() && writesWorkspace(tool, call.input)) {
      return { block: true, reason: 'plan mode — research only; /plan off to execute' };
    }
    // delegating is not itself an effect: each of the sub-agent's calls passes this gate.
    // Readonly mode still refuses a sub-agent that could write.
    if (call.name === 'task') {
      if (!writesWorkspace(tool, call.input)) return;
      if (opts.mode() === 'readonly') return { block: true, reason: 'read-only mode: only read-only sub-agents (explore)' };
      return;
    }
    await opts.refresh?.();
    const d = decide(opts.mode(), call, cwdNow(), opts.rules?.(), opts.extraDirs?.());
    if (d.action === 'allow') return;
    if (d.action === 'deny') return { block: true, reason: d.reason };
    if (!opts.ask) return { block: true, reason: `${d.reason}; needs confirmation (rerun with --yes to allow)` };
    if (await opts.ask(call, d.reason)) return;
    return { block: true, reason: `user declined (${d.reason})` };
  });
}
