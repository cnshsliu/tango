// Writes crates/tango-core/src/tool_schemas.json from the TS tool registry (the single source of
// truth for names, descriptions and input schemas; the Rust serve includes it). `--check` fails
// when the file is stale. The task tool is left out: its description depends on the sub-agents.
import { writeFileSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
const ROOT = new URL('..', import.meta.url).pathname;
const { buildTools } = await import(join(ROOT, 'src/host.ts'));
const out = JSON.stringify(buildTools().schemas(), null, 2) + '\n';
const file = join(ROOT, 'crates/tango-core/src/tool_schemas.json');
if (process.argv.includes('--check')) {
  if (readFileSync(file, 'utf8') !== out) {
    console.error('tool_schemas.json is stale: run node --import tsx scripts/gen-tool-schemas.mjs');
    process.exit(1);
  }
  console.log('tool schemas: up to date');
} else {
  writeFileSync(file, out);
  console.log('wrote', file);
}
