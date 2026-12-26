// Журнал SQL читают, пока сервер в него пишет: недописанная строка ждёт следующего вызова
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { appendFileSync } from 'node:fs';
import { sqlTrace } from './sql-trace.mjs';

test('строка, записанная наполовину, приходит целиком в следующий раз', () => {
  const trace = sqlTrace();
  const file = trace.env.TODAY_CRM_SQL_TRACE;
  const second = Buffer.from(JSON.stringify("SELECT 'счёт'") + '\n');
  const cut = second.indexOf('ё') + 1; // середина двухбайтной буквы
  appendFileSync(file, Buffer.concat([Buffer.from('"SELECT 1"\n'), second.subarray(0, cut)]));
  assert.deepEqual(trace.take(), ['SELECT 1']);
  assert.deepEqual(trace.take(), []);
  appendFileSync(file, second.subarray(cut));
  assert.deepEqual(trace.take(), ["SELECT 'счёт'"]);
  trace.close();
});
