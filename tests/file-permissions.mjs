import { platform } from 'node:process';
import assert from 'node:assert/strict';

export function assertPrivateFile(stat) {
  assert.ok(stat.isFile());
  // В Windows права задаются через ACL, stat.mode не показывает доступ других пользователей.
  if (platform !== 'win32') assert.equal(stat.mode & 0o777, 0o600);
}
