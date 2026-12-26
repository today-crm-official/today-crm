import { test } from './cloud-telegram-test.js';
import assert from 'node:assert/strict';
import { ADMIN_LOGIN, startApi } from './api-harness.mjs';
import { enter, withServer } from './comms-kit.mjs';

test('облако: подключение Telegram доступно владельцу до появления диалогов', async () => {
  process.env.TODAY_CRM_TELEGRAM_PORTAL = '1';
  const { admin, owner, addMember } = await startApi('telegram-menu');
  assert.equal(owner.chats, false);
  assert.equal(owner.telegram_portal, true);
  assert.equal((await admin.get('/me')).telegram_portal, true);
  assert.equal((await admin.logIn(ADMIN_LOGIN)).telegram_portal, true);
  const { client } = await addMember('Менеджер');
  assert.equal((await client.get('/me')).telegram_portal, undefined);
  // своя установка, без портала облака
  await withServer({ TODAY_CRM_TELEGRAM_PORTAL: undefined }, async base => {
    const call = await enter(base, ADMIN_LOGIN);
    assert.equal((await call('/me')).telegram_portal, undefined);
  });
});
