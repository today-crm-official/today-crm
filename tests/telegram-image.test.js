import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

// Проверяем рабочую стадию коннектора. Наличие tsc и исходников в сборочной стадии ничего не говорит о рабочем образе.
test('Telegram: Dockerfile запускает сборку без загрузчика TypeScript', () => {
  const stages = readFileSync(new URL('../Dockerfile', import.meta.url), 'utf8').split(/^FROM /m);
  const runtime = stages.find(stage => /^\S+ AS telegram\n/.test(stage));
  const build = stages.find(stage => stage.startsWith('dependencies AS telegram-build\n'));
  assert.match(build, /^RUN npm run build:telegram$/m);
  assert.match(
    runtime,
    /^COPY --from=telegram-build .*\/app\/connectors\/telegram\/dist \.?\/?connectors\/telegram\/dist$/m,
  );
  assert.match(runtime, /^COPY .*connectors\/telegram\/\*\.mjs connectors\/telegram\/package\.json /m);
  assert.doesNotMatch(runtime, /^COPY .*connectors\/telegram\/.*\.ts\b/m);
  assert.match(runtime, /^RUN --network=none node --no-experimental-strip-types .*serve\.mjs.*cloud\.mjs/m);
});

test('Команды Telegram загружают исходники без dist, свежую сборку с dist и отклоняют старую', async t => {
  const dir = mkdtempSync(join(realpathSync(tmpdir()), 'telegram-image-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  for (const name of ['runtime.mjs', 'serve.mjs', 'cloud.mjs'])
    copyFileSync(new URL('../connectors/telegram/' + name, import.meta.url), join(dir, name));
  writeFileSync(join(dir, 'package.json'), '{"type":"module"}');
  const run = (name, flags = []) =>
    spawnSync(process.execPath, [...flags, join(dir, name + '.mjs')], { encoding: 'utf8' });
  const entries = { serve: 'main', cloud: 'cloud' };
  for (const [name, fn] of Object.entries(entries)) {
    writeFileSync(join(dir, name + '.ts'), `export async function ${fn}():Promise<void>{console.log('source')}`);
    const source = run(name);
    assert.equal(source.status, 0, source.stderr);
    assert.equal(source.stdout.trim(), 'source');
  }
  mkdirSync(join(dir, 'dist'));
  const { sourceHash } = await import(pathToFileURL(join(dir, 'runtime.mjs')));
  writeFileSync(join(dir, 'dist/sources.sha256'), sourceHash());
  for (const [name, fn] of Object.entries(entries)) {
    writeFileSync(join(dir, 'dist', name + '.js'), `export async function ${fn}(){console.log('built')}`);
    const compiled = run(name, ['--no-experimental-strip-types']);
    assert.equal(compiled.status, 0, compiled.stderr);
    assert.equal(compiled.stdout.trim(), 'built');
  }
  writeFileSync(join(dir, 'cloud.ts'), 'export const changed = true;');
  const stale = run('serve');
  assert.equal(stale.status, 1);
  assert.match(stale.stderr, /npm run build:telegram/);
});
