/**
 * 输入框附件上传:按 paneId 归档的附件列表 + 逐个停等上传的调度。
 *
 * - 附件卡片的状态机、分块、base64、发送条件与回执清理都在 `uploadPlan.ts`(纯函数,有单测);
 *   这里只管 store、计时器、读文件与收发消息。
 * - 多个文件**按顺序逐个**上传(跨 pane 共用一条队列):先发 `uploadBegin` 等 `uploadAck{nextSeq:0}`,
 *   之后每块 `file.slice().arrayBuffer()` → base64 → `uploadChunk{seq}`,收到 `uploadAck{nextSeq:seq+1}`
 *   才发下一块(停等:中转出站队列按帧数计、满了会断开消费方,连发会把桌面端踢下线)。
 *   全部块确认后等 `uploadResult{ok:true}` 才算就绪。绝不 `readAsDataURL` 整个文件。
 * - 15 秒等不到确认判失败;落盘结果给得宽一些(SSH 远程项目桌面端要再传一趟,整体上限 90 秒)。
 * - 与中转断线 / 桌面端掉线:正在传的那一个换新 uploadId 排回队首、链路恢复后自动重传
 *   (同一附件最多自动重排 3 次,再断判失败;手动重试清零),排队的等链路恢复后继续,就绪的保留。
 *   切换桌面端:正在传的与排队的一起判失败。ack / 落盘结果超时等非断线失败照常判失败。
 *   失败一律整份重传(新 uploadId)。
 * - 指令回执(经 `handleUploadCommandReceipt`,不依赖镜像页是否还开着):ok 清掉本次发出的附件,
 *   attachmentNotReady 把它们标为失效,其它失败 / 结果未知原样保留。
 *
 * 刻意放在独立 store:上传进度一块一更新,不该带动对话列表重渲染。
 */
import { create } from 'zustand';
import type { MobileCommandReceipt, MobileUploadAck, MobileUploadResult } from '../protocol';
import { prepareUploadFile } from '../imageCompress';
import { newRequestId } from './requestId';
import { useRelayStore } from './store';
import { sendToRelay } from './transport';
import {
  type Attachment,
  type AttachmentEvent,
  type AttachmentFailReason,
  ackedBytes,
  attachmentsAfterReceipt,
  bytesToBase64,
  chunkCount,
  chunkRange,
  newAttachment,
  reduceAttachment,
} from './uploadPlan';

/** 等 uploadBegin / 每一块的确认 */
const ACK_TIMEOUT_MS = 15_000;
/**
 * 字节都确认后等落盘结果。本机 / WSL 只是改个名,毫秒级;SSH 远程项目桌面端还要
 * `upload_paste` 传一趟(整体上限 90 秒),桌面端到点会自己回 remoteFailed,这里只兜底。
 */
const RESULT_TIMEOUT_MS = 120_000;

interface UploadStore {
  /** paneId → 该 pane 输入框里的附件(按添加顺序) */
  byPane: Record<string, Attachment[]>;
}

export const useUploadStore = create<UploadStore>(() => ({ byPane: {} }));

/** 附件 id → 要上传的内容(原文件或压缩后的 JPEG);删除 / 发送清理时一并释放 */
const blobs = new Map<string, Blob>();

/** 排队等上传的附件(先进先出;被删 / 状态已变的出队时跳过) */
const queue: Array<{ paneId: string; id: string }> = [];

/** 图片压缩逐个做:同时解码几张大图在 iOS 上很容易把页面内存撑爆 */
let prepareChain: Promise<void> = Promise.resolve();

/** 切换桌面端时递增:那之前选的、还在压缩的文件压完直接判失败,不传给新桌面端 */
let generation = 0;

interface ActiveUpload {
  paneId: string;
  id: string;
  uploadId: string;
  blob: Blob;
  size: number;
  /** 总块数 */
  total: number;
  /** 下一条确认应带的 nextSeq */
  expectSeq: number;
  /** ack = 停等分块中;result = 字节都确认了,等 uploadResult */
  stage: 'ack' | 'result';
  /** 每次开新上传递增:异步读块回来时据此判断自己是否已过期 */
  token: number;
}

let active: ActiveUpload | null = null;
let activeTimer: ReturnType<typeof setTimeout> | null = null;
let tokenSeq = 0;

/**
 * 断线 / 桌面掉线时被放弃、桌面端可能还登记着的 uploadId:链路恢复(收到快照)后补发
 * uploadCancel,让桌面端删掉半截或已落盘却不会再用的文件,不必等它自己过期回收。
 */
const staleUploadIds = new Set<string>();

/** 带附件发出、还在等回执的指令:commandId → 本次带出的 uploadId */
const pendingSends = new Map<string, { paneId: string; uploadIds: string[] }>();

const EMPTY: Attachment[] = [];

function paneList(paneId: string): Attachment[] {
  return useUploadStore.getState().byPane[paneId] ?? EMPTY;
}

function setPaneList(paneId: string, list: Attachment[]) {
  useUploadStore.setState((prev) => {
    const byPane = { ...prev.byPane };
    if (list.length === 0) delete byPane[paneId];
    else byPane[paneId] = list;
    return { byPane };
  });
}

function findAttachment(paneId: string, id: string): Attachment | undefined {
  return paneList(paneId).find((a) => a.id === id);
}

/** 对一个附件施加状态事件;没变化时不写 store。返回施加后的附件(找不到为 undefined)。 */
function applyEvent(paneId: string, id: string, ev: AttachmentEvent): Attachment | undefined {
  const list = paneList(paneId);
  const idx = list.findIndex((a) => a.id === id);
  if (idx < 0) return undefined;
  const next = reduceAttachment(list[idx], ev);
  if (next !== list[idx]) {
    const copy = list.slice();
    copy[idx] = next;
    setPaneList(paneId, copy);
  }
  return next;
}

function releaseAttachment(a: Attachment) {
  blobs.delete(a.id);
  if (a.previewUrl) {
    try {
      URL.revokeObjectURL(a.previewUrl);
    } catch {
      /* 已失效的 URL:忽略 */
    }
  }
}

function createPreviewUrl(blob: Blob): string | undefined {
  try {
    return URL.createObjectURL(blob);
  } catch {
    return undefined;
  }
}

/** 此刻能不能跟桌面端说话:已连接、桌面端在线、桌面端支持附件 */
function linkReady(): boolean {
  const { phase, desktopOnline, supportsAttachments } = useRelayStore.getState();
  return phase === 'connected' && desktopOnline !== false && supportsAttachments;
}

/** 通知桌面端丢弃某次上传;发不出去就记下,链路恢复后补发。 */
function cancelOnDesktop(uploadId: string) {
  if (linkReady()) {
    sendToRelay({ type: 'uploadCancel', uploadId });
  } else {
    staleUploadIds.add(uploadId);
  }
}

function clearActiveTimer() {
  if (activeTimer) {
    clearTimeout(activeTimer);
    activeTimer = null;
  }
}

function armActiveTimer(ms: number) {
  clearActiveTimer();
  const cur = active;
  if (!cur) return;
  activeTimer = setTimeout(() => {
    activeTimer = null;
    if (active !== cur) return;
    failActive('timeout', { cancel: true });
    pumpUploads();
  }, ms);
}

/**
 * 正在传的那一个判失败并让出通道。
 * cancel = 当场发 uploadCancel(桌面端可能还登记着)。
 */
function failActive(
  reason: AttachmentFailReason,
  opts: { cancel?: boolean; detail?: string } = {},
) {
  const cur = active;
  if (!cur) return;
  clearActiveTimer();
  active = null;
  if (opts.cancel) sendToRelay({ type: 'uploadCancel', uploadId: cur.uploadId });
  applyEvent(cur.paneId, cur.id, { type: 'fail', reason, detail: opts.detail });
}

/** 队列里下一个能传的开始上传(一次只传一个;链路不通时什么也不做,等恢复后再叫)。 */
export function pumpUploads() {
  if (active || !linkReady()) return;
  while (queue.length > 0) {
    const next = queue.shift()!;
    const a = findAttachment(next.paneId, next.id);
    if (!a || a.state !== 'queued') continue;
    const blob = blobs.get(a.id);
    if (!blob) {
      applyEvent(next.paneId, a.id, { type: 'fail', reason: 'readFailed' });
      continue;
    }
    startUpload(next.paneId, a, blob);
    return;
  }
}

function startUpload(paneId: string, a: Attachment, blob: Blob) {
  applyEvent(paneId, a.id, { type: 'start' });
  tokenSeq += 1;
  active = {
    paneId,
    id: a.id,
    uploadId: a.uploadId,
    blob,
    size: blob.size,
    total: chunkCount(blob.size),
    expectSeq: 0,
    stage: 'ack',
    token: tokenSeq,
  };
  sendToRelay({
    type: 'uploadBegin',
    uploadId: a.uploadId,
    paneId,
    fileName: a.name,
    mime: a.mime || 'application/octet-stream',
    size: blob.size,
  });
  armActiveTimer(ACK_TIMEOUT_MS);
}

/** 读第 seq 块、编码、发出;计时从开始读算起,发出后重新计时等确认。 */
function sendChunk(cur: ActiveUpload, seq: number) {
  const range = chunkRange(seq, cur.size);
  if (!range) {
    failActive('invalidChunk', { cancel: true });
    pumpUploads();
    return;
  }
  armActiveTimer(ACK_TIMEOUT_MS);
  const token = cur.token;
  let reading: Promise<ArrayBuffer>;
  try {
    reading = cur.blob.slice(range.offset, range.offset + range.length).arrayBuffer();
  } catch (e) {
    reading = Promise.reject(e);
  }
  reading.then(
    (buf) => {
      if (!active || active.token !== token) return;
      sendToRelay({
        type: 'uploadChunk',
        uploadId: cur.uploadId,
        seq,
        data: bytesToBase64(new Uint8Array(buf)),
      });
      armActiveTimer(ACK_TIMEOUT_MS);
    },
    () => {
      if (!active || active.token !== token) return;
      failActive('readFailed', { cancel: true });
      pumpUploads();
    },
  );
}

async function prepareOne(paneId: string, id: string, file: File, gen: number) {
  if (!findAttachment(paneId, id)) return; // 压缩前就被删了
  const prepared = file.type.toLowerCase().startsWith('image/')
    ? await prepareUploadFile(file)
    : { blob: file as Blob, name: file.name, mime: file.type };
  const cur = findAttachment(paneId, id);
  if (!cur || cur.state !== 'preparing') return;
  if (gen !== generation) {
    applyEvent(paneId, id, { type: 'fail', reason: 'disconnected' });
    return;
  }
  blobs.set(id, prepared.blob);
  applyEvent(paneId, id, {
    type: 'prepared',
    name: prepared.name || cur.name,
    size: prepared.blob.size,
    mime: prepared.mime || cur.mime,
    previewUrl: cur.isImage ? createPreviewUrl(prepared.blob) : undefined,
  });
  queue.push({ paneId, id });
  pumpUploads();
}

/** 选好的文件加进某 pane 的输入框:图片先(按需)压缩,再排队逐个上传。 */
export function addAttachments(paneId: string, files: readonly File[]) {
  if (!paneId || files.length === 0) return;
  const gen = generation;
  const added: Array<{ id: string; file: File }> = [];
  const list = paneList(paneId).slice();
  for (const file of files) {
    const id = newRequestId();
    blobs.set(id, file);
    list.push(newAttachment(id, newRequestId(), file.name || 'file', file.size, file.type || ''));
    added.push({ id, file });
  }
  setPaneList(paneId, list);
  for (const { id, file } of added) {
    prepareChain = prepareChain
      .then(() => prepareOne(paneId, id, file, gen))
      .catch(() => {
        // prepareUploadFile 本身不抛;这里兜住意外,别让后面的文件卡在「处理中」
        if (findAttachment(paneId, id)?.state === 'preparing') {
          applyEvent(paneId, id, { type: 'fail', reason: 'readFailed' });
        }
      });
  }
}

/** 删掉一个附件卡片:已向桌面端登记过的发 uploadCancel,释放缩略图与文件引用。 */
export function removeAttachment(paneId: string, id: string) {
  const a = findAttachment(paneId, id);
  if (!a) return;
  const wasActive = active !== null && active.paneId === paneId && active.id === id;
  if (wasActive) {
    clearActiveTimer();
    active = null;
    sendToRelay({ type: 'uploadCancel', uploadId: a.uploadId });
  } else if (a.state !== 'preparing' && a.state !== 'queued') {
    cancelOnDesktop(a.uploadId);
  }
  releaseAttachment(a);
  setPaneList(
    paneId,
    paneList(paneId).filter((x) => x.id !== id),
  );
  if (wasActive) pumpUploads();
}

/** 失败的附件整份重传:换新 uploadId 排到队尾(旧的那次通知桌面端丢弃)。 */
export function retryAttachment(paneId: string, id: string) {
  const a = findAttachment(paneId, id);
  if (!a || a.state !== 'failed') return;
  if (!blobs.has(id)) return;
  cancelOnDesktop(a.uploadId);
  applyEvent(paneId, id, { type: 'retry', uploadId: newRequestId() });
  queue.push({ paneId, id });
  pumpUploads();
}

/** 指令带着附件发出去了:记下来,回执到了按 `attachmentsAfterReceipt` 收拾。 */
export function noteAttachmentSend(commandId: string, paneId: string, uploadIds: readonly string[]) {
  if (uploadIds.length === 0) return;
  pendingSends.set(commandId, { paneId, uploadIds: [...uploadIds] });
}

/**
 * 指令回执(在镜像路由之前调,镜像页已关也照样收拾):
 * ok 清掉本次发出的附件;attachmentNotReady 标为失效;其它失败原样保留。
 */
export function handleUploadCommandReceipt(msg: MobileCommandReceipt) {
  const sent = pendingSends.get(msg.commandId);
  if (!sent) return;
  pendingSends.delete(msg.commandId);
  const list = paneList(sent.paneId);
  const next = attachmentsAfterReceipt(list, sent.uploadIds, {
    status: msg.ok ? 'ok' : 'failed',
    reason: msg.reason,
  });
  if (next === list) return;
  const kept = new Set(next.map((a) => a.id));
  for (const a of list) {
    if (!kept.has(a.id)) releaseAttachment(a);
  }
  setPaneList(sent.paneId, [...next]);
}

/**
 * 上一个失败后接着传下一个。中转说桌面端离线(presence 可能还没到)时不接着传:
 * 否则排队的会一个接一个被拒,等桌面端回来(收到快照)再继续。
 */
function pumpAfterFailure(reason: AttachmentFailReason) {
  if (reason !== 'desktopOffline') pumpUploads();
}

/** 下行 uploadAck / uploadResult:只认正在传的那一个,其余(过期的)丢弃。 */
export function handleUploadMessage(msg: MobileUploadAck | MobileUploadResult) {
  const cur = active;
  if (!cur || cur.uploadId !== msg.uploadId) return;

  if (msg.type === 'uploadResult') {
    clearActiveTimer();
    active = null;
    if (msg.ok) {
      applyEvent(cur.paneId, cur.id, { type: 'ready' });
      pumpUploads();
    } else {
      const reason = msg.reason ?? 'writeFailed';
      applyEvent(cur.paneId, cur.id, { type: 'fail', reason, detail: msg.detail });
      pumpAfterFailure(reason);
    }
    return;
  }

  if (!msg.ok) {
    // 桌面端 / 中转已作废这次上传,不必再发 cancel
    const reason = msg.reason ?? 'writeFailed';
    failActive(reason);
    pumpAfterFailure(reason);
    return;
  }
  if (cur.stage !== 'ack' || msg.nextSeq < cur.expectSeq) return; // 重复 / 过期的确认
  if (msg.nextSeq > cur.expectSeq) {
    failActive('invalidChunk', { cancel: true });
    pumpUploads();
    return;
  }
  applyEvent(cur.paneId, cur.id, { type: 'progress', sentBytes: ackedBytes(msg.nextSeq, cur.size) });
  if (msg.nextSeq >= cur.total) {
    cur.stage = 'result';
    applyEvent(cur.paneId, cur.id, { type: 'allSent' });
    armActiveTimer(RESULT_TIMEOUT_MS);
    return;
  }
  cur.expectSeq = msg.nextSeq + 1;
  sendChunk(cur, msg.nextSeq);
}

/**
 * 正在传的那一个遇到断线 / 桌面掉线:换新 uploadId 排回队首,链路恢复后自动从头重传;
 * 同一附件已自动重排满 MAX_AUTO_REQUEUES 次则判失败(「上传途中连接中断」),交给用户手动重试。
 * 旧 uploadId 桌面端可能还登记着(半截文件,或已落盘却不会再用),记下来恢复后补发 cancel。
 */
function interruptActive() {
  const cur = active;
  if (!cur) return;
  clearActiveTimer();
  active = null;
  staleUploadIds.add(cur.uploadId);
  const next = applyEvent(cur.paneId, cur.id, {
    type: 'interrupted',
    uploadId: newRequestId(),
    reason: 'disconnected',
  });
  // 排回队首:它本来就是正在传的那个,恢复后先把它传完,不插到后选的文件后面
  if (next?.state === 'queued') queue.unshift({ paneId: cur.paneId, id: cur.id });
}

/**
 * 与中转的连接断了:正在传的自动重排(见 interruptActive),排队的留着,链路恢复后继续。
 * 旧连接上的指令回执不会再来,附件发送记录作废(附件原样保留)。
 */
export function interruptUploadsOnLinkLost() {
  interruptActive();
  pendingSends.clear();
}

/** 桌面端掉线:正在传的自动重排,排队的等它回来(收到快照后继续)。 */
export function interruptUploadsDesktopOffline() {
  interruptActive();
}

/**
 * 切换桌面端(或握手被拒 / 被吊销,手上的数据不再属于当前桌面端):正在传的与排队的
 * 一起判失败,就绪的保留;还在压缩的压完直接判失败。补发的 cancel 属于旧桌面端,作废。
 */
export function failUploadsForDesktopSwitch() {
  generation += 1;
  failActive('disconnected');
  queue.length = 0;
  staleUploadIds.clear();
  pendingSends.clear();
  const { byPane } = useUploadStore.getState();
  let changed = false;
  const next: Record<string, Attachment[]> = {};
  for (const [paneId, list] of Object.entries(byPane)) {
    next[paneId] = list.map((a) => {
      if (a.state !== 'queued') return a;
      changed = true;
      return reduceAttachment(a, { type: 'fail', reason: 'disconnected' });
    });
  }
  if (changed) useUploadStore.setState({ byPane: next });
}

/** 收到全量快照(链路与桌面端都就绪了):补发积压的 cancel,继续排队的上传。 */
export function resumeUploadsAfterSnapshot() {
  if (!linkReady()) return;
  for (const uploadId of staleUploadIds) {
    sendToRelay({ type: 'uploadCancel', uploadId });
  }
  staleUploadIds.clear();
  pumpUploads();
}
