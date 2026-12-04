import { tmpHome, mockModel, writeModels, serve, say, cleanup } from '../lib.mjs';
export default async () => {
  const m = await mockModel([() => say('one')]);
  const { home, work } = await tmpHome();
  await writeModels(home, m.port);
  const s = serve(home, work);
  await s.wait((f) => f.type === 'hello');
  s.send({ id: 1, cmd: 'prompt', text: 'first' });
  await s.wait((f) => f.type === 'result' && f.id === 1);
  s.send({ id: 2, cmd: 'fork', name: 'copy' });
  await s.wait((f) => f.type === 'result' && f.id === 2);
  s.send({ id: 3, cmd: 'branch' });
  await s.wait((f) => f.type === 'result' && f.id === 3);
  await s.close();
  m.server.close();
  await cleanup(home, work);
  return [s.frames];
};
