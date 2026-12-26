// Подставляем за один проход: фигурные скобки в имени клиента не становятся командами.
type TemplateValues = Record<'contact' | 'manager' | 'deal', string | null | undefined>;

export function fillMessageTemplate(text: string, { contact, manager, deal }: TemplateValues) {
  const values: Record<string, string | null | undefined> = { имя: contact, менеджер: manager, сделка: deal };
  return text.replace(/\{(имя|менеджер|сделка)\}/gu, (_, key) => values[key] || '');
}
