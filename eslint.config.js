import js from '@eslint/js';
import globals from 'globals';
import reactHooks from 'eslint-plugin-react-hooks';
import tseslint from 'typescript-eslint';

const unused = ['error', { argsIgnorePattern: '^_', ignoreRestSiblings: true }];

export default [
  {
    ignores: [
      'dist',
      'connectors/telegram/dist',
      'data',
      'node_modules',
      'vendor',
      'test-results',
      'playwright-report',
      '.explore.mjs',
      '.steps.js',
      // сборка серверной части на Rust
      'rust/target',
    ],
  },
  js.configs.recommended,
  {
    rules: {
      // пустой catch — осознанное «по возможности»: localStorage, разбор JSON с запасным значением, буфер обмена
      'no-empty': ['error', { allowEmptyCatch: true }],
      // { лишнее, ...остальное } — способ убрать поле
      'no-unused-vars': unused,
    },
  },
  {
    files: ['src/**/*.{js,jsx,ts,tsx}'],
    languageOptions: { globals: globals.browser, parserOptions: { ecmaFeatures: { jsx: true } } },
    plugins: { 'react-hooks': reactHooks },
    rules: { 'react-hooks/rules-of-hooks': 'error', 'react-hooks/exhaustive-deps': 'error' },
  },
  {
    files: ['src/**/*.{ts,tsx}', 'connectors/telegram/*.ts'],
    languageOptions: { parser: tseslint.parser },
    plugins: { '@typescript-eslint': tseslint.plugin },
    rules: {
      // Имена типов и параметры сигнатур проверяют TypeScript и правило с поддержкой типов.
      'no-undef': 'off',
      'no-unused-vars': 'off',
      '@typescript-eslint/no-unused-vars': unused,
      '@typescript-eslint/no-explicit-any': 'error',
    },
  },
  {
    files: ['connectors/telegram/*.ts'],
    rules: {
      // Правило TypeScript отличает перегрузки запросов к CRM от повторного объявления функции.
      'no-redeclare': 'off',
      '@typescript-eslint/no-redeclare': 'error',
    },
  },
  {
    files: [
      'scripts/**/*.mjs',
      'deploy/**/*.mjs',
      'connectors/**/*.mjs',
      'tools/**/*.js',
      'tests/**/*.js',
      '*.config.js',
    ],
    languageOptions: { globals: globals.node },
  },
  // e2e: код теста в Node, колбэки page.evaluate — в браузере
  { files: ['e2e/**/*.js'], languageOptions: { globals: { ...globals.node, ...globals.browser } } },
];
