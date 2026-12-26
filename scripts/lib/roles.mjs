// Роли сотрудников для вымышленных баз. Готовые роли (owner, lead, manager, guest) создаёт схема CRM, а «Сотрудник» — это
// роль, которую прежние установки получили при переносе прав: всё, кроме настроек, со всеми или только своими сделками.
const STAFF = [
  'deals.create',
  'deals.edit',
  'deals.delete',
  'deals.export',
  'deals.import',
  'contacts.create',
  'contacts.edit',
  'contacts.delete',
  'contacts.export',
  'contacts.import',
  'tasks.create',
  'tasks.edit',
  'tasks.delete',
  'notes.create',
  'files.upload',
  'see.contact_details',
  'see.files',
  'see.notes',
  'section.base',
  'section.inbox',
  'section.files',
  'reports.day',
  'reports.ceo',
  'reports.rop',
  'reports.compare',
  'reports.control',
  'reports.journal',
];
// сравнение менеджеров и общая база показывают чужие сделки
const OWN = STAFF.filter(right => !['section.base', 'reports.compare'].includes(right));

export const builtinRole = (db, builtin) =>
  db.prepare('SELECT id FROM roles WHERE builtin=?').pluck().get(builtin) ?? null;

export function namedRole(db, { name, rights, dealScope, pipelineScope = 'all' }) {
  const found = db.prepare('SELECT id FROM roles WHERE name=?').pluck().get(name);
  if (found) return found;
  return Number(
    db
      .prepare(
        "INSERT INTO roles (name,kind,rights_json,deal_scope,pipeline_scope,updated_at) VALUES (?,'staff',?,?,?,?)",
      )
      .run(name, JSON.stringify(rights), dealScope, pipelineScope, Date.now()).lastInsertRowid,
  );
}

export const staffRole = (db, dealScope = 'all') =>
  dealScope === 'own'
    ? namedRole(db, { name: 'Сотрудник 2', rights: OWN, dealScope })
    : namedRole(db, { name: 'Сотрудник', rights: STAFF, dealScope: 'all' });
