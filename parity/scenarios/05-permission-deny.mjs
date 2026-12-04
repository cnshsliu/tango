import { tmpHome, mockModel, writeModels, serve, toolThen, say, cleanup } from '../lib.mjs';
export default async () => {
  const m = await mockModel([() => toolThen('bash', { command: 'rm -f made.txt' }, 'done'), () => say('done')]);
  const { home, work } = await tmpHome();
  await writeModels(home, m.port);
  const s = serve(home, work);
  await s.wait((f) => f.type === 'hello');
  s.send({ id: 1, cmd: 'prompt', text: 'touch a file' });
  const req = await s.wait((f) => f.type === 'permission_request');
  s.send({ id: 2, cmd: 'permission', request: req.request, allow: false });
  await s.wait((f) => f.type === 'result' && f.id === 1);
  await s.close();
  m.server.close();
  await cleanup(home, work);
  return [s.frames];
};
