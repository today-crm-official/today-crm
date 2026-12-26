// today CRM: текст ошибки запроса. Ошибки CRM — по-русски, на другом языке — перевод из словаря. 401 без ответа CRM
// приходит от замка сервера (пароль входа на сайт в окне браузера), а не от входа сотрудника.
import { t } from './i18n.ts';

export const errorText = (status: number, data?: { error?: string } | null) =>
  data?.error
    ? t(data.error)
    : status === 401
      ? t('Сервер не пустил: нужен пароль входа на сайт')
      : t('Ошибка {0}', { 0: status });
