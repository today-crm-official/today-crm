// Образ CRM собирается без Node: программа на Rust, интерфейс и служебные команды (docs/dev/rust-port.md).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const root = new URL('..', import.meta.url).pathname;
const read = path => readFileSync(join(root, path), 'utf8');

const stages = () => read('Dockerfile').split(/^FROM /m);

test('без указания цели собирается CRM без Node и исходников сервера', () => {
  assert.match(stages().at(-1), /^crm\s*$/);
  const crm = stages().find(stage => / AS crm$/m.test(stage.split('\n')[0]));
  assert.match(crm, /^debian:bookworm-slim@sha256:/);
  assert.doesNotMatch(crm, /^COPY .*[ /](?:node_modules|server|scripts|connectors)\b/m);
  // тома прежних установок принадлежат node с номером 1000
  assert.match(crm, /groupadd --gid 1000 node && useradd --uid 1000 --gid node/);
  assert.match(crm, /^USER node$/m);
  assert.match(crm, /^COPY LICENSE NOTICE /m);
  assert.match(crm, /^HEALTHCHECK .*CMD \["today-crm-server", "healthcheck"\]$/m);
  assert.match(crm, /^CMD \["today-crm-server"\]$/m);
});

// Обновлятор выпуска 0.4.1 перезапускает коннектор Telegram на образе CRM: без коннектора внутри он бы пропал
test('публикуется образ с коннектором Telegram', () => {
  assert.match(
    read('.github/workflows/release.yml'),
    /docker build --pull --target bundle .*-t "today-crm:\$ARCH" \.$/m,
  );
  const bundle = stages().find(stage => stage.startsWith('crm AS bundle'));
  assert.match(bundle, /^COPY --from=telegram \/usr\/local\/bin\/node \/usr\/local\/lib\/today-crm\/node$/m);
  assert.match(bundle, /\/app\/connectors \.\/connectors$/m);
  assert.doesNotMatch(bundle, /^(?:CMD|HEALTHCHECK|USER)/m);
});

// Чужой сервер на 1–2 ГБ программу на Rust не соберёт: обычная установка и кнопка «Обновить» берут готовые образы,
// и номер у них — того же выпуска
test('установка и обновление берут образы версии из package.json и ничего не компилируют', () => {
  const { version } = JSON.parse(read('package.json'));
  const images = { 'compose.yaml': 1, 'compose.telegram.yaml': 1, 'compose.git-updates.yaml': 2 };
  for (const [file, count] of Object.entries(images)) {
    const tags = [...read(file).matchAll(/ghcr\.io\/today-crm-official\/today-crm(?:-updater)?:([\w.-]+)/g)];
    assert.deepEqual(
      tags.map(([, tag]) => tag),
      Array(count).fill(version),
      file,
    );
  }
  for (const file of ['compose.yaml', 'compose.telegram.yaml', 'compose.updates.yaml'])
    assert.doesNotMatch(read(file), /^\s+build:/m, file);
  const steps = read('deploy/image/release/Dockerfile').replace(/^#.*\n/gm, '');
  assert.equal(steps, 'ARG RELEASE_IMAGE\nFROM ${RELEASE_IMAGE}\n');
});

// Кнопка «Обновить» у всех ставит последний выпуск ленты: новый попадает туда только после живой проверки
test('новый выпуск не становится последним сам', () => {
  assert.match(read('.github/workflows/release.yml'), /gh release create [^\n]*\\\n\s+--latest=false /);
});

test('выпуск собирает образы для обеих архитектур', () => {
  const release = read('.github/workflows/release.yml');
  assert.match(release, /\{ arch: amd64, runner: ubuntu-24\.04 \}/);
  assert.match(release, /\{ arch: arm64, runner: ubuntu-24\.04-arm \}/);
  assert.match(release, /imagetools create -t "\$2:\$V" "\$2:\$V-amd64" "\$2:\$V-arm64"/);
});

// Обновлятор прежних версий и cron на чужих серверах вызывают скрипты Node внутри контейнера
test('прежние вызовы node и npm в образе CRM попадают в служебные команды', t => {
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-node-shim-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  cpSync(join(root, 'deploy/image/node.sh'), join(dir, 'node'));
  symlinkSync('node', join(dir, 'npm'));
  writeFileSync(join(dir, 'today-crm-server'), '#!/bin/sh\nprintf "%s|" "$@"\n', { mode: 0o755 });
  const run = (name, ...args) => {
    const out = spawnSync(join(dir, name), args, {
      env: { PATH: `${dir}:/usr/bin:/bin` },
      encoding: 'utf8',
      timeout: 5000,
    });
    return out.status === 0 ? out.stdout : { status: out.status, error: out.stderr };
  };
  assert.equal(run('node', 'scripts/backup.mjs', 'create', '/app/backups'), 'backup|create|/app/backups|');
  assert.equal(run('node', '--env-file-if-exists=.env', './scripts/backup.mjs', 'verify', 'a b'), 'backup|verify|a b|');
  assert.equal(run('node', '/app/scripts/contact-phones.mjs', '--apply'), 'contact-phones|--apply|');
  assert.equal(run('node', 'scripts/cloud-account.mjs', 'sessions-end'), 'cloud-account|sessions-end|');
  assert.equal(run('node', 'server/index.js'), '|');
  assert.equal(run('npm', 'run', 'backup'), 'backup|create|');
  assert.equal(run('npm', 'run', 'backup:restore', '--', '/copy'), 'backup|restore|/copy|');
  assert.equal(run('npm', 'start'), '|');
  assert.match(run('node', 'connectors/telegram/serve.mjs').error, /без коннектора Telegram/);
  for (const args of [[], ['-e', '1'], ['scripts/public-demo.mjs']]) {
    const { status, error } = run('node', ...args);
    assert.equal(status, 1);
    assert.match(error, /нет Node/);
  }
  assert.match(run('npm', 'ci').error, /нет npm/);
  // образ с коннектором: настоящий Node достаётся только ему и его проверке здоровья
  const real = join(dir, 'real-node');
  writeFileSync(real, '#!/bin/sh\nprintf "node:%s|" "$@"\n', { mode: 0o755 });
  const shim = read('deploy/image/node.sh').replace('real=/usr/local/lib/today-crm/node', `real=${real}`);
  writeFileSync(join(dir, 'node'), shim, { mode: 0o755 });
  assert.equal(run('node', 'connectors/telegram/serve.mjs'), 'node:connectors/telegram/serve.mjs|');
  assert.equal(run('node', '-e', 'a b'), 'node:-e|node:a b|');
  assert.equal(run('node', 'scripts/backup.mjs', 'create'), 'backup|create|');
  assert.equal(run('node', 'server/index.js'), '|');
});
