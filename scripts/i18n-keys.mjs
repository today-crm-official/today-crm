#!/usr/bin/env node
// today CRM: все ключи перевода из кода — t('…') и tr('…') — и сколько из них есть в словарях en и sr.
//   node scripts/i18n-keys.mjs            — сводка
//   node scripts/i18n-keys.mjs --missing en — ключи без перевода на английский (по одному на строку, JSON)
import { join } from 'node:path';
import { readFileSync, readdirSync } from 'node:fs';
import { traverse } from '@babel/core';
import { parse } from './i18n-parse.mjs';
import en from '../src/i18n/en.ts';
import sr from '../src/i18n/sr.ts';

// Тексты самих отчётов переводит сервер: rust/crates/crm-server/src/heavy/report/cards/translations.rs
export function collectKeys(dir = new URL('../src/', import.meta.url).pathname) {
  const keys = new Set();
  const list = readdirSync(dir, { recursive: true }).map(n => join(dir, n));
  for (const path of list) {
    const name = path.split('/').pop();
    if (!/\.([jt]sx?|mjs)$/.test(name) || name === 'i18n.ts') continue;
    const code = readFileSync(path, 'utf8');
    if (!/\b(t|tr)\(/.test(code)) continue;
    const ast = parse(code, name);
    traverse(ast, {
      CallExpression(path) {
        const c = path.node.callee;
        if (!['t', 'tr'].includes(c.name)) return;
        const a = path.node.arguments[0];
        if (a?.type === 'StringLiteral') keys.add(a.value);
      },
    });
  }
  return [...keys].sort();
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const keys = collectKeys();
  const at = process.argv.indexOf('--missing');
  if (at >= 0) {
    const dict = { en, sr }[process.argv[at + 1]];
    for (const k of keys) if (!dict[k]) console.log(JSON.stringify(k));
  } else
    console.log(`ключей ${keys.length}; en: ${keys.filter(k => en[k]).length}; sr: ${keys.filter(k => sr[k]).length}`);
}
