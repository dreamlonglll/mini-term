import { memo, useState } from 'react';
import {
  type Attachment,
  extensionBadge,
  formatBytes,
  removeAttachment,
  retryAttachment,
  uploadPercent,
} from './relay';
import { useT } from './i18n';

/** 回形针图标(内联 SVG,跟随 currentColor) */
export function PaperclipIcon() {
  return (
    <svg
      className="composer-attach-icon"
      viewBox="0 0 24 24"
      width="18"
      height="18"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48" />
    </svg>
  );
}

/** 换行符号(↵),「+」菜单里用 */
export function NewlineIcon() {
  return (
    <svg
      className="composer-attach-icon"
      viewBox="0 0 24 24"
      width="18"
      height="18"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M20 5v6a3 3 0 0 1-3 3H5M9 10l-4 4 4 4" />
    </svg>
  );
}

function statusText(a: Attachment, t: ReturnType<typeof useT>): string {
  switch (a.state) {
    case 'preparing':
      return t('mirror.attach.preparing');
    case 'queued':
      return t('mirror.attach.queued');
    case 'uploading':
      return t('mirror.attach.uploading', { percent: uploadPercent(a) });
    case 'finalizing':
      return t('mirror.attach.finalizing');
    case 'ready':
      return t('mirror.attach.ready');
    case 'failed':
      return t('mirror.attach.failed');
  }
}

/** 一张附件卡片:缩略图 / 扩展名徽标、名称、大小与状态、进度条、× 删除、失败原因与重试、大文件提醒。 */
const AttachmentCard = memo(function AttachmentCard({
  paneId,
  attachment: a,
  locked,
}: {
  paneId: string;
  attachment: Attachment;
  /** 指令在途时锁住删除 / 重试:回执要按这批附件收拾 */
  locked: boolean;
}) {
  const t = useT();
  // 缩略图解码失败(如 Android Chrome 里的 HEIC):退回扩展名徽标
  const [thumbBroken, setThumbBroken] = useState(false);
  const showThumb = a.isImage && a.previewUrl && !thumbBroken;
  const busy = a.state === 'uploading' || a.state === 'finalizing';
  const percent = uploadPercent(a);

  return (
    <div className={`attach-card is-${a.state}`} role="listitem">
      <div className="attach-thumb">
        {showThumb ? (
          <img src={a.previewUrl} alt="" draggable={false} onError={() => setThumbBroken(true)} />
        ) : (
          <span className="attach-ext">{extensionBadge(a.name)}</span>
        )}
      </div>
      <div className="attach-body">
        <div className="attach-name" title={a.name}>
          {a.name}
        </div>
        <div className="attach-meta">
          <span>{formatBytes(a.size)}</span>
          <span className="attach-status">{statusText(a, t)}</span>
        </div>
      </div>
      <button
        type="button"
        className="attach-remove"
        aria-label={t('mirror.attach.remove', { name: a.name })}
        title={t('mirror.attach.remove', { name: a.name })}
        disabled={locked}
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => removeAttachment(paneId, a.id)}
      >
        <span aria-hidden="true">×</span>
      </button>
      {a.state === 'failed' && (
        <div className="attach-fail">
          <span className="attach-fail-text">
            {t(`mirror.attach.fail.${a.reason ?? 'writeFailed'}`)}
            {a.detail ? ` (${a.detail})` : ''}
          </span>
          <button
            type="button"
            className="attach-retry"
            disabled={locked}
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => retryAttachment(paneId, a.id)}
          >
            {t('mirror.attach.retry')}
          </button>
        </div>
      )}
      {a.large && a.state !== 'failed' && a.state !== 'ready' && (
        <div className="attach-warn">{t('mirror.attach.large', { size: formatBytes(a.size) })}</div>
      )}
      {busy && (
        <div
          className="attach-progress"
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={percent}
        >
          <span style={{ width: `${a.state === 'finalizing' ? 100 : percent}%` }} />
        </div>
      )}
    </div>
  );
});

/** 输入框上方横向滚动的附件卡片行。 */
export const AttachmentStrip = memo(function AttachmentStrip({
  paneId,
  attachments,
  locked,
}: {
  paneId: string;
  attachments: readonly Attachment[];
  locked: boolean;
}) {
  const t = useT();
  if (attachments.length === 0) return null;
  return (
    <div className="composer-attachments" role="list" aria-label={t('mirror.attach.listLabel')}>
      {attachments.map((a) => (
        <AttachmentCard key={a.id} paneId={paneId} attachment={a} locked={locked} />
      ))}
    </div>
  );
});
