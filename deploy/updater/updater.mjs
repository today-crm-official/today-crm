#!/usr/bin/env node
// today CRM: обновлятор. Схема — docs/UPDATES.md.
// Отдельный контейнер рядом с CRM: только у него есть доступ к Docker. CRM кладёт заявку request.json в общую папку,
// обновлятор ставит версию по шагам и пишет ход в status.json:
//   0) если вышел новый обновлятор — сначала он ставит себя (replaceUpdater) и дальше работает уже новым кодом;
//   1) копия базы и файлов (служебная команда backup внутри работающей CRM);
//   2) скачивание образа нужной версии;
//   3) проверка подписи образа по digest (cosign: подписан CI открытого репозитория);
//   4) в .env проекта — ровно проверенный образ (repo@sha256:…), перезапуск CRM;
//   5) проверка, что CRM поднялась (HEALTHCHECK образа);
//   не поднялась — прежняя версия в .env, база и файлы из копии шага 1, перезапуск.
// Режим git (UPDATE_MODE=git, compose.git-updates.yaml): CRM стоит из клона репозитория. Сначала тег vX.Y.Z из
// удалённого репозитория и сверка версии в его package.json, потом готовый образ этого выпуска с той же проверкой
// подписи и тот же откат. «Сборка» в этом режиме только берёт проверенный образ (deploy/image/release/Dockerfile).
// Себя обновлятор меняет после CRM.
// До начала в обоих режимах — хватит ли места на диске; сделанную копию проверяем до перезапуска.
// Настройки (переменные окружения):
//   UPDATE_MODE     image — готовые образы с GitHub (по умолчанию); git — клон репозитория по тегу выпуска
//   GIT_REMOTE      origin — откуда брать теги в режиме git: имя remote клона или адрес https://…
//   UPDATER_DIR     /updater — общая папка с CRM
//   PROJECT_DIR     /project — папка проекта compose (compose.yaml и .env), смонтирована по тому же пути, что на хосте
//   SERVICE         today-crm — имя сервиса CRM в compose
//   IMAGE_REPO      ghcr.io/<владелец>/today-crm — откуда брать образы; в режиме git пусто — своя сборка без подписи
//   COSIGN_IDENTITY регулярное выражение подписанта, строго от ^ до $ с экранированными точками:
//                   ^https://github\.com/<владелец>/<репозиторий>/\.github/workflows/release\.yml@refs/tags/v[0-9]+\.[0-9]+\.[0-9]+$
//                   в режиме git не задан — собирается из COSIGN_REPOSITORY
//   COSIGN_REPOSITORY <владелец>/<репозиторий> — репозиторий workflow в сертификате подписи
// Требования проверки безопасности: проверяется и запускается один и тот же digest; подписант —
// строгим выражением; на старую версию не откатываемся, даже если заявку написали в обход CRM.
//   COSIGN_ISSUER   https://token.actions.githubusercontent.com
//   HEALTH_SECONDS  90 — сколько ждать, пока новая версия поднимется
import { execFile } from 'node:child_process';
import { existsSync, statSync } from 'node:fs';
import { readFile, rename, rm, statfs, writeFile } from 'node:fs/promises';
import { hostname } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const VERSION = /^\d{1,4}\.\d{1,4}\.\d{1,4}$/;
const STEPS = {
  image: ['backup', 'download', 'verify', 'switch', 'check'],
  git: ['backup', 'fetch', 'verify-tag', 'download', 'verify', 'build', 'switch', 'check'],
};

// подписант выпусков репозитория: в режиме git выражение собираем сами, в compose пришлось бы экранировать $
const signer = repository =>
  `^https://github\\.com/${repository.replace(/\./g, '\\.')}/\\.github/workflows/release\\.yml@refs/tags/v[0-9]+\\.[0-9]+\\.[0-9]+$`;

export function settings(env = process.env) {
  const repository = env.COSIGN_REPOSITORY || '';
  return {
    mode: env.UPDATE_MODE || 'image',
    remote: env.GIT_REMOTE || 'origin',
    dir: env.UPDATER_DIR || '/updater',
    project: env.PROJECT_DIR || '/project',
    service: env.SERVICE || 'today-crm',
    repo: env.IMAGE_REPO || '',
    identity: env.COSIGN_IDENTITY || (env.UPDATE_MODE === 'git' && repository ? signer(repository) : ''),
    repository,
    issuer: env.COSIGN_ISSUER || 'https://token.actions.githubusercontent.com',
    healthSeconds: Number(env.HEALTH_SECONDS) || 90,
  };
}

// что не так с настройками проверки подписи; пустая строка — всё в порядке
export function settingsProblem(cfg) {
  if (cfg.mode === 'git') {
    // имя remote или https-адрес; ничего, что git принял бы за ключ (--upload-pack=…) или локальный путь
    if (!/^(?:[A-Za-z0-9][\w.-]*|https:\/\/[\w.-]+(?::\d+)?\/[\w./~-]+)$/.test(cfg.remote))
      return 'GIT_REMOTE — имя remote клона (origin) или адрес https://…';
    if (!cfg.project.startsWith('/')) return 'PROJECT_DIR должен быть полным путём к клону';
    // образы выпуска не нужны только своей сборке из исходников (compose.build.yaml): тогда IMAGE_REPO пустой
    if (!cfg.repo) return '';
  }
  if (!['image', 'git'].includes(cfg.mode ?? 'image')) return 'UPDATE_MODE — image или git';
  if (!/^[a-z0-9.-]+(?::\d+)?\/[a-z0-9._/-]+$/.test(cfg.repo)) return 'IMAGE_REPO не задан или задан неверно';
  if (!cfg.identity) return 'Не задан COSIGN_IDENTITY: без проверки подписи не обновляем';
  if (!cfg.identity.startsWith('^') || !cfg.identity.endsWith('$'))
    return 'COSIGN_IDENTITY должен начинаться с ^ и кончаться $';
  if (/github\.com\/|release\.yml/.test(cfg.identity.replace(/\\\./g, '')))
    return 'В COSIGN_IDENTITY точки должны быть экранированы: github\\.com, release\\.yml';
  if (!/^[\w.-]+\/[\w.-]+$/.test(cfg.repository)) return 'Не задан COSIGN_REPOSITORY (<владелец>/<репозиторий>)';
  return '';
}

// a новее b (x.y.z)
export function isNewer(a, b) {
  const x = String(a).split('.').map(Number),
    y = String(b).split('.').map(Number);
  if (!VERSION.test(String(a)) || !VERSION.test(String(b))) return false;
  for (let i = 0; i < 3; i++) if (x[i] !== y[i]) return x[i] > y[i];
  return false;
}

// Текст ошибки команды для экрана: предупреждения docker compose о пустых переменных причину только заслоняют
export const reason = ({ stderr, stdout }) => {
  const lines = (stderr || stdout).split('\n').filter(line => !/\blevel=warning\b/.test(line));
  return lines.join('\n').trim().slice(-400);
};

// команда без оболочки: аргументы не разбираются как текст
export const execRun = (cmd, args, options = {}) =>
  new Promise(done =>
    execFile(cmd, args, { maxBuffer: 8 << 20, timeout: 15 * 60_000, ...options }, (error, stdout, stderr) =>
      done({
        code: error ? (typeof error.code === 'number' ? error.code : 1) : 0,
        stdout: String(stdout),
        stderr: String(stderr),
      }),
    ),
  );

// строки KEY=… в .env: заменить или дописать
export function setEnv(text, values) {
  let out = text;
  for (const [key, value] of Object.entries(values)) {
    const line = `${key}=${value}`,
      re = new RegExp(`^${key}=.*$`, 'm');
    out = re.test(out) ? out.replace(re, line) : `${out.replace(/\n?$/, '\n')}${line}\n`;
  }
  return out;
}
export const envValue = (text, key) => new RegExp(`^${key}=(.*)$`, 'm').exec(text)?.[1]?.trim() || '';

class StepError extends Error {}

// Копии делает сама программа CRM. В образах до перехода на Rust её нет, там работает скрипт Node. Обновлятору
// нужны оба вида: копию он снимает в прежней версии, а при откате запускает прежний образ
const backupCommand = (...args) => [
  'sh',
  '-c',
  'command -v today-crm-server >/dev/null && exec today-crm-server backup "$@"; exec node scripts/backup.mjs "$@"',
  'backup',
  ...args,
];
// Со своей сборкой (compose.build.yaml) CRM компилируется здесь: на слабом сервере это дольше предела команды
const BUILD = { timeout: 90 * 60_000 };

// Место под новые образы CRM и обновлятора с запасом. Копия базы и возврат из неё считаются отдельно, по размеру данных
const IMAGES_BYTES = 1 << 30;
const freeBytes = async dir => {
  const disk = await statfs(dir);
  return disk.bavail * disk.bsize;
};
const gigabytes = bytes => (bytes / (1 << 30)).toFixed(1).replace('.', ',') + ' ГБ';

// общее для обоих режимов: ход по шагам в status.json, команды, compose, проверка здоровья, копия базы
function session(request, { cfg, run, sleep, report, free = freeBytes }) {
  const status = {
    id: request.id,
    version: request.version,
    from_version: request.from_version,
    requested_by: request.requested_by,
    mode: cfg.mode,
    state: 'running',
    step: '',
    steps: [],
    message: '',
    started_at: new Date().toISOString(),
    finished_at: null,
  };
  const save = () => report({ ...status, steps: status.steps.map(s => ({ ...s })) });
  const step = async (name, fn) => {
    status.step = name;
    status.steps.push({ name, ok: null, at: new Date().toISOString() });
    await save();
    const result = await fn();
    status.steps.at(-1).ok = true;
    await save();
    return result;
  };
  const must = async (cmd, args, what, options) => {
    const result = await run(cmd, args, options);
    if (result.code !== 0) throw new StepError(`${what}: ${reason(result)}`);
    return result.stdout;
  };
  const compose = args => ['compose', '--project-directory', cfg.project, ...args];
  const containerId = async () => (await run('docker', compose(['ps', '-q', cfg.service]))).stdout.trim();
  // сервисы на образе CRM — она сама и коннектор Telegram (compose.telegram.yaml): перезапускаются вместе, иначе
  // коннектор остался бы на прежней версии. Список читается перед каждым запуском: после записи .env образ уже новый
  const services = async () => {
    const out = await run('docker', compose(['config', '--format', 'json']));
    try {
      const all = (out.code === 0 && JSON.parse(out.stdout).services) || {};
      const image = all[cfg.service]?.image;
      return [
        cfg.service,
        ...Object.keys(all).filter(name => name !== cfg.service && image && all[name].image === image),
      ];
    } catch {
      return [cfg.service];
    }
  };
  const healthy = async () => {
    for (let waited = 0; waited <= cfg.healthSeconds; waited += 3) {
      const id = await containerId();
      if (id) {
        const health = (await run('docker', ['inspect', '-f', '{{.State.Health.Status}}', id])).stdout.trim();
        if (health === 'healthy') return true;
      }
      await sleep(3000);
    }
    return false;
  };
  // Кончилось место посреди обновления — не вышло бы ни обновить, ни вернуть прежнее. Общая папка лежит на том же диске,
  // что тома и образы Docker. Не узнали, сколько свободно, — не мешаем
  const space = async () => {
    let available;
    try {
      available = await free(cfg.dir);
    } catch {
      return;
    }
    const used = await run('docker', compose(['exec', '-T', cfg.service, 'du', '-sk', '/app/data']));
    const data = (used.code === 0 && Number.parseInt(used.stdout, 10) * 1024) || 0;
    const need = IMAGES_BYTES + data * 2;
    if (available < need)
      throw new StepError(
        `Мало места на диске: свободно ${gigabytes(available)}, нужно ${gigabytes(need)}. Освободите место и повторите`,
      );
  };
  const backup = () =>
    step('backup', async () => {
      const out = await must(
        'docker',
        compose(['exec', '-T', cfg.service, ...backupCommand('create', '/app/backups')]),
        'Копия базы не сделана',
      );
      const path = out.trim().split('\n').at(-1).trim();
      if (!/^\/app\/backups\/[\w.-]+$/.test(path) || path.includes('..'))
        throw new StepError('Копия базы не сделана: не понятен путь копии');
      // откат держится на этой копии: битую находим до перезапуска, а не после
      await must(
        'docker',
        compose(['exec', '-T', cfg.service, ...backupCommand('verify', path)]),
        'Копия базы не прошла проверку',
      );
      return path;
    });
  // база и файлы — из копии перед обновлением; прежний код или образ уже вернул вызывающий
  const restore = async (path, upArgs = []) => {
    await must('docker', compose(['stop', cfg.service]), 'Остановка');
    await must(
      'docker',
      compose(['run', '--rm', '--no-deps', '-T', cfg.service, ...backupCommand('replace', path)]),
      'Возврат базы из копии',
    );
    await must('docker', compose(['up', '-d', ...upArgs, ...(await services())]), 'Запуск прежней версии');
    if (!(await healthy())) throw new StepError('прежняя версия тоже не поднялась');
  };
  const fail = error => {
    if (status.steps.length && status.steps.at(-1).ok === null) status.steps.at(-1).ok = false;
    status.message = error.message;
    status.state = 'failed';
  };
  const finish = async () => {
    status.finished_at = new Date().toISOString();
    await save();
    return status;
  };
  return { status, save, step, must, compose, containerId, services, healthy, space, backup, restore, fail, finish };
}

// скачали по тегу — дальше только по digest: проверяем и запускаем ровно этот образ
async function download(must, repo, version) {
  const tag = `${repo}:${version}`;
  await must('docker', ['pull', '-q', tag], 'Образ не скачался');
  const digests = await must(
    'docker',
    ['image', 'inspect', '--format', '{{json .RepoDigests}}', tag],
    'Образ не найден',
  );
  let list = [];
  try {
    list = JSON.parse(digests);
  } catch {
    // ниже — понятная ошибка
  }
  const pinned = list.find(d => d.startsWith(`${repo}@sha256:`));
  if (!pinned || !/@sha256:[0-9a-f]{64}$/.test(pinned)) throw new StepError('У образа нет digest из реестра');
  return pinned;
}
// COSIGN_REPOSITORY у самого cosign — хранилище подписей. Наша переменная с тем же именем уводила его в Docker Hub,
// и проверка не проходила ни у одного выпуска: cosign запускаем без неё
const cosignEnv = () => {
  const { COSIGN_REPOSITORY: _, ...env } = process.env;
  return env;
};
export const verify = (must, cfg, image) =>
  must(
    'cosign',
    [
      'verify',
      '--certificate-identity-regexp',
      cfg.identity,
      '--certificate-oidc-issuer',
      cfg.issuer,
      '--certificate-github-workflow-repository',
      cfg.repository,
      '--certificate-github-workflow-trigger',
      'push',
      image,
    ],
    'Подпись образа не подтверждена',
    { env: cosignEnv() },
  );

export async function runUpdate(request, deps) {
  // все команды — из папки проекта: compose ищет файлы из COMPOSE_FILE (.env проекта) от текущей папки, а не от
  // --project-directory (проверено на Docker 29: из /opt/updater «stat /opt/updater/compose.yaml: no such file»)
  const base = deps.run ?? execRun;
  const run = (cmd, args, options = {}) => base(cmd, args, { cwd: deps.cfg.project, ...options });
  return deps.cfg.mode === 'git' ? runGitUpdate(request, { ...deps, run }) : runImageUpdate(request, { ...deps, run });
}

// режим image: готовый образ с GitHub, подпись cosign, версия — в .env проекта
async function runImageUpdate(request, { cfg, run = execRun, fs = { readFile, writeFile }, sleep, report, free }) {
  const s = session(request, { cfg, run, sleep, report, free });
  const { status, step, must, compose } = s;
  const envPath = join(cfg.project, '.env');
  let backup = '',
    oldEnv = null,
    switched = false;
  try {
    if (!VERSION.test(String(request.version))) throw new StepError('Неверный номер версии');
    const problem = settingsProblem(cfg);
    if (problem) throw new StepError(problem);
    // текущая версия — из .env проекта: заявке на старую версию не верим, кто бы её ни написал
    oldEnv = await fs.readFile(envPath, 'utf8');
    const installed = envValue(oldEnv, 'TODAY_CRM_VERSION');
    if (!VERSION.test(installed)) throw new StepError('В .env нет TODAY_CRM_VERSION: не понять, какая версия стоит');
    status.from_version = installed;
    if (!isNewer(request.version, installed))
      throw new StepError(`Версия ${request.version} не новее установленной ${installed}`);
    await s.space();
    backup = await s.backup();
    const image = await step('download', async () => (status.image = await download(must, cfg.repo, request.version)));
    await step('verify', () => verify(must, cfg, image));
    await step('switch', async () => {
      await fs.writeFile(join(cfg.project, '.env.before-update'), oldEnv);
      await fs.writeFile(envPath, setEnv(oldEnv, { TODAY_CRM_VERSION: request.version, TODAY_CRM_IMAGE: image }));
      switched = true;
      await must('docker', compose(['up', '-d', ...(await s.services())]), 'Новая версия не запустилась');
    });
    await step('check', async () => {
      if (!(await s.healthy()))
        throw new StepError(`today CRM ${request.version} не поднялась за ${cfg.healthSeconds} с`);
    });
    status.state = 'done';
    status.message = `Обновлено до ${request.version}`;
  } catch (error) {
    s.fail(error);
    if (switched) {
      // откат: прежняя версия, база и файлы из копии, сделанной перед обновлением
      // пока откатываем, обновление ещё идёт: CRM не примет новую заявку, экран покажет ход
      status.state = 'running';
      status.step = 'rollback';
      await s.save();
      try {
        await fs.writeFile(envPath, oldEnv);
        await s.restore(backup);
        status.state = 'rolled-back';
        status.message = `${error.message}. Вернули версию ${status.from_version} и базу из копии`;
      } catch (rollbackError) {
        status.state = 'failed';
        status.message = `${error.message}. Откат не удался: ${rollbackError.message}. Копия базы: ${backup}`;
      }
    }
  }
  return s.finish();
}

// режим git: CRM стоит из клона репозитория (git clone + docker compose up). Новая версия — тег vX.Y.Z
// из удалённого репозитория: забрать тег, сверить версию в его package.json, взять образ выпуска, перезапустить.
// Команды git — от имени владельца папки проекта (cfg.owner), чтобы файлы клона не стали принадлежать root.
// версия, на которой CRM работает сейчас; контейнер не отвечает — пусто
async function runningVersion(compose, run, service) {
  const out = await run('docker', compose(['exec', '-T', service, 'cat', 'package.json']));
  try {
    return String(JSON.parse(out.stdout).version);
  } catch {
    return '';
  }
}

async function runGitUpdate(request, { cfg, run = execRun, fs = { readFile, writeFile }, sleep, report, free }) {
  const s = session(request, { cfg, run, sleep, report, free });
  const { status, step, must, compose } = s;
  const gitOptions = {
    env: { ...process.env, GIT_TERMINAL_PROMPT: '0' },
    ...(cfg.owner ? { uid: cfg.owner.uid, gid: cfg.owner.gid } : {}),
  };
  const git = (args, what) =>
    must('git', ['-c', `safe.directory=${cfg.project}`, '-C', cfg.project, ...args], what, gitOptions);
  // где клон стоял до оборванного обновления: прежняя ветка или коммит, если версия там та, что работает, иначе её тег
  const previousRef = async version => {
    const read = async (...args) =>
      (await run('git', ['-c', `safe.directory=${cfg.project}`, '-C', cfg.project, ...args], gitOptions)).stdout.trim();
    for (const ref of ['@{-1}', `v${version}`]) {
      try {
        if (JSON.parse(await read('show', `${ref}:package.json`)).version !== version) continue;
      } catch {
        continue;
      }
      return (await read('rev-parse', '--abbrev-ref', ref)) || (await read('rev-parse', `${ref}^{commit}`));
    }
    throw new StepError(`Прошлое обновление оборвалось, а код версии ${version} в папке проекта не нашёлся`);
  };
  let backup = '',
    oldRef = '',
    oldImage = null,
    checkedOut = false,
    switched = false;
  try {
    if (!VERSION.test(String(request.version))) throw new StepError('Неверный номер версии');
    const problem = settingsProblem(cfg);
    if (problem) throw new StepError(problem);
    // текущая версия — из package.json клона: заявке на старую версию не верим, кто бы её ни написал
    let installed = '';
    try {
      installed = JSON.parse(await fs.readFile(join(cfg.project, 'package.json'), 'utf8')).version;
    } catch {
      // ниже — понятная ошибка
    }
    if (!VERSION.test(String(installed)))
      throw new StepError('В package.json проекта нет номера версии: не понять, какая версия стоит');
    // Прошлое обновление оборвалось (сервер перезагрузили) после смены кода и до перезапуска CRM: клон уже на новой
    // версии, а работает прежняя. Верим работающей CRM, иначе кнопка отвечала бы «не новее» и больше не помогла бы
    let resumeFrom = '';
    if (installed === request.version) {
      const running = await runningVersion(s.compose, run, cfg.service);
      if (isNewer(installed, running)) {
        resumeFrom = await previousRef(running);
        installed = running;
      }
    }
    status.from_version = installed;
    if (!isNewer(request.version, installed))
      throw new StepError(`Версия ${request.version} не новее установленной ${installed}`);
    // свои правки в файлах из git не затираем: пусть администратор сначала решит, что с ними делать
    const dirty = (await git(['status', '--porcelain', '--untracked-files=no'], 'git status')).trim();
    if (dirty)
      throw new StepError(
        `В папке проекта изменены файлы из git, обновление их бы затёрло: ${dirty.split('\n').slice(0, 5).join(', ')}`,
      );
    await s.space();
    // куда возвращаться: ветка (если на ветке) или коммит, и образ, на котором CRM работает сейчас
    const branch = (
      await run(
        'git',
        ['-c', `safe.directory=${cfg.project}`, '-C', cfg.project, 'symbolic-ref', '-q', '--short', 'HEAD'],
        gitOptions,
      )
    ).stdout.trim();
    oldRef = resumeFrom || branch || (await git(['rev-parse', 'HEAD'], 'git rev-parse')).trim();
    const id = await s.containerId();
    if (id) {
      const [imageId, imageName] = (
        await must('docker', ['inspect', '-f', '{{.Image}} {{.Config.Image}}', id], 'Образ CRM не найден')
      )
        .trim()
        .split(' ');
      if (/^sha256:[0-9a-f]{64}$/.test(imageId) && /^[\w./:-]+$/.test(imageName))
        oldImage = { id: imageId, name: imageName, keep: `${imageName.replace(/:[^:/]*$/, '')}:before-update` };
    }
    // сборка переставит тег на новый образ, а в хранилище образов containerd (Docker 29) образ без тега сразу пропадает,
    // и по id его уже не вернуть: держим прежний образ под своим тегом (заменится при следующем обновлении)
    if (oldImage) await must('docker', ['tag', oldImage.id, oldImage.keep], 'Прежний образ не сохранён');
    backup = await s.backup();
    const tag = `v${request.version}`;
    const commit = await step('fetch', async () => {
      await git(
        ['fetch', '--quiet', '--force', '--no-tags', cfg.remote, `refs/tags/${tag}:refs/tags/${tag}`],
        `Тег ${tag} не скачался`,
      );
      const sha = (await git(['rev-parse', '--verify', '--quiet', `${tag}^{commit}`], `Тега ${tag} нет`)).trim();
      if (!/^[0-9a-f]{40}$/.test(sha)) throw new StepError(`Тег ${tag} не указывает на коммит`);
      status.commit = sha;
      return sha;
    });
    await step('verify-tag', async () => {
      let version = '';
      try {
        version = JSON.parse(await git(['show', `${commit}:package.json`], 'package.json выпуска не читается')).version;
      } catch (error) {
        if (error instanceof StepError) throw error;
      }
      if (version !== request.version)
        throw new StepError(`В теге ${tag} версия ${version || 'не указана'}, а ждали ${request.version}`);
    });
    // проверенный digest уходит в сборку: запускаем ровно тот образ, чью подпись проверили
    let release = [];
    if (cfg.repo) {
      const image = await step(
        'download',
        async () => (status.image = await download(must, cfg.repo, request.version)),
      );
      await step('verify', () => verify(must, cfg, image));
      release = ['--build-arg', `RELEASE_IMAGE=${image}`];
    }
    await step('build', async () => {
      checkedOut = true;
      await git(['checkout', '--quiet', '--detach', commit], `Не удалось переключиться на ${tag}`);
      await must(
        'docker',
        compose(['build', '--build-arg', `TODAY_CRM_COMMIT=${commit.slice(0, 7)}`, ...release, cfg.service]),
        'Новая версия не собралась',
        BUILD,
      );
    });
    await step('switch', async () => {
      switched = true;
      await must('docker', compose(['up', '-d', '--no-build', ...(await s.services())]), 'Новая версия не запустилась');
    });
    await step('check', async () => {
      if (!(await s.healthy()))
        throw new StepError(`today CRM ${request.version} не поднялась за ${cfg.healthSeconds} с`);
    });
    status.state = 'done';
    status.message = `Обновлено до ${request.version}`;
  } catch (error) {
    s.fail(error);
    if (checkedOut) {
      // откат: прежний код и прежний образ; если CRM уже перезапускали — ещё база и файлы из копии
      // пока откатываем, обновление ещё идёт: CRM не примет новую заявку, экран покажет ход
      status.state = 'running';
      status.step = 'rollback';
      await s.save();
      try {
        await git(['checkout', '--quiet', oldRef], 'Возврат прежнего кода');
        if (oldImage) await must('docker', ['tag', oldImage.keep, oldImage.name], 'Возврат прежнего образа');
        if (switched) await s.restore(backup, ['--no-build']);
        status.state = 'rolled-back';
        status.message = switched
          ? `${error.message}. Вернули версию ${status.from_version} и базу из копии`
          : `${error.message}. CRM не перезапускали, вернули код версии ${status.from_version}`;
      } catch (rollbackError) {
        status.state = 'failed';
        status.message = `${error.message}. Откат не удался: ${rollbackError.message}. Копия базы: ${backup}`;
      }
    }
  }
  return s.finish();
}

// --- обновлятор меняет сам себя ---
// Свой контейнер изнутри не пересоздать: Docker остановит его посреди команды. Поэтому контейнер меняет помощник —
// тот же образ, что работает сейчас, с командой `node updater.mjs replace`. Он ждёт пульс нового обновлятора, а не
// дождался — возвращает прежний.
const SELF = 'TODAY_CRM_UPDATER_IMAGE';
const HELPER_SECONDS = 60;

// имя сервиса в compose и образ, на котором обновлятор работает сейчас; запущен не через compose — null
async function whoAmI(run, id) {
  const format = '{{index .Config.Labels "com.docker.compose.service"}} {{.Image}} {{.Config.Image}}';
  const out = await run('docker', ['inspect', '-f', format, id]);
  const [service, imageId, image] = out.stdout.trim().split(' ');
  return out.code === 0 && /^[\w.-]+$/.test(service) && /^sha256:[0-9a-f]{64}$/.test(imageId)
    ? { service, imageId, image }
    : null;
}

// Возвращает управление, только если помощник закончил, а нас не остановил: тогда работаем дальше прежним кодом
async function startHelper({ cfg, run, must }, self, values) {
  const vars = {
    UPDATE_MODE: cfg.mode,
    PROJECT_DIR: cfg.project,
    UPDATER_DIR: cfg.dir,
    UPDATER_SERVICE: self.service,
    HOME: '/tmp',
    DOCKER_CONFIG: '/tmp/.docker',
    ...values,
  };
  const id = await must(
    'docker',
    [
      ...['run', '-d', '--rm', '--network', 'none', '--read-only', '--tmpfs', '/tmp:size=64m,mode=1777'],
      ...['--cap-drop', 'ALL', '--cap-add', 'DAC_OVERRIDE', '--security-opt', 'no-new-privileges:true'],
      ...['--memory', '256m', '--pids-limit', '100', '--workdir', '/opt/updater'],
      ...['-v', '/var/run/docker.sock:/var/run/docker.sock', '-v', `${cfg.project}:${cfg.project}`],
      ...Object.entries(vars).flatMap(([key, value]) => ['-e', `${key}=${value}`]),
      ...[self.imageId, 'node', 'updater.mjs', 'replace'],
    ],
    'Помощник не запустился',
  );
  await run('docker', ['wait', id.trim()]);
}

// Режим image, до обновления CRM: новую версию ставит уже новый обновлятор. true — заявка передана ему
// (request.json с пометкой updater_checked), false — обновлять нечего или не вышло, CRM ставим прежним кодом.
export async function updateSelfFirst(request, deps) {
  const { cfg, run: base = execRun, fs = { readFile, writeFile }, id = hostname(), handOver, report, free } = deps;
  if (cfg.mode !== 'image' || request.updater_checked || settingsProblem(cfg)) return false;
  const run = (cmd, args, options = {}) => base(cmd, args, { cwd: cfg.project, ...options });
  const s = session(request, { cfg, run, report, free });
  let handed = false;
  try {
    const env = await fs.readFile(join(cfg.project, '.env'), 'utf8');
    if (!isNewer(request.version, envValue(env, 'TODAY_CRM_VERSION'))) return false;
    const self = await whoAmI(run, id);
    if (!self) return false;
    await s.space();
    return await s.step('updater', async () => {
      const image = await download(s.must, `${cfg.repo}-updater`, request.version);
      if (image === self.image) return false;
      await verify(s.must, cfg, image);
      // заявку отдаём до замены: нас остановят в любой момент
      await handOver({ ...request, updater_checked: true });
      handed = true;
      await startHelper({ cfg, run, must: s.must }, self, { UPDATER_NEW: image });
      return true;
    });
  } catch (error) {
    // CRM важнее: ставим её прежним обновлятором, себя обновим в следующий раз
    console.error(`Обновлятор остался прежним: ${error.message}`);
    return handed;
  }
}

// Режим git, после обновления CRM: номер нового обновлятора пришёл с тем же тегом
export async function updateSelfAfter({ cfg, version, run: base = execRun, id = hostname() }) {
  if (cfg.mode !== 'git') return;
  const run = (cmd, args, options = {}) => base(cmd, args, { cwd: cfg.project, ...options });
  const { must, compose } = session({}, { cfg, run });
  try {
    const self = await whoAmI(run, id);
    if (!self) return;
    let release = [];
    if (cfg.repo) {
      const image = await download(must, `${cfg.repo}-updater`, version);
      await verify(must, cfg, image);
      release = ['--build-arg', `RELEASE_IMAGE=${image}`];
    }
    const keep = `${self.image.replace(/:[^:/]*$/, '')}:before-update`;
    await must('docker', ['tag', self.imageId, keep], 'Прежний обновлятор не сохранён');
    await must('docker', compose(['build', ...release, self.service]), 'Новый обновлятор не собрался', BUILD);
    const built = await must('docker', ['image', 'inspect', '-f', '{{.Id}}', self.image], 'Образ не найден');
    if (built.trim() === self.imageId) return;
    await startHelper({ cfg, run, must }, self, { UPDATER_OLD: keep, UPDATER_NEW: self.image });
  } catch (error) {
    console.error(`Обновлятор остался прежним: ${error.message}`);
  }
}

// Помощник: пересоздать контейнер обновлятора и убедиться, что новый работает
export async function replaceUpdater({ cfg, run: base = execRun, fs = { readFile, writeFile }, sleep, vars }) {
  const run = (cmd, args, options = {}) => base(cmd, args, { cwd: cfg.project, ...options });
  const { UPDATER_SERVICE: service, UPDATER_NEW: next, UPDATER_OLD: old } = vars;
  const { must, compose } = session({}, { cfg, run });
  const envPath = join(cfg.project, '.env');
  const oldEnv = await fs.readFile(envPath, 'utf8');
  const up = () =>
    must('docker', compose(['up', '-d', '--no-deps', '--no-build', service]), 'Обновлятор не запустился');
  const alive = async since => {
    for (let waited = 0; waited < HELPER_SECONDS; waited += 2) {
      const beat = await run('docker', compose(['exec', '-T', service, 'cat', join(cfg.dir, 'heartbeat.json')]));
      try {
        if (beat.code === 0 && Date.parse(JSON.parse(beat.stdout).at) > since) return;
      } catch {
        // пульс ещё не записан
      }
      await sleep(2000);
    }
    throw new StepError('новый обновлятор не подал признаков жизни');
  };
  try {
    if (cfg.mode === 'image') await fs.writeFile(envPath, setEnv(oldEnv, { [SELF]: next }));
    await up();
    await alive(Date.now());
    return true;
  } catch (error) {
    console.error(`Возвращаем прежний обновлятор: ${error.message}`);
    if (cfg.mode === 'image') await fs.writeFile(envPath, oldEnv);
    else await must('docker', ['tag', old, next], 'Возврат прежнего обновлятора');
    await up();
    return false;
  }
}

// Сервер перезагрузили посреди обновления: заявка осталась бы «в работе» навсегда, и кнопка больше не нажималась бы.
// Чем кончилось, отсюда не узнать, поэтому говорим прямо
export function interrupted(status) {
  if (status?.state !== 'running') return null;
  return {
    ...status,
    steps: (status.steps ?? []).map(step => (step.ok === null ? { ...step, ok: false } : step)),
    state: 'failed',
    message: 'Обновление прервалось: обновлятор перезапустился. Проверьте номер версии и повторите обновление',
    finished_at: new Date().toISOString(),
  };
}

// владелец клона: git работает от его имени (обновлятор — root, иначе файлы клона станут принадлежать root)
export function projectOwner(dir) {
  const { uid, gid } = statSync(dir);
  return process.getuid?.() === 0 && uid !== 0 ? { uid, gid } : null;
}

// главный цикл: раз в 5 секунд пульс и проверка заявки
async function main() {
  const cfg = settings();
  const sleep = ms => new Promise(r => setTimeout(r, ms));
  const write = async (name, data) => {
    const tmp = join(cfg.dir, `.${name}.tmp`);
    await writeFile(tmp, JSON.stringify(data), { mode: 0o644 });
    await rename(tmp, join(cfg.dir, name));
  };
  const problem = settingsProblem(cfg);
  if (problem) {
    console.error(`today CRM updater не запущен: ${problem}`);
    process.exit(1);
  }
  if (cfg.mode === 'git') cfg.owner = projectOwner(cfg.project);
  const steps = STEPS[cfg.mode];
  const beat = () => write('heartbeat.json', { at: new Date().toISOString(), mode: cfg.mode, steps });
  console.log(`today CRM updater (${cfg.mode}): папка ${cfg.dir}, проект ${cfg.project}, сервис ${cfg.service}`);
  const requestPath = join(cfg.dir, 'request.json'),
    working = join(cfg.dir, 'request.processing');
  await beat();
  // заявку передал прежний обновлятор (updateSelfFirst) — это не обрыв, её возьмёт цикл ниже
  if (!existsSync(requestPath)) {
    await rm(working, { force: true });
    const status = interrupted(await readFile(join(cfg.dir, 'status.json'), 'utf8').then(JSON.parse, () => null));
    if (status) await write('status.json', status);
  }
  for (;;) {
    await beat();
    if (existsSync(requestPath)) {
      await rename(requestPath, working);
      let request = null;
      try {
        request = JSON.parse(await readFile(working, 'utf8'));
      } catch {
        console.error('Заявка не читается — пропускаем');
      }
      if (request) {
        console.log(`Обновление ${request.from_version} → ${request.version}`);
        const pulse = setInterval(beat, 5000);
        const report = data => write('status.json', data);
        const handOver = data => write('request.json', data);
        // помощник нас не остановил — значит, замена не удалась; заявка уже снова в request.json, её возьмёт цикл
        const handed = await updateSelfFirst(request, { cfg, report, handOver });
        const result = handed ? null : await runUpdate(request, { cfg, sleep, report });
        if (result) console.log(`Итог: ${result.state} — ${result.message}`);
        await rm(working, { force: true });
        if (result?.state === 'done') await updateSelfAfter({ cfg, version: result.version });
        clearInterval(pulse);
      }
      await rm(working, { force: true });
    }
    await sleep(5000);
  }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  if (process.argv[2] === 'replace')
    await replaceUpdater({ cfg: settings(), sleep: ms => new Promise(r => setTimeout(r, ms)), vars: process.env });
  else await main();
}
