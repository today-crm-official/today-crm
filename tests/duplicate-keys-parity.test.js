// Снимок ключей на вымышленных примерах: скрипты и тесты (здесь) и сервер (rust/crates/crm-core/tests/sql.rs,
// duplicate_keys_golden) дают одно и то же. Изменение ключа может пропустить дубль в старой базе.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  companyKey,
  emailKeys,
  innKey,
  isInnField,
  personKey,
  phoneKeys,
  siteKey,
} from '../scripts/lib/duplicate-keys.mjs';

const golden = JSON.parse(readFileSync(new URL('./duplicate-keys-golden.json', import.meta.url), 'utf8'));

test('ключи дублей совпадают со снимком загрузчиков', () => {
  assert.equal(golden.length, 46);
  for (const { raw, keys } of golden) {
    const js = {
      phone: phoneKeys(raw),
      email: emailKeys(raw),
      site: siteKey(raw),
      person: personKey(raw),
      inn: innKey(raw),
      company: companyKey(raw),
      inn_field: isInnField(raw),
    };
    assert.deepEqual(js, keys, `пример «${raw}»`);
  }
});
