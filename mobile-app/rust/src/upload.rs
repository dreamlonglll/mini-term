//! 输入框附件按本地路径流式 256KiB 停等分块上传状态机。
//!
//! 对齐 PWA `uploadPlan.ts` + `upload.ts` 的全部安全边界与重连语义：
//! - 跨 pane 共用一条 FIFO 串行上传队列（同一时刻仅传输一个文件、每块停等 `UploadAck`），
//!   绝不连发冲满中转出站队列；
//! - Rust 侧直接按 `local_path` 使用 `tokio::fs::File` 逐块读取最多 `UPLOAD_CHUNK_BYTES`
//!   （256 KiB）并编码为标准 base64，整份上传驻留内存恒定在 256 KiB 量级；
//! - 断线 / 桌面掉线：在途附件换新 `upload_id` 排回队首、链路恢复后自动重传（最多 3 次）；
//! - 切换桌面端 / 握手被拒 / 被吊销：在途与排队全部判 `Disconnected` 失败，不串给新桌面端；
//! - 指令回执（不依赖镜像页是否开启）：`ok` 清除本次带出附件，`AttachmentNotReady` 标为
//!   `Expired`，其它失败与「结果未知」原样保留。

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::SeekFrom;
use std::path::Path;

use base64::Engine as _;
use mt_relay_protocol::{CommandFailReason, UploadFailReason, UPLOAD_CHUNK_BYTES};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use uuid::Uuid;

use crate::api::types::{
    UiAttachment, UiAttachmentFailReason, UiAttachmentState, UiUploadFileInput,
};

/// 单文件超过 20 MiB 时卡片上给不阻断提醒（不设硬上限）。
pub const LARGE_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// 同一附件断线 / 桌面掉线自动重排上限；达到后再断判失败，由用户手动重试。
pub const MAX_AUTO_REQUEUES: u32 = 3;

/// 等 `UploadBegin` 或每一块 `UploadChunk` 的确认上限。
pub const UPLOAD_ACK_TIMEOUT_SECS: u64 = 15;

/// 全部字节确认后等桌面端落盘（含 SSH SFTP 二次传输）的结果上限。
pub const UPLOAD_RESULT_TIMEOUT_SECS: u64 = 120;

/// 一个文件需要切分的块数（`size == 0` 为 0 块，桌面端确认 `UploadBegin` 后直接回 `UploadResult`）。
pub fn chunk_count(size: u64) -> u32 {
    if size == 0 {
        return 0;
    }
    let chunk = UPLOAD_CHUNK_BYTES as u64;
    size.div_ceil(chunk) as u32
}

/// 第 `seq` 块的字节区间 `(offset, length)`；越界返回 `None`。
pub fn chunk_range(seq: u32, size: u64) -> Option<(u64, usize)> {
    if seq >= chunk_count(size) {
        return None;
    }
    let chunk = UPLOAD_CHUNK_BYTES as u64;
    let offset = (seq as u64).checked_mul(chunk)?;
    let remaining = size.checked_sub(offset)?;
    let len = remaining.min(chunk) as usize;
    Some((offset, len))
}

/// 收到 `UploadAck { next_seq }` 时已确认的累计字节数。
pub fn acked_bytes(next_seq: u32, size: u64) -> u64 {
    if next_seq == 0 || size == 0 {
        return 0;
    }
    (next_seq as u64)
        .saturating_mul(UPLOAD_CHUNK_BYTES as u64)
        .min(size)
}

/// 按本地路径与 `(offset, length)` 读取单块并编码为标准 base64（不整文件读入内存）。
pub async fn read_chunk_base64(path: &Path, offset: u64, length: usize) -> Result<String, String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("open failed: {e}"))?;
    file.seek(SeekFrom::Start(offset))
        .await
        .map_err(|e| format!("seek failed: {e}"))?;
    let mut buf = vec![0u8; length];
    file.read_exact(&mut buf)
        .await
        .map_err(|e| format!("read failed: {e}"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(&buf))
}

fn infer_mime(name: &str, raw_mime: &str) -> String {
    let trimmed = raw_mime.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg".into(),
        Some("png") => "image/png".into(),
        Some("webp") => "image/webp".into(),
        Some("gif") => "image/gif".into(),
        Some("heic") => "image/heic".into(),
        Some("heif") => "image/heif".into(),
        Some("svg") => "image/svg+xml".into(),
        Some("bmp") => "image/bmp".into(),
        Some("pdf") => "application/pdf".into(),
        Some("txt" | "log" | "md") => "text/plain".into(),
        Some("json") => "application/json".into(),
        _ => "application/octet-stream".into(),
    }
}

#[derive(Debug, Clone)]
pub struct InternalAttachment {
    pub id: String,
    pub upload_id: String,
    pub local_path: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub is_image: bool,
    pub state: UiAttachmentState,
    pub sent_bytes: u64,
    pub fail_reason: Option<UiAttachmentFailReason>,
    pub detail: Option<String>,
    pub large: bool,
    pub auto_requeues: u32,
}

impl InternalAttachment {
    pub fn to_ui(&self) -> UiAttachment {
        UiAttachment {
            id: self.id.clone(),
            upload_id: self.upload_id.clone(),
            name: self.name.clone(),
            mime: self.mime.clone(),
            local_path: self.local_path.clone(),
            size: self.size as i64,
            sent_bytes: self.sent_bytes as i64,
            is_image: self.is_image,
            large: self.large,
            state: self.state,
            fail_reason: self.fail_reason,
            detail: self.detail.clone(),
        }
    }

    pub fn is_in_flight(&self) -> bool {
        matches!(
            self.state,
            UiAttachmentState::Uploading | UiAttachmentState::Finalizing
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveStage {
    Ack,
    Result,
}

#[derive(Debug, Clone)]
pub struct ActiveUpload {
    pub pane_id: String,
    pub id: String,
    pub upload_id: String,
    pub local_path: String,
    pub size: u64,
    pub total_chunks: u32,
    pub expect_seq: u32,
    pub stage: ActiveStage,
    pub token: u64,
}

/// 管理器返回给 Actor 执行的副作用清单（保持状态机纯净、便于单测）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadEffect {
    SendBegin {
        upload_id: String,
        pane_id: String,
        file_name: String,
        mime: String,
        size: u64,
    },
    ReadAndSendChunk {
        token: u64,
        upload_id: String,
        local_path: String,
        seq: u32,
        offset: u64,
        length: usize,
    },
    SendCancel {
        upload_id: String,
    },
    ArmTimeout {
        token: u64,
        secs: u64,
    },
}

#[derive(Debug, Default)]
pub struct UploadManager {
    by_pane: HashMap<String, Vec<InternalAttachment>>,
    queue: VecDeque<(String, String)>,
    active: Option<ActiveUpload>,
    token_seq: u64,
    stale_upload_ids: HashSet<String>,
    pending_sends: HashMap<String, (String, Vec<String>)>,
}

impl UploadManager {
    pub fn snapshot(&self) -> HashMap<String, Vec<UiAttachment>> {
        self.by_pane
            .iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(pane_id, list)| {
                (
                    pane_id.clone(),
                    list.iter().map(InternalAttachment::to_ui).collect(),
                )
            })
            .collect()
    }

    pub fn active_token(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.token)
    }

    /// 是否存在正在上传或排队待传的附件（用于避免切回前台探活打断活跃上传）。
    pub fn has_in_flight(&self) -> bool {
        self.active.is_some() || !self.queue.is_empty()
    }

    /// 校验并筛选 `pane_id` 下即将随指令发送的附件：必须全部处于 `Ready`。
    pub fn are_all_ready(&self, pane_id: &str, upload_ids: &[String]) -> bool {
        if upload_ids.is_empty() {
            return true;
        }
        let Some(list) = self.by_pane.get(pane_id) else {
            return false;
        };
        upload_ids.iter().all(|uid| {
            list.iter()
                .any(|a| a.upload_id == *uid && a.state == UiAttachmentState::Ready)
        })
    }

    fn find_mut(&mut self, pane_id: &str, id: &str) -> Option<&mut InternalAttachment> {
        self.by_pane
            .get_mut(pane_id)?
            .iter_mut()
            .find(|a| a.id == id)
    }

    /// 添加本机文件列表并按需启动上传。
    pub fn add_files(
        &mut self,
        pane_id: String,
        files: Vec<UiUploadFileInput>,
        link_ready: bool,
    ) -> Vec<UploadEffect> {
        if pane_id.is_empty() || files.is_empty() {
            return Vec::new();
        }
        let mut effects = Vec::new();
        let list = self.by_pane.entry(pane_id.clone()).or_default();

        for input in files {
            let local_path = input.local_path.trim().to_string();
            let raw_name = input.name.trim();
            let name = if !raw_name.is_empty() {
                raw_name.to_string()
            } else {
                Path::new(&local_path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("file")
                    .to_string()
            };
            let mime = infer_mime(&name, &input.mime);
            let is_image = mime.to_ascii_lowercase().starts_with("image/");
            let id = Uuid::new_v4().to_string();
            let upload_id = Uuid::new_v4().to_string();

            match std::fs::metadata(&local_path) {
                Ok(meta) if meta.is_file() => {
                    let size = meta.len();
                    list.push(InternalAttachment {
                        id: id.clone(),
                        upload_id,
                        local_path,
                        name,
                        mime,
                        size,
                        is_image,
                        state: UiAttachmentState::Queued,
                        sent_bytes: 0,
                        fail_reason: None,
                        detail: None,
                        large: size > LARGE_FILE_BYTES,
                        auto_requeues: 0,
                    });
                    self.queue.push_back((pane_id.clone(), id));
                }
                Ok(_) => {
                    list.push(InternalAttachment {
                        id,
                        upload_id,
                        local_path,
                        name,
                        mime,
                        size: 0,
                        is_image,
                        state: UiAttachmentState::Failed,
                        sent_bytes: 0,
                        fail_reason: Some(UiAttachmentFailReason::ReadFailed),
                        detail: Some("Not a regular file".into()),
                        large: false,
                        auto_requeues: 0,
                    });
                }
                Err(e) => {
                    list.push(InternalAttachment {
                        id,
                        upload_id,
                        local_path,
                        name,
                        mime,
                        size: 0,
                        is_image,
                        state: UiAttachmentState::Failed,
                        sent_bytes: 0,
                        fail_reason: Some(UiAttachmentFailReason::ReadFailed),
                        detail: Some(e.to_string()),
                        large: false,
                        auto_requeues: 0,
                    });
                }
            }
        }

        effects.extend(self.pump(link_ready));
        effects
    }

    /// 调度队列中下一个处于 `Queued` 的附件开始上传（一次只传一个）。
    pub fn pump(&mut self, link_ready: bool) -> Vec<UploadEffect> {
        let mut effects = Vec::new();
        if self.active.is_some() || !link_ready {
            return effects;
        }
        while let Some((pane_id, id)) = self.queue.pop_front() {
            let candidate = self
                .by_pane
                .get_mut(&pane_id)
                .and_then(|list| list.iter_mut().find(|a| a.id == id));
            let Some(att) = candidate else {
                continue;
            };
            if att.state != UiAttachmentState::Queued {
                continue;
            }
            att.state = UiAttachmentState::Uploading;
            att.sent_bytes = 0;
            att.fail_reason = None;
            att.detail = None;

            self.token_seq = self.token_seq.wrapping_add(1);
            let token = self.token_seq;
            let upload_id = att.upload_id.clone();
            let file_name = att.name.clone();
            let mime = if att.mime.is_empty() {
                "application/octet-stream".to_string()
            } else {
                att.mime.clone()
            };
            let size = att.size;
            let total_chunks = chunk_count(size);
            let local_path = att.local_path.clone();

            self.active = Some(ActiveUpload {
                pane_id: pane_id.clone(),
                id,
                upload_id: upload_id.clone(),
                local_path,
                size,
                total_chunks,
                expect_seq: 0,
                stage: ActiveStage::Ack,
                token,
            });

            effects.push(UploadEffect::SendBegin {
                upload_id,
                pane_id,
                file_name,
                mime,
                size,
            });
            effects.push(UploadEffect::ArmTimeout {
                token,
                secs: UPLOAD_ACK_TIMEOUT_SECS,
            });
            break;
        }
        effects
    }

    fn cancel_on_desktop(&mut self, upload_id: String, link_ready: bool) -> Option<UploadEffect> {
        if link_ready {
            Some(UploadEffect::SendCancel { upload_id })
        } else {
            self.stale_upload_ids.insert(upload_id);
            None
        }
    }

    fn fail_active(
        &mut self,
        reason: UiAttachmentFailReason,
        detail: Option<String>,
        send_cancel: bool,
    ) -> Vec<UploadEffect> {
        let mut effects = Vec::new();
        let Some(cur) = self.active.take() else {
            return effects;
        };
        if send_cancel {
            effects.push(UploadEffect::SendCancel {
                upload_id: cur.upload_id,
            });
        }
        if let Some(att) = self.find_mut(&cur.pane_id, &cur.id) {
            if att.state != UiAttachmentState::Failed {
                att.state = UiAttachmentState::Failed;
                att.fail_reason = Some(reason);
                att.detail = detail;
            }
        }
        effects
    }

    /// 删除一张附件卡片：已向桌面端登记过的发 `UploadCancel`。
    pub fn remove(
        &mut self,
        pane_id: &str,
        id: &str,
        link_ready: bool,
    ) -> (bool, Vec<UploadEffect>) {
        let mut effects = Vec::new();
        let Some(list) = self.by_pane.get(pane_id) else {
            return (false, effects);
        };
        let Some(att) = list.iter().find(|a| a.id == id).cloned() else {
            return (false, effects);
        };

        let was_active = self
            .active
            .as_ref()
            .is_some_and(|a| a.pane_id == pane_id && a.id == id);
        if was_active {
            self.active = None;
            if let Some(eff) = self.cancel_on_desktop(att.upload_id, link_ready) {
                effects.push(eff);
            }
        } else if att.state != UiAttachmentState::Queued {
            if let Some(eff) = self.cancel_on_desktop(att.upload_id, link_ready) {
                effects.push(eff);
            }
        }

        if let Some(list) = self.by_pane.get_mut(pane_id) {
            list.retain(|a| a.id != id);
            if list.is_empty() {
                self.by_pane.remove(pane_id);
            }
        }
        if was_active {
            effects.extend(self.pump(link_ready));
        }
        (true, effects)
    }

    /// 失败的附件整份重传：取消旧 `upload_id`，换新 `upload_id`，清零自动重排计数并排到队尾。
    pub fn retry(
        &mut self,
        pane_id: &str,
        id: &str,
        link_ready: bool,
    ) -> (bool, Vec<UploadEffect>) {
        let mut effects = Vec::new();
        let old_upload_id = {
            let Some(att) = self.find_mut(pane_id, id) else {
                return (false, effects);
            };
            if att.state != UiAttachmentState::Failed {
                return (false, effects);
            }
            // 重新探测本地文件是否仍可读
            match std::fs::metadata(&att.local_path) {
                Ok(meta) if meta.is_file() => {
                    let prev = att.upload_id.clone();
                    att.size = meta.len();
                    att.large = att.size > LARGE_FILE_BYTES;
                    att.upload_id = Uuid::new_v4().to_string();
                    att.state = UiAttachmentState::Queued;
                    att.sent_bytes = 0;
                    att.fail_reason = None;
                    att.detail = None;
                    att.auto_requeues = 0;
                    prev
                }
                _ => {
                    att.fail_reason = Some(UiAttachmentFailReason::ReadFailed);
                    return (true, effects);
                }
            }
        };

        if let Some(eff) = self.cancel_on_desktop(old_upload_id, link_ready) {
            effects.push(eff);
        }
        self.queue.push_back((pane_id.to_string(), id.to_string()));
        effects.extend(self.pump(link_ready));
        (true, effects)
    }

    /// 记录指令带出的附件列表，待 `CommandReceipt` 回流时清理或标记失效。
    pub fn note_command_send(
        &mut self,
        command_id: String,
        pane_id: String,
        upload_ids: Vec<String>,
    ) {
        if !upload_ids.is_empty() {
            self.pending_sends.insert(command_id, (pane_id, upload_ids));
        }
    }

    /// 指令回执到达（无论镜像页是否仍打开）：`ok` 清除本次带出附件，`AttachmentNotReady` 标失效。
    pub fn handle_command_receipt(
        &mut self,
        command_id: &str,
        ok: bool,
        reason: Option<CommandFailReason>,
    ) -> bool {
        let Some((pane_id, sent_ids)) = self.pending_sends.remove(command_id) else {
            return false;
        };
        let sent_set: HashSet<&str> = sent_ids.iter().map(String::as_str).collect();
        let Some(list) = self.by_pane.get_mut(&pane_id) else {
            return false;
        };
        if ok {
            let before = list.len();
            list.retain(|a| !sent_set.contains(a.upload_id.as_str()));
            let changed = list.len() != before;
            if list.is_empty() {
                self.by_pane.remove(&pane_id);
            }
            return changed;
        }
        if reason == Some(CommandFailReason::AttachmentNotReady) {
            let mut changed = false;
            for att in list.iter_mut() {
                if sent_set.contains(att.upload_id.as_str())
                    && att.state == UiAttachmentState::Ready
                {
                    att.state = UiAttachmentState::Failed;
                    att.fail_reason = Some(UiAttachmentFailReason::Expired);
                    att.detail = None;
                    changed = true;
                }
            }
            return changed;
        }
        false
    }

    /// 处理下行 `UploadAck`。
    pub fn handle_ack(
        &mut self,
        upload_id: &str,
        ok: bool,
        next_seq: u32,
        reason: Option<UploadFailReason>,
        link_ready: bool,
    ) -> (bool, Vec<UploadEffect>) {
        let mut effects = Vec::new();
        let Some(cur) = self.active.as_ref() else {
            return (false, effects);
        };
        if cur.upload_id != upload_id {
            return (false, effects);
        }

        if !ok {
            let mapped = reason
                .map(UiAttachmentFailReason::from)
                .unwrap_or(UiAttachmentFailReason::WriteFailed);
            effects.extend(self.fail_active(mapped, None, false));
            if mapped != UiAttachmentFailReason::DesktopOffline {
                effects.extend(self.pump(link_ready));
            }
            return (true, effects);
        }

        if cur.stage != ActiveStage::Ack || next_seq < cur.expect_seq {
            return (false, effects);
        }
        if next_seq > cur.expect_seq {
            effects.extend(self.fail_active(UiAttachmentFailReason::InvalidChunk, None, true));
            effects.extend(self.pump(link_ready));
            return (true, effects);
        }

        let pane_id = cur.pane_id.clone();
        let id = cur.id.clone();
        let size = cur.size;
        let total_chunks = cur.total_chunks;
        let token = cur.token;
        let local_path = cur.local_path.clone();
        let uid = cur.upload_id.clone();

        let confirmed = acked_bytes(next_seq, size);
        if let Some(att) = self.find_mut(&pane_id, &id) {
            if att.state == UiAttachmentState::Uploading {
                att.sent_bytes = att.sent_bytes.max(confirmed).min(size);
            }
        }

        if next_seq >= total_chunks {
            if let Some(active) = self.active.as_mut() {
                active.stage = ActiveStage::Result;
            }
            if let Some(att) = self.find_mut(&pane_id, &id) {
                if att.state == UiAttachmentState::Uploading {
                    att.state = UiAttachmentState::Finalizing;
                    att.sent_bytes = size;
                }
            }
            effects.push(UploadEffect::ArmTimeout {
                token,
                secs: UPLOAD_RESULT_TIMEOUT_SECS,
            });
            return (true, effects);
        }

        let Some((offset, length)) = chunk_range(next_seq, size) else {
            effects.extend(self.fail_active(UiAttachmentFailReason::InvalidChunk, None, true));
            effects.extend(self.pump(link_ready));
            return (true, effects);
        };

        if let Some(active) = self.active.as_mut() {
            active.expect_seq = next_seq + 1;
        }
        effects.push(UploadEffect::ArmTimeout {
            token,
            secs: UPLOAD_ACK_TIMEOUT_SECS,
        });
        effects.push(UploadEffect::ReadAndSendChunk {
            token,
            upload_id: uid,
            local_path,
            seq: next_seq,
            offset,
            length,
        });
        (true, effects)
    }

    /// 本地异步读块失败时回调。
    pub fn handle_chunk_read_failed(
        &mut self,
        token: u64,
        error: String,
        link_ready: bool,
    ) -> (bool, Vec<UploadEffect>) {
        if self.active.as_ref().is_none_or(|a| a.token != token) {
            return (false, Vec::new());
        }
        let mut effects = self.fail_active(UiAttachmentFailReason::ReadFailed, Some(error), true);
        effects.extend(self.pump(link_ready));
        (true, effects)
    }

    /// 处理下行 `UploadResult`。
    pub fn handle_result(
        &mut self,
        upload_id: &str,
        ok: bool,
        reason: Option<UploadFailReason>,
        detail: Option<String>,
        link_ready: bool,
    ) -> (bool, Vec<UploadEffect>) {
        let mut effects = Vec::new();
        if self
            .active
            .as_ref()
            .is_none_or(|a| a.upload_id != upload_id)
        {
            return (false, effects);
        }
        let cur = self.active.take().unwrap();
        if ok {
            if let Some(att) = self.find_mut(&cur.pane_id, &cur.id) {
                if att.is_in_flight() {
                    att.state = UiAttachmentState::Ready;
                    att.sent_bytes = att.size;
                    att.fail_reason = None;
                    att.detail = None;
                }
            }
            effects.extend(self.pump(link_ready));
        } else {
            let mapped = reason
                .map(UiAttachmentFailReason::from)
                .unwrap_or(UiAttachmentFailReason::WriteFailed);
            if let Some(att) = self.find_mut(&cur.pane_id, &cur.id) {
                att.state = UiAttachmentState::Failed;
                att.fail_reason = Some(mapped);
                att.detail = detail;
            }
            if mapped != UiAttachmentFailReason::DesktopOffline {
                effects.extend(self.pump(link_ready));
            }
        }
        (true, effects)
    }

    /// 活跃上传超时。
    pub fn handle_timeout(&mut self, token: u64, link_ready: bool) -> (bool, Vec<UploadEffect>) {
        if self.active.as_ref().is_none_or(|a| a.token != token) {
            return (false, Vec::new());
        }
        let mut effects = self.fail_active(UiAttachmentFailReason::Timeout, None, true);
        effects.extend(self.pump(link_ready));
        (true, effects)
    }

    /// 断线 / 桌面掉线时中断当前在途上传：换新 `upload_id` 排回队首（满上限则判失败）。
    fn interrupt_active(&mut self) -> bool {
        let Some(cur) = self.active.take() else {
            return false;
        };
        self.stale_upload_ids.insert(cur.upload_id);
        let requeued = if let Some(att) = self.find_mut(&cur.pane_id, &cur.id) {
            if att.is_in_flight() {
                if att.auto_requeues >= MAX_AUTO_REQUEUES {
                    att.state = UiAttachmentState::Failed;
                    att.fail_reason = Some(UiAttachmentFailReason::Disconnected);
                    att.detail = None;
                    false
                } else {
                    att.upload_id = Uuid::new_v4().to_string();
                    att.state = UiAttachmentState::Queued;
                    att.sent_bytes = 0;
                    att.fail_reason = None;
                    att.detail = None;
                    att.auto_requeues += 1;
                    true
                }
            } else {
                false
            }
        } else {
            false
        };
        if requeued {
            self.queue.push_front((cur.pane_id, cur.id));
        }
        true
    }

    /// 与中转断线：自动重排在途上传，清空旧连接上的 `pending_sends`。
    pub fn on_link_lost(&mut self) -> bool {
        self.pending_sends.clear();
        self.interrupt_active()
    }

    /// 桌面端掉线：自动重排在途上传，排队等待恢复。
    pub fn on_desktop_offline(&mut self) -> bool {
        self.interrupt_active()
    }

    /// 切换桌面端 / 被拒 / 被吊销：在途与排队全部判 `Disconnected` 失败，清空跨会话状态。
    pub fn fail_for_desktop_switch(&mut self) -> bool {
        let mut changed = !self
            .fail_active(UiAttachmentFailReason::Disconnected, None, false)
            .is_empty()
            || self.active.is_some();
        self.active = None;
        self.queue.clear();
        self.stale_upload_ids.clear();
        self.pending_sends.clear();
        for list in self.by_pane.values_mut() {
            for att in list.iter_mut() {
                if att.state == UiAttachmentState::Queued || att.is_in_flight() {
                    att.state = UiAttachmentState::Failed;
                    att.fail_reason = Some(UiAttachmentFailReason::Disconnected);
                    att.detail = None;
                    changed = true;
                }
            }
        }
        changed
    }

    /// 收到全量快照（链路与桌面端均就绪）：补发积压的 `UploadCancel`，恢复排队上传。
    pub fn resume_after_snapshot(&mut self, link_ready: bool) -> Vec<UploadEffect> {
        if !link_ready {
            return Vec::new();
        }
        let mut effects: Vec<UploadEffect> = self
            .stale_upload_ids
            .drain()
            .map(|upload_id| UploadEffect::SendCancel { upload_id })
            .collect();
        effects.extend(self.pump(true));
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("mt-mobile-upload-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}-{name}", Uuid::new_v4()));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(bytes).unwrap();
        path
    }

    #[test]
    fn chunk_math_matches_protocol_constants() {
        assert_eq!(chunk_count(0), 0);
        assert_eq!(chunk_range(0, 0), None);
        assert_eq!(chunk_count(1), 1);
        assert_eq!(chunk_count(UPLOAD_CHUNK_BYTES as u64), 1);
        assert_eq!(chunk_count(UPLOAD_CHUNK_BYTES as u64 + 1), 2);
        assert_eq!(
            chunk_range(1, UPLOAD_CHUNK_BYTES as u64 + 7),
            Some((UPLOAD_CHUNK_BYTES as u64, 7))
        );
        assert_eq!(
            acked_bytes(1, UPLOAD_CHUNK_BYTES as u64 + 7),
            UPLOAD_CHUNK_BYTES as u64
        );
        assert_eq!(
            acked_bytes(2, UPLOAD_CHUNK_BYTES as u64 + 7),
            UPLOAD_CHUNK_BYTES as u64 + 7
        );
    }

    #[test]
    fn empty_file_goes_directly_from_begin_ack_to_finalizing_and_ready() {
        let path = write_temp_file("empty.txt", b"");
        let mut mgr = UploadManager::default();
        let effects = mgr.add_files(
            "pane-1".into(),
            vec![UiUploadFileInput {
                local_path: path.to_string_lossy().into(),
                name: "empty.txt".into(),
                mime: "text/plain".into(),
            }],
            true,
        );
        let upload_id = match &effects[0] {
            UploadEffect::SendBegin {
                upload_id, size, ..
            } => {
                assert_eq!(*size, 0);
                upload_id.clone()
            }
            other => panic!("expected SendBegin, got {other:?}"),
        };

        let (changed, effs) = mgr.handle_ack(&upload_id, true, 0, None, true);
        assert!(changed);
        assert!(matches!(
            effs.as_slice(),
            [UploadEffect::ArmTimeout {
                secs: UPLOAD_RESULT_TIMEOUT_SECS,
                ..
            }]
        ));
        assert_eq!(
            mgr.snapshot()["pane-1"][0].state,
            UiAttachmentState::Finalizing
        );

        let (changed, _) = mgr.handle_result(&upload_id, true, None, None, true);
        assert!(changed);
        assert_eq!(mgr.snapshot()["pane-1"][0].state, UiAttachmentState::Ready);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn disconnect_auto_requeues_up_to_limit_and_emits_stale_cancel() {
        let path = write_temp_file("sample.bin", &[1, 2, 3, 4]);
        let mut mgr = UploadManager::default();
        let effects = mgr.add_files(
            "pane-1".into(),
            vec![UiUploadFileInput {
                local_path: path.to_string_lossy().into(),
                name: "sample.bin".into(),
                mime: String::new(),
            }],
            true,
        );
        assert!(matches!(effects[0], UploadEffect::SendBegin { .. }));

        // 连续 3 次断线重排仍回到 Queued 并恢复重传
        for _ in 0..MAX_AUTO_REQUEUES {
            assert!(mgr.on_link_lost());
            assert_eq!(mgr.snapshot()["pane-1"][0].state, UiAttachmentState::Queued);
            let resumed = mgr.resume_after_snapshot(true);
            assert!(resumed
                .iter()
                .any(|e| matches!(e, UploadEffect::SendCancel { .. })));
            assert!(resumed
                .iter()
                .any(|e| matches!(e, UploadEffect::SendBegin { .. })));
        }

        // 第 4 次断线超过上限，落成 Failed(Disconnected)
        assert!(mgr.on_link_lost());
        let att = &mgr.snapshot()["pane-1"][0];
        assert_eq!(att.state, UiAttachmentState::Failed);
        assert_eq!(att.fail_reason, Some(UiAttachmentFailReason::Disconnected));

        // 手动重试清零自动重排计数
        let (changed, retry_effs) = mgr.retry("pane-1", &att.id, true);
        assert!(changed);
        assert!(retry_effs
            .iter()
            .any(|e| matches!(e, UploadEffect::SendBegin { .. })));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn command_receipt_clears_ok_and_expires_not_ready() {
        let path = write_temp_file("note.txt", b"hello");
        let mut mgr = UploadManager::default();
        let effects = mgr.add_files(
            "pane-1".into(),
            vec![UiUploadFileInput {
                local_path: path.to_string_lossy().into(),
                name: "note.txt".into(),
                mime: "text/plain".into(),
            }],
            true,
        );
        let upload_id = match &effects[0] {
            UploadEffect::SendBegin { upload_id, .. } => upload_id.clone(),
            _ => unreachable!(),
        };
        let _ = mgr.handle_ack(&upload_id, true, 0, None, true);
        let _ = mgr.handle_ack(&upload_id, true, 1, None, true);
        let _ = mgr.handle_result(&upload_id, true, None, None, true);
        assert!(mgr.are_all_ready("pane-1", std::slice::from_ref(&upload_id)));

        // AttachmentNotReady 将附件标为 Expired
        mgr.note_command_send("cmd-1".into(), "pane-1".into(), vec![upload_id.clone()]);
        assert!(mgr.handle_command_receipt(
            "cmd-1",
            false,
            Some(CommandFailReason::AttachmentNotReady),
        ));
        assert_eq!(
            mgr.snapshot()["pane-1"][0].fail_reason,
            Some(UiAttachmentFailReason::Expired)
        );

        // 重传就绪后发送成功即清理
        let id = mgr.snapshot()["pane-1"][0].id.clone();
        let (_, effs) = mgr.retry("pane-1", &id, true);
        let new_uid = effs
            .iter()
            .find_map(|e| match e {
                UploadEffect::SendBegin { upload_id, .. } => Some(upload_id.clone()),
                _ => None,
            })
            .unwrap();
        let _ = mgr.handle_ack(&new_uid, true, 0, None, true);
        let _ = mgr.handle_ack(&new_uid, true, 1, None, true);
        let _ = mgr.handle_result(&new_uid, true, None, None, true);

        mgr.note_command_send("cmd-2".into(), "pane-1".into(), vec![new_uid]);
        assert!(mgr.handle_command_receipt("cmd-2", true, None));
        assert!(mgr.snapshot().is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn read_chunk_base64_reads_exact_slice() {
        let mut data = vec![b'A'; UPLOAD_CHUNK_BYTES];
        data.extend_from_slice(b"tail-bytes");
        let path = write_temp_file("multi.bin", &data);
        let b64 = read_chunk_base64(&path, UPLOAD_CHUNK_BYTES as u64, 10)
            .await
            .unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        assert_eq!(decoded, b"tail-bytes");
        let _ = std::fs::remove_file(path);
    }
}
