import { parseSync } from '@babel/core';

export function parse(code, filename) {
  // В .ts угловые скобки могут задавать тип, поэтому JSX включаем только там, где он допустим.
  const plugins = filename.endsWith('.ts')
    ? ['typescript']
    : filename.endsWith('.tsx')
      ? ['typescript', 'jsx']
      : ['jsx'];
  return parseSync(code, {
    filename,
    babelrc: false,
    configFile: false,
    sourceType: 'module',
    parserOpts: { plugins },
  });
}
