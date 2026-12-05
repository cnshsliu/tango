// M4c③ parity: web-search pure parts (entities, Bing parse/unwrap, backend pick, formatting).
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const WS = await import('../src/core/tools/web-search.ts');
const cases = [];
const add = (tool, input, ts) => cases.push({ tool, input, ts });
for (const s of ['&nbsp;&lt;&gt;&quot;&apos;&mdash;&hellip;&copy;&yen;', '&#x4F60;&#22909;', '&#20320;&#22909;', '&amp;lt; &unknown; &#xZZ; &#1114111;'])
  add('decode_entities', { s }, WS.decodeEntities(s));
const bingHref = 'https://www.bing.com/ck/a?!&&p=1&u=a1' + Buffer.from('https://example.com/x?q=1').toString('base64url');
for (const href of [bingHref, 'https://example.com/plain', 'https://www.bing.com/ck/a?u=a1!!!', 'not a url']) add('unwrap_bing', { href }, WS.unwrapBing(href));
const html = `<ol><li class="b_algo"><h2><a href="${bingHref}">Title <b>One</b></a></h2><p>Snip &amp; pet</p></li><li class="b_algo"><h2><a href="https://x.y/z">T2</a></h2></li><li class="b_algo">no anchor</li></ol>`;
add('parse_bing', { html }, WS.parseBing(html));
add('format_results', { results: WS.parseBing(html) }, WS.formatResults(WS.parseBing(html)));
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: ROOT })).join('\n'), encoding: 'utf8', env: process.env, maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  const a = JSON.stringify(c.ts), b = JSON.stringify(got[i]);
  if (a !== b) { bad++; console.log(`MISMATCH ${c.tool} ${JSON.stringify(c.input).slice(0, 80)}\n TS: ${a.slice(0, 200)}\n RS: ${b.slice(0, 200)}`); }
});
let pickN = 0;
{
  process.env.TANGO_SEARCH = 'nope';
  const ts = await WS.webSearchTool.execute({ query: 'q' }, { cwd: ROOT, sessionId: 's', callId: 'c', signal: new AbortController().signal });
  const r = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: JSON.stringify({ tool: 'web_search', input: { query: 'q' }, cwd: ROOT }), encoding: 'utf8', env: process.env });
  const g = JSON.parse(r.stdout.trim());
  pickN++;
  if (JSON.stringify({ content: ts.content, isError: !!ts.isError }) !== JSON.stringify({ content: g.content, isError: !!g.isError })) { bad++; console.log('MISMATCH web_search unknown backend'); }
}
for (const v of ['brave', 'bing', 'nope']) {
  process.env.TANGO_SEARCH = v;
  let ts;
  try { ts = { backend: WS.pickBackend().name }; } catch (e) { ts = { error: e.message }; }
  const r = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: JSON.stringify({ tool: 'pick_backend', input: {}, cwd: ROOT }), encoding: 'utf8', env: process.env });
  const g = JSON.parse(r.stdout.trim());
  pickN++;
  if (JSON.stringify(ts) !== JSON.stringify(g)) { bad++; console.log(`MISMATCH pick_backend ${v}\n TS: ${JSON.stringify(ts)}\n RS: ${JSON.stringify(g)}`); }
}
delete process.env.TANGO_SEARCH;
const total = cases.length + pickN;
console.log(`web parity: ${total - bad} pass, ${bad} fail`);
process.exit(bad ? 1 : 0);
