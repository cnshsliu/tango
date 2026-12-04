import { tmpHome, mockModel, writeModels, serve, say, cleanup } from '../lib.mjs';
export default async () => {
  const m = await mockModel([() => say('one'), () => say('two')]);
  const { home, work } = await tmpHome();
  await writeModels(home, m.port);
  const a = serve(home, work);
  const ha = await a.wait((f) => f.type === 'hello');
  a.send({ id: 1, cmd: 'prompt', text: 'first' });
  await a.wait((f) => f.type === 'result' && f.id === 1);
  await a.close();
  const b = serve(home, work, { TANGO_RESUME: ha.sessionId });
  await b.wait((f) => f.type === 'hello');
  b.send({ id: 2, cmd: 'history' });
  await b.wait((f) => f.type === 'result' && f.id === 2);
  await b.close();
  m.server.close();
  await cleanup(home, work);
  return [a.frames, b.frames];
};
