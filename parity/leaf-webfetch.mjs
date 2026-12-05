// M4c④ parity: web_fetch htmlToText + charset decode.
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const WF = await import('../src/core/tools/web-fetch.ts');
const cases = [];
const add = (tool, input, ts) => cases.push({ tool, input, ts });
const pages = [
  '<html><head><title>T &amp; t</title><style>x{}</style></head><body><h1>Head</h1><p>para <b>bold</b></p><ul><li>one</li><li>two</li></ul></body></html>',
  '<body><a href="/rel?q=1">Rel</a> <a href="https://x.y/abs">Abs</a> <a href="#frag">Frag</a> <a href="https://z.w/"><b></b></a></body>',
  '<body><script>var a=1;</script><noscript>n</noscript><!-- c --><p>keep</p><textarea>t</textarea></body>',
  '<body><nav>menu</nav><footer>f</footer><main>' + 'x'.repeat(600) + '<p>inner</p></main><p>outer</p></body>',
  '<body><pre>code\nline</pre><table><tr><td>a</td><td>b</td></tr></table><br><div>d</div></body>',
  '<body><ul><li>-\n</li><li>  </li><li>real</li></ul><p>- \nnext</p></body>',
  '<html><body><h2>Two</h2><h3>Three</h3><blockquote>q</blockquote></body></html>',
  'plain text no tags',
];
for (const html of pages) add('html_to_text', { html, base: 'https://base.example/dir/page' }, WF.htmlToText(html, 'https://base.example/dir/page'));
add('html_to_text', { html: '<a href="/x">L</a>' }, WF.htmlToText('<a href="/x">L</a>'));
const utf8 = Array.from(Buffer.from('héllo 你好', 'utf8'));
const gbk = [0xc4, 0xe3, 0xba, 0xc3];
add('decode_bytes', { bytes: utf8, contentType: 'text/html; charset=utf-8' }, WF.decode(Buffer.from(utf8), 'text/html; charset=utf-8'));
add('decode_bytes', { bytes: gbk, contentType: 'text/html; charset=gb2312' }, WF.decode(Buffer.from(gbk), 'text/html; charset=gb2312'));
add('decode_bytes', { bytes: gbk, contentType: 'text/html' }, WF.decode(Buffer.from(gbk), 'text/html'));
const metaBytes = [...Buffer.from('<meta charset="gbk">'), ...gbk];
add('decode_bytes', { bytes: metaBytes, contentType: '' }, WF.decode(Buffer.from(metaBytes), ''));
add('decode_bytes', { bytes: utf8, contentType: 'text/html; charset=x-unknown' }, WF.decode(Buffer.from(utf8), 'text/html; charset=x-unknown'));
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: ROOT })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  const a = JSON.stringify(c.ts), b = JSON.stringify(got[i] ?? null);
  if (a !== b) { bad++; console.log(`MISMATCH ${c.tool} #${i}\n TS: ${a.slice(0, 300)}\n RS: ${b.slice(0, 300)}`); }
});
console.log(`webfetch parity: ${cases.length - bad} pass, ${bad} fail`);
process.exit(bad ? 1 : 0);
