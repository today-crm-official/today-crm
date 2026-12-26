import type { Records } from './api.ts';
export type Source = 'amo' | 'bitrix24' | 'amo_csv';
export type SourceUser = { id: number | string; name: string; email?: string };
export type UserMapping = { mode: 'me' } | { mode: 'create'; roleId?: number } | { mode: 'user'; userId: number };
export type MigrationOptions = {
  pipelines: { id: number; archive: boolean; targetName?: string | null }[];
  loose: boolean;
  files: 'none' | 'all' | 'open';
  users: Record<string, UserMapping>;
};
export type Overview = {
  pipelines: { id: number; name: string; archived?: boolean; leads?: boolean; deals?: number }[];
  users: SourceUser[];
  deals?: number;
  skipped?: { noId: number; duplicateId: number };
};
export type MigrationProgress = {
  state: 'wait' | 'paused' | 'exporting' | 'exported' | 'loading' | 'done' | 'error';
  id?: number;
  name?: string;
  error?: string;
  done?: number | null;
  total?: number | null;
  exported?: { leads?: number; files_failed?: number; files_retry?: number };
};
export type Merge = {
  kind: keyof Records;
  crmId: number | null;
  names?: string[] | null;
  srcIds: (string | number)[];
  reason: string;
};
export type NameConflict = { id: number; name: string; suggest: string };
export type MigrationPlan = {
  counts: {
    deals: number;
    contacts: number;
    companies: number;
    files: number;
    fileBytes: number;
    tasks: number;
    notes: number;
  };
  merges: Merge[];
  nameConflicts: NameConflict[];
  unmappedUsers: { srcId: string; name: string }[];
  diskNeeded: number;
  diskFree: number;
};
// При опросе сервер присылает только число склеек. Полный список загружается по кнопке.
export type MigrationJob = {
  id: number;
  status:
    | 'connected'
    | 'exporting'
    | 'planned'
    | 'loading'
    | 'done'
    | 'paused_auth'
    | 'failed'
    | 'failed_export'
    | 'cancelled';
  source?: Exclude<Source, 'amo'>;
  accountName: string;
  accountUrl: string;
  error: string;
  overview: Overview | null;
  settings: MigrationOptions;
  pipelines: MigrationProgress[];
  loose: MigrationProgress | null;
  plan: (Omit<MigrationPlan, 'merges'> & { mergeCount: number }) | null;
};
type ReportEntry = Pick<MigrationProgress, 'state' | 'error' | 'name'> & {
  crmName?: string;
  merges?: Merge[];
  opened?: { userId: number }[];
  filesFailed?: { name?: string; note_id: number; retry?: boolean; error: string }[];
  verify?: { rows: { what: string; ok: boolean; amo: number; crm: number; skipped?: number }[] };
};
export type MigrationReport = Pick<
  MigrationJob,
  'id' | 'source' | 'status' | 'accountName' | 'accountUrl' | 'error'
> & {
  seenAt?: string;
  report: {
    pipelines?: ReportEntry[];
    loose?: ReportEntry | null;
    totals?: { contacts: number; merged: number; deals: number; companies: number; failed: number };
  };
};
