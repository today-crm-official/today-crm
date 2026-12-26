// today CRM: число по правилам языка интерфейса — «1 234», «1,234»
import { intlLocale } from './i18n.ts';

export const formatCount = (n: number): string => new Intl.NumberFormat(intlLocale()).format(Number(n) || 0);
