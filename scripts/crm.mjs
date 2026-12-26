#!/usr/bin/env node
// Запуск программы CRM у разработчика и на сервере без Docker: читает .env рядом с package.json и передаёт программе все
// аргументы. Пути data/ и dist/ считаются от папки проекта.
//   node scripts/crm.mjs                      CRM (npm start)
//   node scripts/crm.mjs backup create        служебная команда; список — node scripts/crm.mjs help
//   node scripts/crm.mjs --build              сначала собрать свежую программу (npm run dev)
import { spawn, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { serverBinary } from './lib/crm.mjs';

process.chdir(new URL('..', import.meta.url).pathname);
if (existsSync('.env')) process.loadEnvFile('.env');

const args = process.argv.slice(2);
if (args[0] === '--build') {
  args.shift();
  // версию Rust cargo берёт из rust/rust-toolchain.toml, поэтому папка — rust
  const built = spawnSync('cargo', ['build', '--release', '--locked', '-p', 'crm-server'], {
    cwd: 'rust',
    stdio: 'inherit',
  });
  if (built.error) console.error('Нужен Rust: https://rustup.rs');
  if (built.status !== 0) process.exit(1);
}
const child = spawn(serverBinary(), args, { stdio: 'inherit' });
for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => child.kill(signal));
child.on('exit', (code, signal) => process.exit(code ?? (signal ? 1 : 0)));
