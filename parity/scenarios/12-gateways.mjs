import { tmpHome, mockModel, writeModels, serve, say, cleanup } from '../lib.mjs';
import { createServer } from 'node:http';
export default async () => {
  const m = await mockModel([() => say('ok')]);
  const cat = createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ data: [{ id: 'live-one' }] }));
  });
  await new Promise((r) => cat.listen(0, '127.0.0.1', r));
  const { home, work } = await tmpHome();
  await writeModels(home, m.port);
  const s = serve(home, work, {
    TANGO_GATEWAYS_JSON: JSON.stringify([{ id: 'gw', label: 'gw', baseUrl: `http://127.0.0.1:${cat.address().port}/v1`, keyEnv: 'MOCK_SERVE_KEY' }])
  });
  await s.wait((f) => f.type === 'hello');
  s.send({ id: 1, cmd: 'models' });
  await s.wait((f) => f.type === 'result' && f.id === 1);
  await s.close();
  m.server.close();
  cat.close();
  await cleanup(home, work);
  return [s.frames];
};
