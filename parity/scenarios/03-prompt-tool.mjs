import { tmpHome, mockModel, writeModels, serve, toolThen, say, cleanup } from '../lib.mjs';
export default async () => {
  const m = await mockModel([() => toolThen('bash', { command: 'echo hi' }, 'done'), () => say('done')]);
  const { home, work } = await tmpHome();
  await writeModels(home, m.port);
  const s = serve(home, work, { TANGO_MODE: 'auto' });
  await s.wait((f) => f.type === 'hello');
  s.send({ id: 1, cmd: 'prompt', text: 'run echo' });
  await s.wait((f) => f.type === 'result' && f.id === 1);
  await s.close();
  m.server.close();
  await cleanup(home, work);
  return [s.frames];
};
