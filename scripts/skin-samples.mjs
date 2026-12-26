// today CRM: архивы-образцы наших скинов в формате «Свой скин» (кнопка «скачать образец»
// в каталоге скинов на промо-сайте). Каждый архив — папка <скин>/ с skin.json и картинками; перед упаковкой скин
// проходит ту же проверку, что загрузка в CRM. Архивы собирает системный zip.
// Запуск: node scripts/skin-samples.mjs <папка> [скин…]
import { execFileSync } from 'node:child_process';
import { cpSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { checkSkin, isImageName } from '../src/skins/skin-check.ts';

export const OUR_SKINS = ['winxp', 'gta6', 'barbie', 'newyear'];
const root = new URL('..', import.meta.url).pathname;

const PNG = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const JPEG = Buffer.from([0xff, 0xd8, 0xff]);

// скин и его картинки с диска; проверка скина — та же, что в браузере, пределы картинок — как у сервера
// (rust/crates/crm-server/src/skins.rs): PNG до 1 МБ, подложка JPEG до 2 МБ
export function readOurSkin(id) {
  const raw = JSON.parse(readFileSync(join(root, 'src/skins', `${id}.json`), 'utf8'));
  const { ok, errors, skin } = checkSkin(raw);
  if (!ok) throw new Error(`${id}: ${errors.join('; ')}`);
  const files = new Map();
  for (const name of new Set([skin.logo, ...Object.values(skin.icons || {}), skin.backdrop].filter(Boolean))) {
    const bytes = readFileSync(join(root, 'public/skins', id, name));
    const png = isImageName(name);
    const [head, limit] = png ? [PNG, 1] : [JPEG, 2];
    if (!bytes.subarray(0, head.length).equals(head) || bytes.length > limit * 1024 * 1024)
      throw new Error(`${id}: ${name} — нужна картинка ${png ? 'PNG' : 'JPEG'} до ${limit} МБ`);
    files.set(name, bytes);
  }
  return { raw, files };
}

function pack(id, outDir) {
  const { raw, files } = readOurSkin(id);
  const stage = mkdtempSync(join(tmpdir(), 'skin-sample-'));
  try {
    mkdirSync(join(stage, id));
    writeFileSync(join(stage, id, 'skin.json'), JSON.stringify(raw, null, 2) + '\n');
    for (const name of files.keys()) cpSync(join(root, 'public/skins', id, name), join(stage, id, name));
    const zip = join(outDir, `today-crm-skin-${id}.zip`);
    rmSync(zip, { force: true });
    // -X — без служебных полей macOS, -D — без отдельных записей папок
    execFileSync('zip', ['-r', '-X', '-D', '-q', zip, id], { cwd: stage });
    return zip;
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

if (process.argv[1] && resolve(process.argv[1]) === resolve(new URL(import.meta.url).pathname)) {
  const [out, ...ids] = process.argv.slice(2);
  if (!out) {
    console.error('Запуск: node scripts/skin-samples.mjs <папка> [скин…]');
    process.exit(2);
  }
  mkdirSync(out, { recursive: true });
  for (const id of ids.length ? ids : OUR_SKINS) console.log(pack(id, resolve(out)));
}
