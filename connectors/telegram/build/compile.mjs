import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { sourceHash } from '../runtime.mjs';

const hash = sourceHash();
execFileSync(
  process.execPath,
  [
    fileURLToPath(new URL('../../../node_modules/typescript/bin/tsc', import.meta.url)),
    '-p',
    'connectors/telegram',
    '--noEmit',
    'false',
    '--noEmitOnError',
    '--rewriteRelativeImportExtensions',
    '--sourceMap',
    '--outDir',
    'connectors/telegram/dist',
  ],
  { stdio: 'inherit' },
);
writeFileSync(new URL('../dist/sources.sha256', import.meta.url), hash);
