/* global Response, URLSearchParams */
// Поддельный портал Битрикс24: два направления, одна сделка с двумя контактами и компанией, лид этой сделки и лид без
// неё, комментарий на второй странице, звонок, письмо, встреча, задача и два файла. Отвечает и на пакеты.
export const BITRIX_BASE = 'https://test-migration.bitrix24.ru';
export const BITRIX_KEY = 'test_only_984392';
export const BITRIX_HOOK = BITRIX_BASE + '/rest/7/' + BITRIX_KEY + '/';

const date = '2026-02-12T10:00:00+03:00';
const common = {
  ASSIGNED_BY_ID: '7',
  CREATED_BY_ID: '7',
  DATE_CREATE: date,
  DATE_MODIFY: date,
  SOURCE_ID: 'WEB',
  CURRENCY_ID: 'EUR',
};
const deal = {
  ...common,
  ID: '9',
  TITLE: 'Договор',
  OPPORTUNITY: '150.75',
  STAGE_ID: 'NEW',
  CONTACT_ID: '3',
  COMPANY_ID: '5',
  LEAD_ID: '9',
  UF_CRM_RATE: '1',
  UF_CRM_COST: 0,
  UF_CRM_PAY: '200|EUR',
  UF_CRM_FILE: { id: 99, downloadUrl: '/legacy?auth=' + BITRIX_KEY },
};
const contacts = [
  {
    ID: '3',
    NAME: 'Олег',
    EMAIL: [{ VALUE: 'person@example.test' }],
    PHONE: [{ VALUE: '+7 912 222 33 44' }],
    COMPANY_ID: '5',
  },
  { ID: '4', NAME: 'Вера', PHONE: [{ VALUE: '+7 916 222 33 44' }] },
  { ID: '8', NAME: 'Олег', EMAIL: [{ VALUE: 'PERSON@example.test' }] },
];

function answer(portal, method, p) {
  const result = value => ({ result: value });
  switch (method) {
    case 'crm.category.list':
      return result({
        categories: [
          { id: 0, name: 'Основное направление', sort: 1 },
          { id: 4, name: 'Опт', sort: 2 },
        ],
      });
    case 'user.get':
      return p.start
        ? result([{ ID: '8', NAME: 'Иван' }])
        : { result: [{ ID: '7', NAME: 'Владелец', EMAIL: 'admin@example.test' }], next: 50 };
    case 'crm.status.list': {
      const entity = p.filter.ENTITY_ID;
      if (entity === 'SOURCE') return result([{ STATUS_ID: 'WEB', NAME: 'Сайт' }]);
      return result(
        ['NEW', entity === 'STATUS' ? 'CONVERTED' : 'WON', 'LOSE'].map((name, i) => ({
          STATUS_ID: name,
          NAME: name,
          SORT: i,
          SEMANTICS: [null, 'S', 'F'][i],
        })),
      );
    }
    case 'crm.deal.fields':
      return result({
        UF_CRM_RATE: { type: 'enumeration', formLabel: 'Тариф', items: [{ ID: '1', VALUE: 'Первый' }] },
        UF_CRM_COST: { type: 'double', title: 'Расход' },
        UF_CRM_PAY: { type: 'money', title: 'Платёж' },
        UF_CRM_FILE: { type: 'file', title: 'Договор' },
      });
    case 'crm.company.fields':
    case 'crm.contact.fields':
    case 'crm.lead.fields':
      return result({});
    case 'crm.deal.list': {
      if ('>LEAD_ID' in p.filter) return result([{ ID: '9', LEAD_ID: '9' }]);
      const rows = p.filter.CATEGORY_ID === 0 ? [deal] : [];
      return { result: rows, total: rows.length };
    }
    case 'crm.lead.list':
      return result(
        ['9', '10'].map(ID => ({
          ...common,
          ID,
          TITLE: 'Лид ' + ID,
          STATUS_ID: 'CONVERTED',
          NAME: 'Юрий',
          PHONE: [{ VALUE: '+7 916 111 22 33' }],
        })),
      );
    case 'crm.contact.list':
      return result(contacts.filter(c => !p.filter['@ID'] || p.filter['@ID'].includes(c.ID)));
    case 'crm.company.list':
      return result([
        {
          ID: '5',
          TITLE: 'Компания',
          PHONE: [{ VALUE: '+7 911 123 45 67' }],
          EMAIL: [{ VALUE: 'office@example.test' }],
        },
      ]);
    case 'crm.deal.contact.items.get':
      return result([
        { CONTACT_ID: '3', IS_PRIMARY: 'Y' },
        { CONTACT_ID: '4', IS_PRIMARY: 'N' },
      ]);
    case 'crm.timeline.comment.list':
      if (p['filter[ENTITY_TYPE]'] !== 'deal') return result([]);
      return Number(p.start)
        ? result([{ ID: '12', CREATED: date, COMMENT: 'Вторая страница' }])
        : {
            next: 50,
            result: [
              {
                ID: '11',
                CREATED: date,
                AUTHOR_ID: 7,
                COMMENT: 'Комментарий',
                FILES: { 44: { id: 44, name: 'Текст.txt', urlDownload: portal + '/disk/downloadFile/44/' } },
              },
            ],
          };
    case 'crm.activity.list':
      return result(
        p['filter[BINDINGS][0][OWNER_TYPE_ID]'] === '2'
          ? [1, 2, 4, 3].map(TYPE_ID => ({
              ID: TYPE_ID,
              TYPE_ID,
              SUBJECT: 'Дело ' + TYPE_ID,
              DIRECTION: 1,
              RESPONSIBLE_ID: 7,
              AUTHOR_ID: 7,
              CREATED: date,
              ASSOCIATED_ENTITY_ID: 22,
            }))
          : [],
      );
    case 'tasks.task.list':
      return result({
        tasks:
          p['filter[UF_CRM_TASK]'] === 'D_9'
            ? [
                {
                  id: '22',
                  title: 'Задача',
                  status: '5',
                  closedDate: date,
                  createdDate: date,
                  ufCrmTask: ['D_9'],
                  responsibleId: '7',
                },
              ]
            : [],
      });
    case 'disk.file.get':
      return result({ NAME: 'Текст.txt', SIZE: '4', DOWNLOAD_URL: portal + '/rest/download.json?auth=' + BITRIX_KEY });
    case 'crm.item.get':
      return result({
        item: {
          UF_CRM_FILE: {
            id: 99,
            name: 'поле.txt',
            urlMachine: portal + '/rest/crm.controller.item.getFile.json?token=' + BITRIX_KEY,
          },
        },
      });
    case 'batch': {
      const values = {},
        next = {};
      for (const [k, v] of Object.entries(p.cmd)) {
        const [name, query] = v.split('?');
        const page = answer(portal, name, Object.fromEntries(new URLSearchParams(query)));
        values[k] = page.result;
        if (page.next) next[k] = page.next;
      }
      return result({ result: values, result_next: next, result_error: [] });
    }
    default:
      throw new Error('Неожиданный метод ' + method);
  }
}

// Ответ на запрос к порталу. calls — методы, files — пути скачанных файлов. unauthorized — вебхук отозван, limited —
// на ближайший запрос портал ответит, что лимит исчерпан.
export function fakeBitrix() {
  const portal = { calls: [], files: [], unauthorized: false, limited: false };
  portal.reply = (url, { method, body }) => {
    if (method === 'GET') {
      portal.files.push(url.pathname);
      return new Response('file', { headers: { 'Content-Type': 'text/plain' } });
    }
    const name = url.pathname
      .split('/')
      .pop()
      .replace(/\.json$/, '');
    portal.calls.push(name);
    // Портал повторяет вебхук в тексте ошибки: наружу он уйти не должен.
    const refuse = (error, status) => Response.json({ error, error_description: BITRIX_HOOK }, { status });
    if (portal.unauthorized) return refuse('INVALID_CREDENTIALS', 401);
    if (portal.limited) {
      portal.limited = false;
      return refuse('QUERY_LIMIT_EXCEEDED', 200);
    }
    return Response.json(answer(url.origin, name, JSON.parse(body)));
  };
  return portal;
}
