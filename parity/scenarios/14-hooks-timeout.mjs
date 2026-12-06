import { tmpHome, mockModel, writeModels, serve, say, cleanup } from '../lib.mjs';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
export default async () => {
  const m = await mockModel([() => say('ok')]);
  const { home, work } = await tmpHome();
  await writeModels(home, m.port);
  await writeFile(join(home, 'config.json'), JSON.stringify({ predictNext: false,
    model: 'mock/mock',
    hooks: { Stop: [{ command: 'node -e "setTimeout(() => {}, 5000)"', timeout: 0.5 }] }
  }));
  const s = serve(home, work);
  await s.wait((f) => f.type === 'hello');
  s.send({ id: 1, cmd: 'prompt', text: 'hello' });
  await s.wait((f) => f.type === 'result' && f.id === 1);
  await s.close();
  m.server.close();
  await cleanup(home, work);
  return [s.frames];
};
