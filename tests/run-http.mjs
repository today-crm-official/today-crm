/* global process */
// Только тесты, которые ходят в сервер по HTTP: сверка с другой сборкой сервера —
// TODAY_CRM_TEST_SERVER=<программа или команда> npm run test:http. Без переменной — программа из rust/target/release.
import { spawnSync } from 'node:child_process';
import files from './http-files.json' with { type: 'json' };

const result = spawnSync(process.execPath, ['--test', 'tests/http-harness.test.js', ...files], { stdio: 'inherit' });
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;
