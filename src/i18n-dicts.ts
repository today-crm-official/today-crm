// today CRM: оба словаря сразу — для проверок. Сервер берёт переводы отчётов и подписей «Отменить» из своих файлов.
// Браузер грузит только словарь своего языка (src/i18n.ts).
import en from './i18n/en.ts';
import sr from './i18n/sr.ts';
import { addDict } from './i18n.ts';

addDict('en', en);
addDict('sr', sr);
