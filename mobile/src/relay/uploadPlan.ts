/**
 * 输入框附件上传的纯逻辑(零运行时依赖,只 import protocol.ts 里的常量;
 * `tests/mobilePureLogic.test.cjs` 直接引用)。store、计时器与读文件在 `upload.ts`,
 * 图片压缩的 DOM 部分在 `../imageCompress.ts`。
 *
 * 附件卡片的状态机:
 *
 *   preparing ──prepared──▶ queued ──start──▶ uploading ──allSent──▶ finalizing ──ready──▶ ready
 *   (压缩图片)              (排队等前面的)     (停等分块,progress)    (等 uploadResult)
 *        任一未失败的状态 ──fail(reason)──▶ failed ──retry(新 uploadId,清零自动重排计数)──▶ queued
 *        uploading / finalizing ──interrupted(断线 / 桌面掉线)──▶ queued(新 uploadId,计数 +1)
 *                                                   └─ 已自动重排满 3 次 ──▶ failed
 *
 * 多个文件按顺序逐个上传;失败一律整份重传(不做续传),重传换新的 uploadId。
 * 断线自动重排是安全的:上传本身没有副作用(要等指令发出才写进终端),旧 uploadId
 * 由 upload.ts 在链路恢复后补发 uploadCancel。
 */
import type { CommandFailReason, UploadFailReason } from '../protocol';
import { UPLOAD_CHUNK_BYTES } from '../protocol.ts';

// ---------------------------------------------------------------------------
// 分块规划
// ---------------------------------------------------------------------------

/** 一个文件要切几块(size = 0 为 0 块:桌面端确认 begin 后直接回 uploadResult)。 */
export function chunkCount(size: number, chunkBytes: number = UPLOAD_CHUNK_BYTES): number {
  if (!(size > 0)) return 0;
  return Math.ceil(size / chunkBytes);
}

export interface ChunkRange {
  seq: number;
  offset: number;
  length: number;
}

/** 第 seq 块的字节区间;越界返回 null。 */
export function chunkRange(
  seq: number,
  size: number,
  chunkBytes: number = UPLOAD_CHUNK_BYTES,
): ChunkRange | null {
  if (!Number.isInteger(seq) || seq < 0 || seq >= chunkCount(size, chunkBytes)) return null;
  const offset = seq * chunkBytes;
  return { seq, offset, length: Math.min(chunkBytes, size - offset) };
}

/** 整个文件的分块表(测试与调试用;上传时按 seq 逐块取 `chunkRange`,不预先展开)。 */
export function planChunks(size: number, chunkBytes: number = UPLOAD_CHUNK_BYTES): ChunkRange[] {
  const out: ChunkRange[] = [];
  const n = chunkCount(size, chunkBytes);
  for (let seq = 0; seq < n; seq += 1) {
    out.push({ seq, offset: seq * chunkBytes, length: Math.min(chunkBytes, size - seq * chunkBytes) });
  }
  return out;
}

/** 收到 `uploadAck{nextSeq}` 时桌面端已确认的字节数(进度条用)。 */
export function ackedBytes(
  nextSeq: number,
  size: number,
  chunkBytes: number = UPLOAD_CHUNK_BYTES,
): number {
  if (!(nextSeq > 0) || !(size > 0)) return 0;
  return Math.min(nextSeq * chunkBytes, size);
}

// ---------------------------------------------------------------------------
// base64
// ---------------------------------------------------------------------------

/**
 * 每段原始字节数:3 的倍数,各段单独编码后直接拼接仍是合法的标准 base64(中间不出 `=`);
 * 也远低于 `String.fromCharCode.apply` 的实参个数上限(JSC 约 65536),大数组不会爆栈。
 */
const BASE64_SEGMENT_BYTES = 3 * 8192;

/** 原始字节 → 标准 base64(不依赖 FileReader.readAsDataURL,不把整个文件读进内存)。 */
export function bytesToBase64(bytes: Uint8Array): string {
  const parts: string[] = [];
  for (let i = 0; i < bytes.length; i += BASE64_SEGMENT_BYTES) {
    const seg = bytes.subarray(i, i + BASE64_SEGMENT_BYTES);
    parts.push(btoa(String.fromCharCode.apply(null, seg as unknown as number[])));
  }
  return parts.join('');
}

// ---------------------------------------------------------------------------
// 图片压缩判定(DOM 部分在 imageCompress.ts)
// ---------------------------------------------------------------------------

/** 压缩后长边上限(像素) */
export const COMPRESS_MAX_EDGE = 2048;
/** 体积超过它的图片即使尺寸不大也压一遍 */
export const COMPRESS_MIN_BYTES = 2 * 1024 * 1024;
/** `canvas.toBlob('image/jpeg', q)` 的质量 */
export const COMPRESS_QUALITY = 0.85;
/**
 * canvas 像素面积上限:iOS Safari 超过 16,777,216(4096²)直接画不出来(toBlob 得到 null)。
 * 长边 2048 时远够不着,留着防极端宽高比与将来调大长边。
 */
export const CANVAS_MAX_AREA = 16_777_216;

const COMPRESSIBLE_MIMES = new Set(['image/jpeg', 'image/jpg', 'image/pjpeg', 'image/png', 'image/webp']);

/** 只有 jpeg / png / webp 才考虑压缩;GIF(可能是动图)、HEIC 等一律原样上传。 */
export function isCompressibleMime(mime: string): boolean {
  return COMPRESSIBLE_MIMES.has(mime.trim().toLowerCase());
}

/** 解码出宽高后判定要不要压:长边 > 2048 或体积 > 2 MB。 */
export function shouldCompress(mime: string, size: number, width: number, height: number): boolean {
  if (!isCompressibleMime(mime)) return false;
  return Math.max(width, height) > COMPRESS_MAX_EDGE || size > COMPRESS_MIN_BYTES;
}

/** 等比缩放到长边 ≤ maxEdge、面积 ≤ maxArea(只缩不放),宽高至少 1。 */
export function fitLongEdge(
  width: number,
  height: number,
  maxEdge: number = COMPRESS_MAX_EDGE,
  maxArea: number = CANVAS_MAX_AREA,
): { width: number; height: number } {
  const w = Math.max(1, Math.round(width));
  const h = Math.max(1, Math.round(height));
  let scale = Math.min(1, maxEdge / Math.max(w, h));
  if (w * h * scale * scale > maxArea) scale = Math.sqrt(maxArea / (w * h));
  // floor 而不是 round:面积卡在上限附近时 round 可能把它推过线
  return { width: Math.max(1, Math.floor(w * scale)), height: Math.max(1, Math.floor(h * scale)) };
}

/** 压缩结果能不能用:为空(toBlob 失败)或不比原文件小,就传原文件。 */
export function acceptCompressedResult(originalSize: number, resultSize: number | null): boolean {
  return resultSize !== null && resultSize > 0 && resultSize < originalSize;
}

/** 压成 JPEG 后的文件名:扩展名换成 `.jpg`(没有扩展名就补上)。 */
export function compressedFileName(name: string): string {
  const trimmed = name.trim() || 'image';
  const dot = trimmed.lastIndexOf('.');
  const base = dot > 0 ? trimmed.slice(0, dot) : trimmed;
  return `${base}.jpg`;
}

// ---------------------------------------------------------------------------
// 展示辅助
// ---------------------------------------------------------------------------

/** 单文件超过它时在卡片上给一条不阻断的「上传可能较慢」提醒(不设硬上限)。 */
export const LARGE_FILE_BYTES = 20 * 1024 * 1024;

export function isLargeFile(size: number): boolean {
  return size > LARGE_FILE_BYTES;
}

/** 人读的大小:1024 进制,10 以下留一位小数(去掉多余的 .0)。 */
export function formatBytes(size: number): string {
  const n = Math.max(0, Math.round(size));
  if (n < 1024) return `${n} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = n / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const text = value < 10 ? value.toFixed(1).replace(/\.0$/, '') : String(Math.round(value));
  return `${text} ${units[unit]}`;
}

/** 非图片卡片上的扩展名徽标:1~5 位字母数字的扩展名转大写,否则 `FILE`。 */
export function extensionBadge(name: string): string {
  const dot = name.lastIndexOf('.');
  if (dot <= 0 || dot === name.length - 1) return 'FILE';
  const ext = name.slice(dot + 1);
  return /^[A-Za-z0-9]{1,5}$/.test(ext) ? ext.toUpperCase() : 'FILE';
}

// ---------------------------------------------------------------------------
// 附件状态机
// ---------------------------------------------------------------------------

export type AttachmentState = 'preparing' | 'queued' | 'uploading' | 'finalizing' | 'ready' | 'failed';

/**
 * 卡片上的失败原因:桌面端 / 中转回的 `UploadFailReason`,加上移动端自己判的几种:
 * timeout = 15 秒没等到确认(或落盘结果迟迟不回);disconnected = 上传途中断线 / 桌面掉线且已自动
 * 重排满 MAX_AUTO_REQUEUES 次,或切了桌面端;
 * readFailed = 读手机上的文件失败;expired = 发送时桌面端说附件已不可用(attachmentNotReady)。
 */
export type AttachmentFailReason =
  | UploadFailReason
  | 'timeout'
  | 'disconnected'
  | 'readFailed'
  | 'expired';

export interface Attachment {
  /** 卡片的本地身份(React key、删除 / 重试都认它);重传时不变 */
  id: string;
  /** 当前这次上传的 uploadId;重传换新的 */
  uploadId: string;
  name: string;
  size: number;
  mime: string;
  isImage: boolean;
  /** 图片缩略图的 object URL(删除 / 发送清理时 revoke) */
  previewUrl?: string;
  state: AttachmentState;
  /** 桌面端已确认的字节数 */
  sentBytes: number;
  reason?: AttachmentFailReason;
  /** 可选错误原文(如 SFTP 报错) */
  detail?: string;
  /** 超过 20 MiB:卡片上给不阻断的提醒 */
  large: boolean;
  /** 上传途中因断线 / 桌面掉线被自动重排的次数(手动重试清零) */
  autoRequeues: number;
}

/** 同一个附件断线自动重排的上限:再断一次就判失败,交给用户手动重试(防死循环) */
export const MAX_AUTO_REQUEUES = 3;

export type AttachmentEvent =
  | { type: 'prepared'; name: string; size: number; mime: string; previewUrl?: string }
  | { type: 'start' }
  | { type: 'progress'; sentBytes: number }
  | { type: 'allSent' }
  | { type: 'ready' }
  | { type: 'fail'; reason: AttachmentFailReason; detail?: string }
  | { type: 'retry'; uploadId: string }
  /** 上传途中与中转断线 / 桌面端掉线:没满上限就换新 uploadId 回队列,满了按 reason 判失败 */
  | { type: 'interrupted'; uploadId: string; reason: AttachmentFailReason };

/**
 * 新选的文件:先进 preparing(图片可能要压缩)。
 * 图片的大文件提醒等压缩完(`prepared` 按实际要上传的大小重算)再定:60 MB 的原图压完
 * 常常只剩 1~2 MB,按原图大小先提醒一下又消失,是误导。
 */
export function newAttachment(
  id: string,
  uploadId: string,
  name: string,
  size: number,
  mime: string,
): Attachment {
  const isImage = mime.toLowerCase().startsWith('image/');
  return {
    id,
    uploadId,
    name,
    size,
    mime,
    isImage,
    state: 'preparing',
    sentBytes: 0,
    large: !isImage && isLargeFile(size),
    autoRequeues: 0,
  };
}

/**
 * 附件状态转移。事件与当前状态不匹配时原样返回同一个对象(调用方据此判「没变」)。
 * - prepared:preparing → queued,换成压缩后的名字 / 大小 / 类型;
 * - start:queued → uploading;progress 只在 uploading 里单调推进;
 * - allSent:uploading → finalizing(字节都确认了,等桌面端落盘);
 * - ready:uploading / finalizing → ready;
 * - fail:除 failed 以外的任何状态(ready 被判失效也走这里);
 * - retry:failed → queued,换新 uploadId、清进度与原因、自动重排计数清零;
 * - interrupted:uploading / finalizing 遇断线 / 桌面掉线 → 没满 MAX_AUTO_REQUEUES 次就
 *   换新 uploadId 回 queued(计数 +1),满了按 reason 判失败。
 */
export function reduceAttachment(a: Attachment, ev: AttachmentEvent): Attachment {
  switch (ev.type) {
    case 'prepared':
      if (a.state !== 'preparing') return a;
      return {
        ...a,
        name: ev.name,
        size: ev.size,
        mime: ev.mime,
        previewUrl: ev.previewUrl,
        large: isLargeFile(ev.size),
        state: 'queued',
        sentBytes: 0,
      };
    case 'start':
      if (a.state !== 'queued') return a;
      return { ...a, state: 'uploading', sentBytes: 0 };
    case 'progress': {
      if (a.state !== 'uploading') return a;
      const next = Math.min(a.size, Math.max(a.sentBytes, ev.sentBytes));
      return next === a.sentBytes ? a : { ...a, sentBytes: next };
    }
    case 'allSent':
      if (a.state !== 'uploading') return a;
      return { ...a, state: 'finalizing', sentBytes: a.size };
    case 'ready':
      if (a.state !== 'uploading' && a.state !== 'finalizing') return a;
      return { ...a, state: 'ready', sentBytes: a.size, reason: undefined, detail: undefined };
    case 'fail':
      if (a.state === 'failed') return a;
      return { ...a, state: 'failed', reason: ev.reason, detail: ev.detail };
    case 'retry':
      if (a.state !== 'failed') return a;
      return {
        ...a,
        uploadId: ev.uploadId,
        state: 'queued',
        sentBytes: 0,
        reason: undefined,
        detail: undefined,
        autoRequeues: 0,
      };
    case 'interrupted':
      if (!isUploadInFlight(a.state)) return a;
      if (a.autoRequeues >= MAX_AUTO_REQUEUES) {
        return { ...a, state: 'failed', reason: ev.reason, detail: undefined };
      }
      return {
        ...a,
        uploadId: ev.uploadId,
        state: 'queued',
        sentBytes: 0,
        reason: undefined,
        detail: undefined,
        autoRequeues: a.autoRequeues + 1,
      };
  }
}

/** 已向桌面端登记、还没出结果(断线 / 桌面掉线时要判失败的那批)。 */
export function isUploadInFlight(state: AttachmentState): boolean {
  return state === 'uploading' || state === 'finalizing';
}

/** 上传进度百分比(0~100 整数)。 */
export function uploadPercent(a: Pick<Attachment, 'size' | 'sentBytes'>): number {
  if (!(a.size > 0)) return 0;
  return Math.max(0, Math.min(100, Math.floor((a.sentBytes / a.size) * 100)));
}

// ---------------------------------------------------------------------------
// 发送条件与回执后的清理
// ---------------------------------------------------------------------------

/**
 * 输入框能不能发:
 * - failed:有附件上传失败(要先重试或移除);
 * - pending:有附件还没就绪(准备 / 排队 / 上传 / 落盘中);
 * - empty:正文为空且没有附件;
 * - ok:可以发(附件全部就绪时正文可以为空)。
 */
export type SendGate = 'ok' | 'empty' | 'pending' | 'failed';

export function attachmentSendGate(
  text: string,
  attachments: readonly Pick<Attachment, 'state'>[],
): SendGate {
  if (attachments.some((a) => a.state === 'failed')) return 'failed';
  if (attachments.some((a) => a.state !== 'ready')) return 'pending';
  if (!text.trim() && attachments.length === 0) return 'empty';
  return 'ok';
}

/** 回执的结论(移动端自己判的「结果未知」也在内:附件原样保留,同草稿规则)。 */
export interface AttachmentReceipt {
  status: 'ok' | 'failed' | 'unknown';
  reason?: CommandFailReason;
}

/**
 * 指令回执落定后附件列表该是什么(`sentUploadIds` = 这条指令带出去的 uploadId):
 * - ok → 清掉本次发出去的附件(期间新加的不动);
 * - failed 且 attachmentNotReady → 本次发出去、仍是就绪态的附件标为失效(expired),
 *   用户可以重试(整份重传)或移除;
 * - 其它失败 / 结果未知 → 原样保留(用户检查后可以再发)。
 * 没有变化时返回同一个数组。
 */
export function attachmentsAfterReceipt(
  list: readonly Attachment[],
  sentUploadIds: readonly string[],
  receipt: AttachmentReceipt,
): readonly Attachment[] {
  if (sentUploadIds.length === 0 || list.length === 0) return list;
  const sent = new Set(sentUploadIds);
  if (receipt.status === 'ok') {
    const kept = list.filter((a) => !sent.has(a.uploadId));
    return kept.length === list.length ? list : kept;
  }
  if (receipt.status === 'failed' && receipt.reason === 'attachmentNotReady') {
    let changed = false;
    const next = list.map((a) => {
      if (!sent.has(a.uploadId) || a.state !== 'ready') return a;
      changed = true;
      return reduceAttachment(a, { type: 'fail', reason: 'expired' });
    });
    return changed ? next : list;
  }
  return list;
}
