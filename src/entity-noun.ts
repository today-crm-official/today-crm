// «контакт / контакта / контактов» и т. п. — отдельным модулем: шапка списка в main.tsx не тянет весь экран списков
const labels: Record<'contact' | 'company' | 'all', [one: string, few: string, many: string]> = {
  contact: ['контакт', 'контакта', 'контактов'],
  company: ['компания', 'компании', 'компаний'],
  all: ['запись', 'записи', 'записей'],
};
export const entityNoun = (kind: keyof typeof labels, count: number) => tn(count, ...labels[kind]);
import { tn } from './i18n.ts';
