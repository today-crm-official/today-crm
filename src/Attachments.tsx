// today CRM: файлы записи — список со скачиванием и кнопка «Прикрепить файл». До 15 МБ на файл, можно несколько сразу.
import type { ChangeEvent } from 'react';
import type { EntityKind, RecordAttachment } from './types/api.ts';
import { useRef, useState } from 'react';
import { t } from './i18n.ts';
import { Download, Attach, Add } from './icons.tsx';
import FileTypeIcon from './file-type.tsx';
import { appPath } from './app-base.ts';
import { MAX_FILE_BYTES, uploadAttachment } from './deal-files.ts';
import './attachments.css';

type Props = {
  entityType: EntityKind;
  entityId: number;
  items?: RecordAttachment[];
  canUpload?: boolean;
  onUploaded: () => Promise<void> | void;
  onError: (error: unknown) => void;
};

const KILO = 1024;
const MEGA = KILO * KILO;
// размер для подписи: байты, килобайты целыми, мегабайты с одним знаком
function fileSize(bytes: number) {
  if (bytes < KILO) return t('{0} Б', { 0: bytes });
  if (bytes < MEGA) return t('{0} КБ', { 0: Math.round(bytes / KILO) });
  return t('{0} МБ', { 0: (bytes / MEGA).toFixed(1) });
}
// пустой файл и файл больше 15 МБ не отправляем: сервер их всё равно не примет
function checkFile(file: File) {
  if (!file.size || file.size > MAX_FILE_BYTES) throw new Error(t('Файл должен быть непустым и не больше 15 МБ'));
}

function FileLink({ file }: { file: RecordAttachment }) {
  return (
    <a className="attachment-item" href={appPath(`/api/attachments/${file.id}/download`)} download={file.filename}>
      <span className="attachment-icon">
        <FileTypeIcon file={file} size="lg" />
      </span>
      <span className="attachment-meta">
        <strong>{file.filename}</strong>
        <small>
          {fileSize(file.byte_size)} · {file.author || t('Система')}
        </small>
      </span>
      <Download size="md" />
    </a>
  );
}

// canUpload=false: нет права files.upload — список файлов без кнопки «Прикрепить файл»
export default function Attachments({
  entityType,
  entityId,
  items = [],
  onUploaded,
  onError,
  canUpload = true,
}: Props) {
  const picker = useRef<HTMLInputElement>(null);
  const [uploading, setUploading] = useState(false);
  // файлы уходят по одному; первая ошибка останавливает остальные и показывается, список обновляется после всех
  const attach = async ({ target }: ChangeEvent<HTMLInputElement>) => {
    const chosen = Array.from(target.files ?? []);
    if (!chosen.length) return;
    setUploading(true);
    const sendAll = async () => {
      for (const file of chosen) {
        checkFile(file);
        await uploadAttachment(entityType, entityId, file);
      }
      return onUploaded();
    };
    await sendAll()
      .catch(onError)
      .finally(() => {
        target.value = ''; // тот же файл можно выбрать снова
        setUploading(false);
      });
  };
  return (
    <div className="attachments">
      <div className="attachments-head">
        <span>
          <Attach size="sm" /> {t('Файлы ·')} {items.length}
        </span>
        {canUpload && (
          <>
            <input ref={picker} type="file" multiple hidden onChange={attach} />
            <button className="btn btn-primary" disabled={uploading} onClick={() => picker.current?.click()}>
              <Add size="sm" />
              {uploading ? t('Загрузка…') : t('ПРИКРЕПИТЬ ФАЙЛ')}
            </button>
          </>
        )}
      </div>
      {items.length > 0 ? (
        <div className="attachments-list">
          {items.map(file => (
            <FileLink key={file.id} file={file} />
          ))}
        </div>
      ) : (
        <div className="attachments-empty">
          <Attach size="xl" />
          <strong>{t('Файлов пока нет')}</strong>
          {canUpload && <span>{t('Прикрепите документ, изображение или другой файл к этой записи.')}</span>}
        </div>
      )}
    </div>
  );
}
