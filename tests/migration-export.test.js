// Выгрузка из ОМА: что лежит в папке задания, что спрашивается у ОМА при повторе и какие файлы не скачались.
// Источник — поддельный аккаунт tests/fixtures/amo, выгрузку делает сервер.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';
import { down, openMigration, readJson, waitFor, writeJson } from './migration-kit.mjs';

const FILES_VERSION = 2;
// Права файлов сервер ставит сам: общие права новых файлов в тесте самые широкие.
const umask = process.umask(0);
const crm = await openMigration('export');
process.umask(umask);
const { source, exportDir } = crm;
const FIX = path.join(import.meta.dirname, 'fixtures', 'amo');

const mode = p => fs.statSync(p).mode & 0o777;
const filesIn = dir => fs.readdirSync(path.join(dir, 'files')).sort();
const fileText = (dir, id) => fs.readFileSync(path.join(dir, 'files', String(id)), 'utf8');
const idsOf = (dir, name) => readJson(dir, name).map(x => x.id);
const summary = (key = 1) => {
  const { pipelines, loose } = crm.progress();
  return (key === 'loose' ? loose : pipelines[key]).summary;
};

async function connected() {
  if (['connected', 'planned', 'paused_auth', 'failed_export'].includes(crm.job()?.status))
    await crm.ok('POST', '/cancel');
  source.reset();
  await crm.connect();
}
// Первый проход новой выгрузки: options — подделка ОМА, on — ответы раньше неё.
async function first(options, { pipelines = [1], files = 'all', loose = false, on = null, status } = {}) {
  await connected();
  source.reset(options);
  source.on = on;
  await crm.plan({ pipelines: pipelines.map(id => ({ id })), files, loose, users: {} }, status);
  return pipelines.length ? exportDir(pipelines[0]) : exportDir('loose');
}
// Следующий проход той же выгрузки со своим счётом запросов.
async function again(options, { settings, route = '/plan', body } = {}) {
  source.reset(options);
  if (settings) await crm.ok('PUT', '/settings', settings);
  await crm.ok('POST', route, body, route === '/token' ? 200 : 202);
  return crm.until('planned');
}
const asked = pathname => source.counter.byPath[pathname] ?? 0;

test('обзор аккаунта: название, сотрудники, воронки', async () => {
  await connected();
  const { overview } = crm.progress();
  assert.deepEqual(overview.account, { name: 'Тестовое агентство', subdomain: 'agency' });
  assert.deepEqual(
    overview.users.map(u => u.id),
    [1, 2, 3],
  );
  assert.deepEqual(Object.keys(overview.users[0]).sort(), ['email', 'id', 'name']);
  assert.deepEqual(overview.pipelines, [
    { id: 1, name: 'Продажи', archived: false },
    { id: 2, name: 'Партнёры', archived: false },
  ]);
});

test('число сделок воронки считается без вложенных записей', async () => {
  await connected();
  source.reset();
  assert.equal((await crm.ok('GET', '/pipelines/1/count')).count, 4);
  assert.equal((await crm.ok('GET', '/pipelines/2/count')).count, 2);
  assert.ok(source.requests.length >= 2);
  for (const { url } of source.requests) {
    assert.equal(url.searchParams.has('with'), false);
    assert.equal(url.searchParams.get('limit'), '250');
  }
});

test('выгрузка воронки 1: файлы, числа, права 700 и 600', async () => {
  const dir = await first();
  for (const name of [
    'account',
    'users',
    'pipeline',
    'custom_fields',
    'leads',
    'contacts',
    'companies',
    'notes',
    'tasks',
    'events',
    'files_failed',
    'files_retry',
    'summary',
  ])
    assert.equal(mode(path.join(dir, `${name}.json`)), 0o600, name);
  const { exported_at: at, files_version: version, files_soft: soft, ...numbers } = readJson(dir, 'summary');
  assert.match(at, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d$/);
  assert.equal(version, FILES_VERSION);
  assert.equal(soft, 0);
  assert.deepEqual(numbers, { ...readJson(FIX, 'expected-summary-1'), files_retry: 0 });
  assert.deepEqual(summary(), readJson(dir, 'summary'));
  assert.equal(readJson(dir, 'account').drive_url, 'https://drive-b.amocrm.ru');
  assert.equal(readJson(dir, 'account').task_types.length, 2);
  assert.equal(readJson(dir, 'pipeline').id, 1);
  assert.deepEqual(readJson(dir, 'files_failed'), []);
  assert.deepEqual(filesIn(dir), ['5', '7']);
  assert.equal(fileText(dir, 5), 'FILE:f-103');
  assert.equal(fileText(dir, 7), 'FILE:f-104');
  assert.equal(Object.keys(readJson(dir, 'notes')).join(), 'leads,contacts,companies');
  for (const place of [dir, path.join(dir, 'files')]) assert.equal(mode(place), 0o700);
  for (const id of [5, 7]) assert.equal(mode(path.join(dir, 'files', String(id))), 0o600);
});

test('воронка 2: контакт из двух воронок выгружается, дублей нет; без файлов за ними не ходим', async () => {
  const dir = await first({}, { pipelines: [2, 1], files: 'none' });
  assert.equal(summary(2).leads, 2);
  assert.deepEqual(idsOf(dir, 'contacts'), [13, 14, 15]);
  assert.deepEqual(idsOf(dir, 'companies'), [21], 'компания пришла через контакт');
  assert.equal(summary(1).files, 0);
  assert.equal(asked('/v1.0/files/f-103'), 0);
  assert.equal(source.counter.downloads, 0);
});

test('файлы открытых сделок: вложения закрытых не качаются и сбоем не считаются', async () => {
  const dir = await first({}, { files: 'open' });
  assert.equal(summary().files, 0);
  assert.equal(summary().files_failed, 0);
  assert.equal(source.counter.downloads, 0);
  assert.deepEqual(filesIn(dir), []);
  assert.deepEqual(readJson(dir, 'files_failed'), []);
});

test('отказ токена на примечаниях — пауза; с новым токеном готовое не спрашивается', async () => {
  const dir = await first({ authFail: p => p === '/api/v4/leads/notes' }, { status: 'paused_auth' });
  assert.ok(fs.existsSync(path.join(dir, 'leads.json')));
  assert.ok(fs.existsSync(path.join(dir, 'contacts.json')));
  assert.ok(!fs.existsSync(path.join(dir, 'notes.json')));

  await again({}, { route: '/token', body: { token: 'fake-token-for-tests' } });
  assert.equal(summary().leads, 4);
  for (const ready of ['leads', 'contacts', 'companies', 'leads/pipelines/1'])
    assert.equal(asked(`/api/v4/${ready}`), 0);
  assert.ok(asked('/api/v4/leads/notes') > 0);
  assert.equal(source.counter.downloads, 2);

  await again();
  assert.equal(source.counter.total, 0, 'всё скачано, новый план ничего не просит');
  assert.equal(summary().files, 2);
});

test('контакты и компании без сделок: только то, чего нет в воронках', async () => {
  await first({}, { pipelines: [1, 2], loose: true });
  const dir = exportDir('loose');
  assert.deepEqual(idsOf(dir, 'contacts'), [16]);
  assert.deepEqual(idsOf(dir, 'companies'), [22]);
  const notes = readJson(dir, 'notes');
  assert.deepEqual(
    [notes.leads, notes.contacts, notes.companies].map(list => list.map(n => n.id)),
    [[], [11], [13]],
  );
  assert.deepEqual(idsOf(dir, 'tasks').sort(), [5, 6]);
  for (const name of ['pipeline', 'leads', 'events']) assert.ok(!fs.existsSync(path.join(dir, `${name}.json`)), name);
  for (const name of ['account', 'users', 'custom_fields', 'files_failed', 'summary'])
    assert.ok(fs.existsSync(path.join(dir, `${name}.json`)), name);
  const { contacts, companies, tasks, notes: counts } = summary('loose');
  assert.deepEqual(
    { contacts, companies, tasks, counts },
    {
      contacts: 1,
      companies: 1,
      tasks: 2,
      counts: { leads: 0, contacts: 1, companies: 1 },
    },
  );

  await first({}, { pipelines: [], loose: true, files: 'none' });
  assert.equal(summary('loose').contacts, 6);
  assert.equal(summary('loose').companies, 2);
});

test('2000 контактов без сделок пишутся на диск страницами, список в памяти не копится', async () => {
  let onDisk = null;
  // Страница 5: первые четыре — это сотни килобайт, они не могут ждать в памяти.
  const on = url => {
    if (url.pathname !== '/api/v4/contacts' || url.searchParams.get('page') !== '5') return;
    const part = path.join(exportDir('loose'), 'contacts.json.tmp');
    onDisk = { size: fs.statSync(part).size, mode: mode(part) };
  };
  await first({ extraContacts: 2000 }, { pipelines: [1, 2], loose: true, files: 'none', on });
  assert.ok(onDisk?.size > 100, `к пятой странице на диске ${onDisk?.size} байт`);
  assert.equal(onDisk.mode, 0o600);
  const dir = exportDir('loose');
  assert.deepEqual(idsOf(dir, 'contacts'), [16, ...Array.from({ length: 2000 }, (_, i) => 10000 + i)]);
  assert.equal(summary('loose').contacts, 2001);
  assert.deepEqual(
    fs.readdirSync(dir).filter(name => name.endsWith('.tmp')),
    [],
  );
});

test('шаги выгрузки видны, пока она идёт', async () => {
  const shown = [];
  // Ответ придерживается, пока шаг не появится в ходе задания.
  const step = async name =>
    shown.push(
      await waitFor(() => {
        const at = crm.progress().pipelines[1];
        return at.step === name && at;
      }),
    );
  const on = async url => {
    if (url.pathname === '/api/v4/events' && !shown.length) await step('events');
    if (url.pathname === '/v1.0/files/f-104') await step('files');
  };
  await first({}, { on });
  assert.deepEqual(shown, [
    { state: 'exporting', step: 'events', done: null, total: null },
    { state: 'exporting', step: 'files', done: 1, total: 2 },
  ]);
});

// ── файлы, которые не скачались ──

const legacyNote = (id, params) => ({
  id,
  entity_id: 101,
  entity_type: 'leads',
  note_type: 'attachment',
  created_by: 1,
  created_at: 1760300100,
  params: { file_uuid: null, version_uuid: null, ...params },
});
// Причина в отчёте — короткая, без адресов ОМА и её ответа.
function reasons(dir, list = 'files_failed') {
  const failed = readJson(dir, list);
  for (const { error } of failed) {
    assert.ok(error.length > 0 && error.length <= 120);
    assert.doesNotMatch(error, /amocrm|https?:|\{/);
  }
  return Object.fromEntries(failed.map(f => [f.note_id, f.error]));
}

test('временный сбой файлов — на повтор: следующий проход качает каждый файл один раз', async () => {
  const dir = await first({ filesDown: () => true });
  const { files, files_failed: failed, files_retry: retry } = summary();
  assert.deepEqual({ files, failed, retry }, { files: 0, failed: 0, retry: 2 });
  assert.deepEqual(reasons(dir), {});
  assert.deepEqual(reasons(dir, 'files_retry'), { 5: 'ОМА не ответила (503)', 7: 'ОМА не ответила (503)' });
  assert.equal(source.counter.filesDown, 12, 'по шесть попыток на файл');
  assert.equal(source.counter.downloads, 0);

  await again();
  assert.equal(source.counter.downloads, 2);
  assert.equal(asked('/api/v4/leads'), 0, 'готовые шаги читаются с диска');
  assert.equal(summary().files, 2);
  assert.deepEqual([readJson(dir, 'files_retry'), readJson(dir, 'files_failed')], [[], []]);

  await again();
  assert.equal(source.counter.total, 0, 'всё скачано, новый план ничего не просит');
});

// Второй файл каждый раз недоступен временно: из-за него проход повторяется, и видно, что первый файл
// второй раз не спрашивают.
for (const [what, options, error] of [
  ['файл удалён', { failFiles: new Set(['f-103']) }, /^удалён в ОМА$/],
  ['ссылка на чужой узел', { badHost: new Set(['f-103']) }, /не из хранилища/],
  ['нет доступа при живом токене', { denyFiles: new Set(['f-103']) }, /^нет доступа к файлу \(403\)$/],
  ['файл больше предела', { fileSizes: new Map([['f-103', 201 * 1024 ** 2]]) }, /^файл больше 200 МБ$/],
])
  test(`${what} — окончательный сбой: выгрузка идёт дальше, повтор файл не спрашивает`, async () => {
    const on = url => (url.pathname === '/v1.0/files/f-104' ? down(503) : null);
    const dir = await first(options, { on });
    assert.equal(summary().files_failed, 1);
    assert.equal(summary().files_retry, 1);
    assert.equal(readJson(dir, 'files_failed')[0].name, 'contract.pdf');
    assert.match(reasons(dir)[5], error);
    assert.equal(asked('/v1.0/files/f-103'), 1);
    // Токен проверяется, только если отказано в доступе.
    assert.equal(asked('/api/v4/account'), options.denyFiles ? 2 : 1);

    await again(options);
    assert.equal(asked('/v1.0/files/f-103'), 0);
    assert.equal(asked('/v1.0/files/f-104'), 1);
    assert.equal(summary().files, 1);
    assert.match(reasons(dir)[5], error);
    assert.deepEqual(filesIn(dir), ['7']);

    await again(options);
    assert.equal(source.counter.total, 0);
  });

test('401 на файле проверяет токен каждый раз: живой токен — нет доступа к самому файлу', async () => {
  const dir = await first({ authFail: p => p.startsWith('/v1.0/files/') });
  assert.deepEqual(reasons(dir), { 5: 'нет доступа к файлу (401)', 7: 'нет доступа к файлу (401)' });
  assert.equal(asked('/api/v4/account'), 3, 'шаг выгрузки и проверка на каждый отказ');
});

test('401 на файле и на аккаунте — это токен: пауза, файл в сбои не попадает', async () => {
  const authFail = p => p.startsWith('/v1.0/files/') || (p === '/api/v4/account' && asked('/v1.0/files/f-103') > 0);
  const dir = await first({ authFail }, { status: 'paused_auth' });
  assert.equal(asked('/api/v4/account'), 2);
  assert.equal(fs.existsSync(path.join(dir, 'files_failed.json')), false);
});

test('20 временных сбоев подряд — хранилище лежит: выгрузка встаёт без итога, повтор докачивает', async () => {
  const dir = await first({ extraFiles: 25, filesDown: () => true }, { status: 'failed_export' });
  assert.match(crm.job().error, /20 файлов подряд/);
  assert.equal(crm.progress().pipelines[1].state, 'paused');
  assert.equal(fs.existsSync(path.join(dir, 'summary.json')), false);
  assert.equal(readJson(dir, 'files_retry').length, 20);
  assert.equal(source.counter.filesDown, 20 * 6, 'после двадцатого файла хранилище больше не спрашивается');

  await again({ extraFiles: 25 }, { route: '/retry' });
  assert.equal(summary().files, 27);
  assert.equal(summary().files_retry, 0);
  assert.equal(source.counter.downloads, 27);
});

test('ошибка диска CRM останавливает выгрузку на первом же файле, пути на сервере в тексте нет', async () => {
  // Папка файлов закрывается на запись после подготовки, перед шагом файлов.
  const on = url => {
    if (url.pathname === '/api/v4/events') fs.chmodSync(path.join(exportDir(1), 'files'), 0o500);
  };
  const dir = await first({}, { on, status: 'failed_export' });
  const { error } = crm.job();
  assert.match(error, /^Выгрузка остановилась: на диске CRM нет места или нет доступа к папке выгрузки \(EACCES\)/);
  assert.equal(error.includes(dir), false);
  assert.equal(source.counter.downloads, 1);
  assert.equal(fs.existsSync(path.join(dir, 'summary.json')), false);

  await again({}, { route: '/retry' });
  assert.deepEqual(filesIn(dir), ['5', '7']);
});

test('большой файл без размера в сведениях скачивается целиком', async () => {
  const bytes = 6 * 1024 * 1024;
  const dir = await first({ bigFiles: new Map([['f-103', { bytes }]]) });
  assert.equal(fs.statSync(path.join(dir, 'files', '5')).size, bytes);
  assert.equal(mode(path.join(dir, 'files', '5')), 0o600);
  assert.deepEqual(filesIn(dir), ['5', '7']);
});

test('вложение с неверным номером примечания не качается: номер стал бы именем файла', async () => {
  const bad = legacyNote('../../evil', { file_uuid: 'f-evil', original_name: 'evil.txt' });
  const dir = await first({ extraNotes: [bad] });
  assert.equal(summary().files, 2);
  assert.equal(readJson(dir, 'files_failed')[0].error, 'неверный номер примечания');
  assert.equal(asked('/v1.0/files/f-evil'), 0);
  assert.deepEqual(filesIn(dir), ['5', '7']);
});

// ── старые вложения: file_uuid нет, файл отдаёт сам аккаунт по имени ──

test('старое вложение качается со своего аккаунта, в корзину токен не уходит', async () => {
  const note = legacyNote(91001, { file_name: '1yPs_Snimok ekrana.png', original_name: 'Снимок экрана.png' });
  const dir = await first({ extraNotes: [note] });
  assert.equal(summary().files, 3);
  assert.equal(summary().files_failed, 0);
  assert.equal(fileText(dir, 91001), 'LEGACY:1yPs_Snimok ekrana.png');
  assert.equal(asked('/download/1yPs_Snimok%20ekrana.png'), 1);
  assert.equal(source.counter.legacyBodies, 1);
  assert.equal(source.counter.legacyAuth, 0);
  assert.equal(asked('/v1.0/files/null') + asked('/v1.0/files/undefined'), 0);
});

test('старое вложение: удалённое, без имени и с негодным именем — в сбои; за негодным именем не ходим', async () => {
  const extraNotes = [
    legacyNote(91002, { file_name: 'old.pdf', original_name: 'Акт.pdf' }),
    legacyNote(91003, { original_name: 'Пусто.txt' }),
    legacyNote(91004, { file_name: '..', original_name: 'a.png' }),
    legacyNote(91005, { file_name: 'x\ud800.png', original_name: 'b.png' }),
  ];
  const dir = await first({ extraNotes, legacyGone: new Set(['old.pdf']) });
  assert.equal(summary().files, 2);
  assert.deepEqual(reasons(dir), {
    91002: 'удалён в ОМА',
    91003: 'у примечания нет файла',
    91004: 'неверное имя файла',
    91005: 'неверное имя файла',
  });
  assert.equal(source.counter.legacyBodies, 0);
  const fromAccount = source.requests.filter(
    r => r.url.host === 'agency.amocrm.ru' && /^\/download/.test(r.url.pathname),
  );
  assert.deepEqual(
    fromAccount.map(r => r.url.pathname),
    ['/download/old.pdf'],
  );
});

test('истекла подпись ссылки корзины — сразу новая ссылка; дважды подряд — файл спросит следующий проход', async () => {
  const name = 'scan.pdf';
  const extraNotes = [legacyNote(91006, { file_name: name, original_name: 'Скан.pdf' })];
  let dir = await first({ extraNotes, bucketExpired: new Map([[name, 1]]) });
  assert.equal(summary().files_failed, 0);
  assert.equal(fileText(dir, 91006), `LEGACY:${name}`);
  assert.equal(asked(`/download/${name}`), 2);

  dir = await first({ extraNotes, bucketExpired: new Map([[name, 2]]) });
  assert.equal(summary().files_soft, 1);
  assert.equal(readJson(dir, 'files_failed')[0].soft, true);
  assert.deepEqual(reasons(dir), { 91006: 'ссылка ОМА на файл не открылась (403)' });
  assert.equal(source.counter.legacyBodies, 2, 'не больше одного повтора');

  await again({ extraNotes });
  assert.equal(fileText(dir, 91006), `LEGACY:${name}`);
  assert.equal(summary().files_soft, 0);
});

test('сбой прежних правил скачивания и мягкий сбой спрашиваются снова, окончательный нынешний — нет', async () => {
  const pass = async failed => {
    const dir = await first({}, { files: 'none' });
    writeJson(dir, 'files_failed', failed);
    await again({}, { settings: { pipelines: [{ id: 1 }], files: 'all', loose: false, users: {} } });
    return [asked('/v1.0/files/f-103'), asked('/v1.0/files/f-104'), summary().files_failed];
  };
  const old = { note_id: 5, name: 'contract.pdf', error: 'ОМА 400 на drive-b.amocrm.ru/v1.0/files/null: {…}' };
  const soft = { note_id: 7, name: 'brief.docx', error: 'истекла подпись', v: FILES_VERSION, soft: true };
  assert.deepEqual(await pass([old, soft]), [1, 1, 0]);
  assert.deepEqual(await pass([{ ...old, error: 'удалён в ОМА', v: FILES_VERSION }]), [0, 1, 1]);
});
