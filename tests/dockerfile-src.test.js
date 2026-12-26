// Сторож образов: что скриптам образа демо и сборке интерфейса нужно из репозитория, то в Dockerfile и копируется.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative, dirname, resolve } from 'node:path';

const root = new URL('..', import.meta.url).pathname;

// в образ демо (цель demo) кладётся только scripts/: ни src/, ни пакетов npm там нет
test('скрипты образа демо обходятся папкой scripts и модулями Node', () => {
  const scripts = join(root, 'scripts');
  const queue = [
    'public-demo.mjs',
    'reports-window.mjs',
    'seed-reports-demo.mjs',
    'demo-life.mjs',
    'demo-tags.mjs',
    'demo-groups.mjs',
    'demo-comms.mjs',
    'seed-scale.mjs',
    'load/run.mjs',
    'load/cpu-bench.mjs',
  ].map(name => join(scripts, name));
  const seen = new Set(queue);
  while (queue.length) {
    const file = queue.pop();
    const imports = /^(?:import|export)\b[^;'"=]*['"]([^'"]+)['"]|\bimport\(\s*['"]([^'"]+)['"]/gm;
    for (const [, listed, name = listed] of readFileSync(file, 'utf8').matchAll(imports)) {
      if (name.startsWith('node:')) continue;
      const next = resolve(dirname(file), name);
      assert.ok(
        name.startsWith('.') && !relative(scripts, next).startsWith('..'),
        `${relative(root, file)}: ${name} нет в образе демо`,
      );
      if (!seen.has(next)) queue.push(next);
      seen.add(next);
    }
  }
});

// окно отчётов собирается своим файлом vite.embed.config.js со страницей embed-reports.html; в образ они
// не попали, и сборка образа упала в CI. Всё, что читает npm run build из корня, копируется в стадию сборки
test('страницы и настройки сборки из корня копируются в стадию сборки образа', () => {
  const dockerfile = readFileSync(join(root, 'Dockerfile'), 'utf8');
  const copied = dockerfile
    .split('\n')
    .filter(line => /^COPY (?!--from)/.test(line))
    .flatMap(line => line.split(/\s+/).slice(1, -1));
  const inputs = [
    'tsconfig.json',
    ...readdirSync(root).filter(name => /\.html$/.test(name) || /^vite.*\.config\.[jt]s$/.test(name)),
  ];
  for (const name of inputs) assert.ok(copied.includes(name), `${name} нет в COPY Dockerfile`);
});
