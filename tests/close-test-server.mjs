import { rmSync } from 'node:fs';

// До удаления файлов Windows требует закрыть оба подключения к SQLite.
// Сервер и база могут быть уже закрыты самим тестом.
export async function closeTestServer(server, db, dir) {
  if (server?.listening) {
    await new Promise(done => {
      server.close(done);
      server.closeAllConnections();
    });
  }
  const { stopSearchThread } = await import('../server/search-thread.js');
  await stopSearchThread();
  if (db.open) db.close();
  rmSync(dir, { recursive: true, force: true, maxRetries: 3 });
}
