// Обновления: раздел CRM (rust/crates/crm-core/src/updates.rs) и обновлятор (deploy/updater/updater.mjs).
// Номера версий и разбор выпуска из ленты проверяют тесты рядом с updates.rs
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, test } from 'node:test';
import { ADMIN_LOGIN, cookieClient, openServer } from './api-harness.mjs';
import {
  execRun,
  interrupted,
  reason,
  replaceUpdater,
  runUpdate,
  setEnv,
  settings,
  settingsProblem,
  updateSelfAfter,
  updateSelfFirst,
} from '../deploy/updater/updater.mjs';

const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
const bump = v =>
  v
    .split('.')
    .map((n, i) => (i === 1 ? Number(n) + 1 : i === 2 ? 0 : n))
    .join('.');

// CRM с такой лентой выпусков и папкой обновлятора; вход — владелец
async function crmWith(env) {
  const { base } = await openServer('updates', { TODAY_CRM_UPDATER_DIR: '', ...env });
  const call = cookieClient(base);
  await call('/setup', 'POST', { name: 'Админ', ...ADMIN_LOGIN });
  return call;
}

test('лента выключена или не https: выпуска нет, обновить нельзя', async () => {
  const off = await crmWith({ TODAY_CRM_UPDATE_FEED: 'off' });
  assert.equal((await off('/updates/check', 'POST', {})).feed, false);
  // обновлятора нет — заявка не принимается
  await off('/updates/install', 'POST', { version: bump(pkg.version) }, 400);
  // облако: версию меняет сервис, компании проверять нечего
  const cloud = await crmWith({ TODAY_CRM_UPDATE_FEED: 'cloud' });
  const managed = await cloud('/updates/check', 'POST', {});
  assert.deepEqual([managed.feed, managed.managed, managed.error], [false, true, '']);
  assert.equal((await off('/updates')).managed, false);
  const plain = await crmWith({ TODAY_CRM_UPDATE_FEED: 'http://plain.example/feed' });
  assert.match((await plain('/updates/check', 'POST', {})).error, /https/);
});

test('лента, красная цифра до открытия раздела и заявка на обновление', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-updates-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const next = bump(pkg.version);
  const feed = join(dir, 'feed.json'),
    shared = join(dir, 'updater');
  writeFileSync(feed, JSON.stringify({ tag_name: `v${next}`, name: 'Выпуск', body: 'Что нового' }));
  const call = await crmWith({ TODAY_CRM_UPDATE_FEED: `file:${feed}`, TODAY_CRM_UPDATER_DIR: shared });
  const check = await call('/updates/check', 'POST', {});
  assert.equal(check.latest.version, next);
  assert.equal(check.available, true);
  assert.equal(check.current.version, pkg.version);
  assert.deepEqual(await call('/updates/badge'), { due: true, available: true, version: next });
  await call('/updates/seen', 'POST', {});
  // раздел открыли: сам он больше не открывается, а значок держится, пока версия не установлена
  assert.deepEqual(await call('/updates/badge'), { due: false, available: true, version: next });

  const install = (version, status) => call('/updates/install', 'POST', { version }, status);
  // обновлятор не запущен (нет пульса)
  mkdirSync(shared);
  await install(next, 503);
  writeFileSync(join(shared, 'heartbeat.json'), JSON.stringify({ at: new Date().toISOString() }));
  await install('9.9.9', 409);
  assert.ok(!existsSync(join(shared, 'request.json')));
  const { request, updater } = await install(`v${next}`, 202);
  assert.deepEqual([request.version, request.from_version, request.requested_by], [next, pkg.version, 'Админ']);
  assert.deepEqual(JSON.parse(readFileSync(join(shared, 'request.json'), 'utf8')), request);
  assert.ok(updater.pending);
  assert.match((await install(next, 409)).error, /уже идёт/);
});

test('.env: значения заменяются или дописываются', () => {
  assert.equal(
    setEnv('A=1\nTODAY_CRM_VERSION=0.3.0\n', { TODAY_CRM_VERSION: '0.4.0', TODAY_CRM_IMAGE: 'r@sha256:1' }),
    'A=1\nTODAY_CRM_VERSION=0.4.0\nTODAY_CRM_IMAGE=r@sha256:1\n',
  );
  assert.equal(setEnv('A=1', { TODAY_CRM_VERSION: '0.4.0' }), 'A=1\nTODAY_CRM_VERSION=0.4.0\n');
});

// Проверка безопасности: подписант — строгое выражение от ^ до $ с экранированными точками
test('обновлятор: настройки подписи проверяются строго', () => {
  const ok = {
    repo: 'ghcr.io/today/today-crm',
    identity:
      '^https://github\\.com/today/today-crm/\\.github/workflows/release\\.yml@refs/tags/v[0-9]+\\.[0-9]+\\.[0-9]+$',
    repository: 'today/today-crm',
  };
  assert.equal(settingsProblem(ok), '');
  assert.match(settingsProblem({ ...ok, identity: 'https://github\\.com/today/.*' }), /\^/);
  assert.match(
    settingsProblem({ ...ok, identity: '^https://github.com/today/today-crm/.github/workflows/release.yml@.*$' }),
    /экранированы/,
  );
  assert.match(settingsProblem({ ...ok, repository: '' }), /COSIGN_REPOSITORY/);
  assert.match(settingsProblem({ ...ok, repo: '' }), /IMAGE_REPO/);
});

// копию делает программа CRM, а в образах до перехода на Rust — скрипт Node: в вызове есть оба варианта
const isBackup = args =>
  args.some(
    arg => arg.includes('exec today-crm-server backup "$@"') && arg.includes('exec node scripts/backup.mjs "$@"'),
  );

// обновлятор с поддельным Docker: какие команды и в каком порядке, откат при неудаче
function fakeDocker({ healthyAfterSwitch = true, cosignOk = true, telegram = false } = {}) {
  const calls = [];
  let switched = 0;
  const files = { '/project/.env': 'TODAY_CRM_VERSION=0.3.0\nTODAY_CRM_IMAGE=ghcr.io/today/today-crm:0.3.0\n' };
  const digest = `ghcr.io/today/today-crm@sha256:${'a'.repeat(64)}`;
  const run = async (cmd, args, options) => {
    calls.push([cmd, ...args].join(' '));
    // compose ищет COMPOSE_FILE (compose.updates.yaml) от текущей папки: команды — из папки проекта
    if (args[0] === 'compose') assert.equal(options?.cwd, args[2]);
    if (cmd === 'cosign') return { code: cosignOk ? 0 : 1, stdout: '', stderr: 'no signatures found' };
    if (isBackup(args) && args.includes('create')) return { code: 0, stdout: '/app/backups/opencrm-1\n' };
    if (args.includes('up')) switched++;
    if (args[0] === 'image')
      return { code: 0, stdout: JSON.stringify(['other/repo@sha256:' + 'b'.repeat(64), digest]) };
    if (args[0] === 'inspect') {
      const ok = files['/project/.env'].includes('0.3.0') ? true : healthyAfterSwitch;
      return { code: 0, stdout: ok ? 'healthy\n' : 'unhealthy\n' };
    }
    if (args.includes('ps')) return { code: 0, stdout: 'abc\n' };
    // compose config: образ CRM — из текущего .env (как подставляет compose); коннектор — на том же образе
    if (args.includes('config') && telegram) {
      const image = /TODAY_CRM_IMAGE=(.*)/.exec(files['/project/.env'])[1];
      const services = { 'today-crm': { image }, telegram: { image }, updater: { image: 'today-crm-updater:x' } };
      return { code: 0, stdout: JSON.stringify({ services }) };
    }
    return { code: 0, stdout: '' };
  };
  const fs = {
    readFile: async path => files[path],
    writeFile: async (path, text) => {
      files[path] = text;
    },
  };
  return { calls, files, run, fs, digest, switched: () => switched };
}
const cfg = {
  ...settings({}),
  repo: 'ghcr.io/today/today-crm',
  identity:
    '^https://github\\.com/today/today-crm/\\.github/workflows/release\\.yml@refs/tags/v[0-9]+\\.[0-9]+\\.[0-9]+$',
  repository: 'today/today-crm',
  healthSeconds: 6,
};
const request = { id: 'r1', version: '0.4.0', from_version: '0.3.0' };
const noSleep = async () => {};

test('обновлятор: копия, образ, подпись, перезапуск, проверка', async () => {
  const docker = fakeDocker();
  const reports = [];
  const result = await runUpdate(request, { cfg, ...docker, sleep: noSleep, report: s => reports.push(s) });
  assert.equal(result.state, 'done');
  assert.deepEqual(
    result.steps.map(s => s.name),
    ['backup', 'download', 'verify', 'switch', 'check'],
  );
  // в .env и в проверку подписи — ровно скачанный digest
  assert.equal(docker.files['/project/.env'], `TODAY_CRM_VERSION=0.4.0\nTODAY_CRM_IMAGE=${docker.digest}\n`);
  assert.match(docker.files['/project/.env.before-update'], /TODAY_CRM_VERSION=0\.3\.0/);
  assert.ok(docker.calls.some(c => c.startsWith('cosign verify') && c.endsWith(docker.digest)));
  assert.ok(docker.calls.some(c => c.includes('--certificate-github-workflow-repository today/today-crm')));
  const order = docker.calls.map(c => c.split(' ').slice(0, 2).join(' '));
  assert.ok(
    order.indexOf('cosign verify') < docker.calls.findIndex(c => c.includes(' up -d')),
    'подпись — до перезапуска',
  );
  assert.ok(reports.length >= 5);
});

test('обновлятор: коннектор Telegram на образе CRM перезапускается вместе с ней, и при откате тоже', async () => {
  const docker = fakeDocker({ telegram: true });
  const done = await runUpdate(request, { cfg, ...docker, sleep: noSleep, report: () => {} });
  assert.equal(done.state, 'done');
  const up = docker.calls.filter(c => c.includes(' up -d'));
  assert.deepEqual(up, ['docker compose --project-directory /project up -d today-crm telegram']);
  // новая версия не поднялась: прежний образ возвращается обоим, обновлятор не трогаем
  const failing = fakeDocker({ telegram: true, healthyAfterSwitch: false });
  const back = await runUpdate(request, { cfg, ...failing, sleep: noSleep, report: () => {} });
  assert.equal(back.state, 'rolled-back');
  const ups = failing.calls.filter(c => c.includes(' up -d'));
  assert.equal(ups.length, 2);
  assert.ok(
    ups.every(c => c.endsWith(' today-crm telegram')),
    ups.join('\n'),
  );
});

test('обновлятор: команда копии работает и в образе Rust, и в прежнем образе Node', async () => {
  const docker = fakeDocker({ healthyAfterSwitch: false });
  let script = '';
  const run = (cmd, args, options) => {
    if (isBackup(args)) script = args.find(arg => arg.includes('backup.mjs'));
    return docker.run(cmd, args, options);
  };
  await runUpdate(request, { cfg, ...docker, run, sleep: noSleep, report: () => {} });
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-backup-command-'));
  try {
    const call = () =>
      execFileSync('/bin/sh', ['-c', script, 'backup', 'replace', '/app/backups/a b'], {
        env: { PATH: dir },
        encoding: 'utf8',
      });
    const program = (name, text) => writeFileSync(join(dir, name), `#!/bin/sh\n${text}\n`, { mode: 0o755 });
    program('node', 'printf "node|%s|%s|%s" "$@"');
    assert.equal(call(), 'node|scripts/backup.mjs|replace|/app/backups/a b');
    program('today-crm-server', 'printf "rust|%s|%s|%s" "$@"');
    assert.equal(call(), 'rust|backup|replace|/app/backups/a b');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

// --- обновлятор меняет сам себя ---
const SELF_ID = `sha256:${'1'.repeat(64)}`;
const NEW_UPDATER = `ghcr.io/today/today-crm-updater@sha256:${'2'.repeat(64)}`;
function fakeSelf({ image = 'ghcr.io/today/today-crm-updater@sha256:old', cosignOk = true, runOk = true } = {}) {
  const calls = [];
  const handed = [];
  const run = async (cmd, args) => {
    calls.push([cmd, ...args].join(' '));
    if (cmd === 'cosign') return { code: cosignOk ? 0 : 1, stdout: '', stderr: 'no signatures found' };
    if (args[0] === 'inspect') return { code: 0, stdout: `updater ${SELF_ID} ${image}\n` };
    if (args[0] === 'image' && args.includes('{{.Id}}')) return { code: 0, stdout: `sha256:${'3'.repeat(64)}\n` };
    if (args[0] === 'image') return { code: 0, stdout: JSON.stringify([NEW_UPDATER]) };
    if (args[0] === 'run') return runOk ? { code: 0, stdout: 'helper1\n' } : { code: 1, stderr: 'нет места' };
    return { code: 0, stdout: '' };
  };
  const fs = { readFile: async () => 'TODAY_CRM_VERSION=0.3.0\n', writeFile: async () => {} };
  const deps = { cfg, run, fs, id: 'me', handOver: async data => handed.push(data), report: () => {} };
  return { calls, handed, deps, run };
}

test('обновлятор: сначала ставит новую версию себя, заявку отдаёт новому обновлятору', async () => {
  const self = fakeSelf();
  assert.equal(await updateSelfFirst(request, self.deps), true);
  assert.deepEqual(self.handed, [{ ...request, updater_checked: true }]);
  const signed = self.calls.findIndex(c => c.startsWith('cosign') && c.endsWith(NEW_UPDATER));
  const helper = self.calls.findIndex(c => c.startsWith('docker run -d --rm'));
  assert.ok(signed >= 0 && helper > signed, 'сначала подпись, потом замена');
  // помощник — на нынешнем образе и без лишних прав
  assert.match(self.calls[helper], new RegExp(`UPDATER_NEW=${NEW_UPDATER} ${SELF_ID} node updater\\.mjs replace$`));
  assert.match(self.calls[helper], /--network none --read-only .*--cap-drop ALL/);
  assert.equal(self.calls.at(-1), 'docker wait helper1');
});

test('обновлятор: второй раз себя не меняет, при сбое ставит CRM прежним кодом', async () => {
  const again = fakeSelf();
  assert.equal(await updateSelfFirst({ ...request, updater_checked: true }, again.deps), false);
  assert.deepEqual(again.calls, []);
  // уже нынешняя версия, старая версия в заявке, плохая подпись — заявка остаётся у нас
  for (const [self, asked] of [
    [fakeSelf({ image: NEW_UPDATER }), request],
    [fakeSelf(), { ...request, version: '0.2.0' }],
    [fakeSelf({ cosignOk: false }), request],
  ]) {
    assert.equal(await updateSelfFirst(asked, self.deps), false);
    assert.deepEqual(self.handed, []);
    assert.ok(!self.calls.some(c => c.startsWith('docker run')));
  }
  // заявку уже отдали, а помощник не запустился: её возьмёт цикл, второй раз сами не ставим
  const stuck = fakeSelf({ runOk: false });
  assert.equal(await updateSelfFirst(request, stuck.deps), true);
  assert.equal(stuck.handed.length, 1);
});

test('обновлятор в режиме git: собирает и меняет себя после CRM', async () => {
  const self = fakeSelf({ image: 'today-crm-updater:local' });
  const git = { ...cfg, mode: 'git' };
  await updateSelfAfter({ cfg: git, version: '0.4.0', run: self.run, id: 'me' });
  assert.equal(self.calls[1], 'docker pull -q ghcr.io/today/today-crm-updater:0.4.0');
  const at = part => self.calls.findIndex(c => c.includes(part));
  assert.ok(at('cosign verify') < at(`docker tag ${SELF_ID} today-crm-updater:before-update`));
  assert.ok(self.calls[at(' build ')].endsWith(` build --build-arg RELEASE_IMAGE=${NEW_UPDATER} updater`));
  assert.ok(self.calls.some(c => c.includes('UPDATER_OLD=today-crm-updater:before-update')));
  // чужая подпись — обновлятор остаётся прежним
  const forged = fakeSelf({ image: 'today-crm-updater:local', cosignOk: false });
  await updateSelfAfter({ cfg: git, version: '0.4.0', run: forged.run, id: 'me' });
  assert.ok(!forged.calls.some(c => c.includes(' build ') || c.startsWith('docker run')));
});

test('помощник: новый обновлятор не ожил — возвращает прежний', async () => {
  const text = 'TODAY_CRM_VERSION=0.3.0\nTODAY_CRM_UPDATER_IMAGE=old\n';
  const replace = async (mode, alive) => {
    const calls = [];
    const file = { text };
    const run = async (cmd, args) => {
      calls.push([cmd, ...args].join(' '));
      const at = new Date(Date.now() + (alive ? 1000 : -60_000)).toISOString();
      return { code: 0, stdout: args.includes('exec') ? JSON.stringify({ at }) : '' };
    };
    const fs = { readFile: async () => file.text, writeFile: async (_path, next) => (file.text = next) };
    const vars = { UPDATER_SERVICE: 'updater', UPDATER_NEW: 'new', UPDATER_OLD: 'keep' };
    const ok = await replaceUpdater({ cfg: { ...cfg, mode }, run, fs, sleep: noSleep, vars });
    return { ok, calls, env: file.text, ups: calls.filter(c => c.includes(' up -d --no-deps --no-build updater')) };
  };
  const good = await replace('image', true);
  assert.ok(good.ok);
  assert.match(good.env, /TODAY_CRM_UPDATER_IMAGE=new/);
  assert.equal(good.ups.length, 1);
  const bad = await replace('image', false);
  assert.ok(!bad.ok);
  assert.equal(bad.env, text);
  assert.equal(bad.ups.length, 2);
  const git = await replace('git', false);
  assert.ok(git.calls.includes('docker tag keep new'));
  assert.equal(git.env, text);
});

test('обновлятор: в тексте ошибки причина, а не предупреждения compose', () => {
  const stderr = 'time="…" level=warning msg="The X variable is not set"\nmanifest unknown\n';
  assert.equal(reason({ stderr, stdout: '' }), 'manifest unknown');
  assert.equal(reason({ stderr: '', stdout: 'no such image\n' }), 'no such image');
});

test('обновлятор: прерванное обновление не блокирует кнопку', () => {
  assert.equal(interrupted(null), null);
  assert.equal(interrupted({ state: 'done' }), null);
  const status = interrupted({ state: 'running', version: '0.4.0', steps: [{ name: 'download', ok: null }] });
  assert.equal(status.state, 'failed');
  assert.equal(status.steps[0].ok, false);
  assert.ok(status.finished_at);
});

test('обновлятор: подпись не подтверждена — CRM не трогаем', async () => {
  const docker = fakeDocker({ cosignOk: false });
  const result = await runUpdate(request, { cfg, ...docker, sleep: noSleep, report: () => {} });
  assert.equal(result.state, 'failed');
  assert.match(result.message, /Подпись/);
  assert.equal(docker.switched(), 0);
  assert.match(docker.files['/project/.env'], /TODAY_CRM_VERSION=0\.3\.0/);
});

test('обновлятор: новая версия не поднялась — откат версии и базы из копии', async () => {
  const docker = fakeDocker({ healthyAfterSwitch: false });
  const result = await runUpdate(request, { cfg, ...docker, sleep: noSleep, report: () => {} });
  assert.equal(result.state, 'rolled-back');
  assert.match(docker.files['/project/.env'], /TODAY_CRM_IMAGE=ghcr\.io\/today\/today-crm:0\.3\.0/);
  assert.ok(docker.calls.some(c => c.endsWith('backup replace /app/backups/opencrm-1')));
});

test('обновлятор: без проверки подписи не обновляет', async () => {
  const docker = fakeDocker();
  const result = await runUpdate(request, {
    cfg: { ...cfg, identity: '' },
    ...docker,
    sleep: noSleep,
    report: () => {},
  });
  assert.equal(result.state, 'failed');
  assert.equal(docker.calls.length, 0);
});

// Проверка безопасности: заявку могут написать в обход CRM — на старую или ту же версию не ставим
test('обновлятор: на старую версию не откатывается', async () => {
  for (const version of ['0.2.9', '0.3.0']) {
    const docker = fakeDocker();
    const result = await runUpdate({ ...request, version }, { cfg, ...docker, sleep: noSleep, report: () => {} });
    assert.equal(result.state, 'failed');
    assert.match(result.message, /не новее/);
    assert.equal(docker.calls.length, 0);
  }
});

test('обновлятор: битая копия — CRM не трогаем', async () => {
  const docker = fakeDocker();
  const run = async (cmd, args, options) =>
    isBackup(args) && args.includes('verify')
      ? { code: 1, stdout: '', stderr: 'Файл копии повреждён' }
      : docker.run(cmd, args, options);
  const result = await runUpdate(request, { cfg, ...docker, run, sleep: noSleep, report: () => {} });
  assert.equal(result.state, 'failed');
  assert.match(result.message, /Копия базы не прошла проверку: Файл копии повреждён/);
  assert.equal(docker.switched(), 0);
  assert.ok(!docker.calls.some(c => c.startsWith('docker pull')), 'новую версию не скачиваем');
});

test('обновлятор: мало места на диске — говорим, сколько нужно, и ничего не начинаем', async () => {
  const MB = 1 << 20;
  const withData = docker => (cmd, args, options) =>
    args.includes('du') ? { code: 0, stdout: `${600 * 1024}\t/app/data\n` } : docker.run(cmd, args, options);
  // данные 600 МБ: копия, место на возврат из неё и гигабайт на образы — 2,2 ГБ
  const low = fakeDocker();
  const stop = await runUpdate(request, {
    ...{ cfg, ...low, run: withData(low), free: async () => 2000 * MB },
    ...{ sleep: noSleep, report: () => {} },
  });
  assert.equal(stop.state, 'failed');
  assert.match(stop.message, /Мало места на диске: свободно 2,0 ГБ, нужно 2,2 ГБ/);
  assert.deepEqual(low.calls, []);
  assert.deepEqual(stop.steps, []);
  // места хватает или узнать его нельзя — обновляем
  for (const free of [
    async () => 3000 * MB,
    async () => {
      throw Error('ENOENT');
    },
  ]) {
    const docker = fakeDocker();
    const deps = { cfg, ...docker, run: withData(docker), free, sleep: noSleep, report: () => {} };
    assert.equal((await runUpdate(request, deps)).state, 'done');
  }
});

test('обновлятор: странный путь копии — стоп', async () => {
  const docker = fakeDocker();
  const run = async (cmd, args, options) =>
    args.includes('create') ? { code: 0, stdout: '/app/backups/../data\n' } : docker.run(cmd, args, options);
  const result = await runUpdate(request, { cfg, ...docker, run, sleep: noSleep, report: () => {} });
  assert.equal(result.state, 'failed');
  assert.match(result.message, /путь копии/);
});

// режим git: настоящий git (клон и «удалённый» репозиторий во временной папке), поддельный Docker
describe('обновлятор в режиме git', () => {
  const sh = (cwd, ...args) => execFileSync('git', args, { cwd, encoding: 'utf8', stdio: 'pipe' }).trim();
  const pkgJson = version => JSON.stringify({ name: 'today-crm', version }, null, 2) + '\n';
  let root;
  function setup({ tagVersion = '0.4.0', pkgVersion = tagVersion } = {}) {
    root = mkdtempSync(join(tmpdir(), 'today-crm-git-update-'));
    const remote = join(root, 'remote.git'),
      work = join(root, 'work'),
      project = join(root, 'project');
    sh(root, 'init', '-q', '--bare', '-b', 'main', remote);
    sh(root, 'clone', '-q', remote, work);
    for (const [k, v] of [
      ['user.email', 't@example.com'],
      ['user.name', 't'],
      ['commit.gpgsign', 'false'],
      ['tag.gpgsign', 'false'],
    ])
      sh(work, 'config', k, v);
    writeFileSync(join(work, 'package.json'), pkgJson('0.3.0'));
    sh(work, 'add', '.');
    sh(work, 'commit', '-q', '-m', '0.3.0');
    sh(work, 'push', '-q', 'origin', 'main');
    sh(root, 'clone', '-q', remote, project);
    // выпуск появился в «GitHub» после установки
    writeFileSync(join(work, 'package.json'), pkgJson(pkgVersion));
    sh(work, 'commit', '-q', '-am', pkgVersion);
    sh(work, 'tag', '-a', `v${tagVersion}`, '-m', `today CRM ${tagVersion}`);
    sh(work, 'push', '-q', 'origin', 'main', `v${tagVersion}`);
    return { project, work, release: sh(work, 'rev-parse', 'HEAD'), installed: sh(project, 'rev-parse', 'HEAD') };
  }
  afterEach(() => rmSync(root, { recursive: true, force: true }));

  const digest = `ghcr.io/today/today-crm@sha256:${'a'.repeat(64)}`;
  function fakeDockerGit({ healthyAfterSwitch = true, buildOk = true, cosignOk = true } = {}) {
    const calls = [];
    let switched = false;
    const run = async (cmd, args, options) => {
      if (cmd === 'git') return execRun(cmd, args, options);
      calls.push([cmd, ...args].join(' '));
      // compose ищет COMPOSE_FILE от текущей папки: команды — из папки проекта
      if (args[0] === 'compose') assert.equal(options?.cwd, args[2]);
      if (cmd === 'cosign') return { code: cosignOk ? 0 : 1, stdout: '', stderr: 'no signatures found' };
      if (args[0] === 'image') return { code: 0, stdout: JSON.stringify([digest]) };
      if (isBackup(args) && args.includes('create')) return { code: 0, stdout: '/app/backups/today-crm-1\n' };
      if (args.includes('build')) return buildOk ? { code: 0, stdout: '' } : { code: 1, stderr: 'npm ci failed' };
      if (args.includes('up') && !calls.some(c => c.includes('backup replace'))) switched = true;
      if (args.includes('replace')) switched = false;
      if (args.includes('ps')) return { code: 0, stdout: 'abc\n' };
      if (args[0] === 'inspect' && args[2] === '{{.Image}} {{.Config.Image}}')
        return { code: 0, stdout: `sha256:${'c'.repeat(64)} today-crm:local\n` };
      if (args[0] === 'inspect')
        return { code: 0, stdout: !switched || healthyAfterSwitch ? 'healthy\n' : 'unhealthy\n' };
      return { code: 0, stdout: '' };
    };
    return { calls, run };
  }
  // откуда образы и чья подпись — как в compose.git-updates.yaml; пустой IMAGE_REPO — своя сборка из исходников
  const signed = { IMAGE_REPO: 'ghcr.io/today/today-crm', COSIGN_REPOSITORY: 'today/today-crm' };
  const gitCfg = (project, env = signed) => ({
    ...settings({ UPDATE_MODE: 'git', PROJECT_DIR: project, ...env }),
    healthSeconds: 6,
  });

  test('тег выпуска: копия, скачивание, сверка версии, подпись образа, перезапуск', async () => {
    const { project, release } = setup();
    const docker = fakeDockerGit();
    const result = await runUpdate(request, {
      cfg: gitCfg(project),
      run: docker.run,
      sleep: noSleep,
      report: () => {},
    });
    assert.equal(result.state, 'done', result.message);
    assert.deepEqual(
      result.steps.map(s => s.name),
      ['backup', 'fetch', 'verify-tag', 'download', 'verify', 'build', 'switch', 'check'],
    );
    assert.equal(sh(project, 'rev-parse', 'HEAD'), release);
    assert.equal(result.commit, release);
    assert.ok(
      docker.calls.some(c =>
        c.endsWith(
          `build --build-arg TODAY_CRM_COMMIT=${release.slice(0, 7)} --build-arg RELEASE_IMAGE=${digest} today-crm`,
        ),
      ),
      'ставим ровно тот образ, чью подпись проверили',
    );
    assert.ok(docker.calls.includes('docker pull -q ghcr.io/today/today-crm:0.4.0'));
    const cosign = docker.calls.findIndex(c => c.startsWith('cosign verify') && c.endsWith(digest));
    assert.ok(cosign > 0 && cosign < docker.calls.findIndex(c => c.includes(' build ')));
    assert.ok(
      docker.calls[cosign].includes('^https://github\\.com/today/today-crm/\\.github/workflows/release\\.yml@'),
    );
    assert.ok(docker.calls.some(c => c.endsWith('up -d --no-build today-crm')));
    assert.ok(
      docker.calls.findIndex(c => c.includes('backup create')) < docker.calls.findIndex(c => c.includes(' build ')),
    );
  });

  // COSIGN_REPOSITORY у самого cosign значит «где лежат подписи»: с нашей переменной он искал бы их в Docker Hub
  test('cosign не получает COSIGN_REPOSITORY обновлятора', async () => {
    const { project } = setup();
    const docker = fakeDockerGit();
    const seen = [];
    const before = process.env.COSIGN_REPOSITORY;
    process.env.COSIGN_REPOSITORY = signed.COSIGN_REPOSITORY;
    try {
      const result = await runUpdate(request, {
        cfg: gitCfg(project),
        run: (cmd, args, options) => {
          if (cmd === 'cosign') seen.push({ ...(options.env ?? process.env) });
          return docker.run(cmd, args, options);
        },
        sleep: noSleep,
        report: () => {},
      });
      assert.equal(result.state, 'done', result.message);
    } finally {
      if (before === undefined) delete process.env.COSIGN_REPOSITORY;
      else process.env.COSIGN_REPOSITORY = before;
    }
    assert.equal(seen.length, 1);
    assert.equal(seen[0].COSIGN_REPOSITORY, undefined);
    assert.equal(seen[0].PATH, process.env.PATH);
  });

  test('прошлое обновление оборвалось после смены кода — повтор ставит версию, откат возвращает прежний код', async () => {
    for (const healthyAfterSwitch of [true, false]) {
      const { project, installed, release } = setup();
      const branch = sh(project, 'symbolic-ref', '--short', 'HEAD');
      sh(project, 'fetch', '-q', 'origin', 'refs/tags/v0.4.0:refs/tags/v0.4.0');
      sh(project, 'checkout', '-q', '--detach', 'v0.4.0');
      const docker = fakeDockerGit({ healthyAfterSwitch });
      const run = async (cmd, args, options) =>
        args.includes('cat') && args.at(-1) === 'package.json'
          ? { code: 0, stdout: JSON.stringify({ version: '0.3.0' }), stderr: '' }
          : docker.run(cmd, args, options);
      const deps = { cfg: gitCfg(project), run, sleep: noSleep, report: () => {} };
      const result = await runUpdate(request, deps);
      assert.equal(result.state, healthyAfterSwitch ? 'done' : 'rolled-back', result.message);
      assert.equal(result.from_version, '0.3.0');
      assert.equal(sh(project, 'rev-parse', 'HEAD'), healthyAfterSwitch ? release : installed);
      if (!healthyAfterSwitch) assert.equal(sh(project, 'symbolic-ref', '--short', 'HEAD'), branch);
    }
  });

  test('подпись образа не подтверждена — код и CRM не трогаем', async () => {
    const { project, installed } = setup();
    const docker = fakeDockerGit({ cosignOk: false });
    const deps = { cfg: gitCfg(project), run: docker.run, sleep: noSleep, report: () => {} };
    const result = await runUpdate(request, deps);
    assert.equal(result.state, 'failed');
    assert.match(result.message, /Подпись образа не подтверждена/);
    assert.equal(sh(project, 'rev-parse', 'HEAD'), installed);
    assert.ok(!docker.calls.some(c => c.includes(' build ') || c.includes(' up ')));
  });

  test('своя сборка (пустой IMAGE_REPO): образ выпуска не скачиваем, подпись не ждём', async () => {
    const { project } = setup();
    const docker = fakeDockerGit({ cosignOk: false });
    const deps = { cfg: gitCfg(project, {}), run: docker.run, sleep: noSleep, report: () => {} };
    const result = await runUpdate(request, deps);
    assert.equal(result.state, 'done', result.message);
    assert.ok(!docker.calls.some(c => c.startsWith('cosign') || c.startsWith('docker pull')));
    assert.ok(!docker.calls.some(c => c.includes('RELEASE_IMAGE')));
  });

  test('правки в файлах из git не затираем', async () => {
    const { project, installed } = setup();
    writeFileSync(join(project, 'package.json'), pkgJson('0.3.0') + ' ');
    const docker = fakeDockerGit();
    const result = await runUpdate(request, {
      cfg: gitCfg(project),
      run: docker.run,
      sleep: noSleep,
      report: () => {},
    });
    assert.equal(result.state, 'failed');
    assert.match(result.message, /изменены файлы из git/);
    assert.equal(sh(project, 'rev-parse', 'HEAD'), installed);
    assert.equal(docker.calls.length, 0);
  });

  test('версия в package.json тега не совпала — не собираем', async () => {
    const { project, installed } = setup({ tagVersion: '0.4.0', pkgVersion: '0.3.5' });
    const docker = fakeDockerGit();
    const result = await runUpdate(request, {
      cfg: gitCfg(project),
      run: docker.run,
      sleep: noSleep,
      report: () => {},
    });
    assert.equal(result.state, 'failed');
    assert.match(result.message, /версия 0\.3\.5/);
    assert.equal(sh(project, 'rev-parse', 'HEAD'), installed);
    assert.ok(!docker.calls.some(c => c.includes(' build ') || c.includes(' up ')));
  });

  test('новая версия не поднялась — прежний код, прежний образ, база из копии', async () => {
    const { project, installed } = setup();
    const docker = fakeDockerGit({ healthyAfterSwitch: false });
    const reports = [];
    const result = await runUpdate(request, {
      cfg: gitCfg(project),
      run: docker.run,
      sleep: noSleep,
      report: r => reports.push(r),
    });
    assert.equal(result.state, 'rolled-back', result.message);
    // пока шёл откат, обновление считалось идущим: новую заявку CRM не приняла бы
    assert.ok(reports.some(r => r.step === 'rollback' && r.state === 'running'));
    assert.equal(sh(project, 'rev-parse', 'HEAD'), installed);
    assert.equal(sh(project, 'symbolic-ref', '--short', 'HEAD'), 'main');
    // containerd (Docker 29) удаляет образ без тега сразу: прежний держим под тегом before-update до сборки
    const kept = docker.calls.indexOf(`docker tag sha256:${'c'.repeat(64)} today-crm:before-update`);
    assert.ok(kept >= 0 && kept < docker.calls.findIndex(c => c.includes(' build ')));
    assert.ok(docker.calls.includes('docker tag today-crm:before-update today-crm:local'));
    assert.ok(docker.calls.some(c => c.endsWith('backup replace /app/backups/today-crm-1')));
  });

  test('сборка упала — CRM не перезапускаем, код возвращаем', async () => {
    const { project, installed } = setup();
    const docker = fakeDockerGit({ buildOk: false });
    const result = await runUpdate(request, {
      cfg: gitCfg(project),
      run: docker.run,
      sleep: noSleep,
      report: () => {},
    });
    assert.equal(result.state, 'rolled-back');
    assert.match(result.message, /не собралась.*CRM не перезапускали/);
    assert.equal(sh(project, 'rev-parse', 'HEAD'), installed);
    assert.ok(!docker.calls.some(c => c.includes(' up ') || c.includes(' stop ')));
  });

  test('на старую или ту же версию не ставит; GIT_REMOTE без ключей и локальных путей', async () => {
    const { project } = setup();
    for (const version of ['0.2.9', '0.3.0']) {
      const docker = fakeDockerGit();
      const cfg = gitCfg(project);
      const result = await runUpdate(
        { ...request, version },
        { cfg, run: docker.run, sleep: noSleep, report: () => {} },
      );
      assert.match(result.message, /не новее/);
      // только чтение: какая версия работает сейчас
      assert.ok(
        docker.calls.every(c => c.endsWith(' cat package.json')),
        docker.calls.join('\n'),
      );
    }
    const cfg = gitCfg(project);
    assert.equal(settingsProblem(cfg), '');
    assert.equal(settingsProblem({ ...cfg, remote: 'https://github.com/today-crm-official/today-crm.git' }), '');
    for (const remote of ['--upload-pack=touch /tmp/x', 'file:///tmp/x', '/tmp/x', 'ext::sh -c x', 'http://x/y'])
      assert.match(settingsProblem({ ...cfg, remote }), /GIT_REMOTE/, remote);
    assert.match(settingsProblem({ ...cfg, mode: 'zip' }), /UPDATE_MODE/);
    // образ задан, а чья подпись — нет: молча без проверки не обновляем
    assert.match(settingsProblem(gitCfg(project, { IMAGE_REPO: signed.IMAGE_REPO })), /COSIGN/);
  });
});
