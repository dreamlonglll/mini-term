//! 移动端输入框附件上传(issue #111)的桌面端:附件登记表、分块接收、落盘与回收。
//!
//! 依据 `docs/plans/2026-12-02-mobile-attachments-design.md`。手机把文件按
//! [`UPLOAD_CHUNK_BYTES`] 切块、**停等**(收到确认才发下一块)传上来;这里按序追加写进
//! **暂存目录**(系统临时目录)下的 `.part` 文件,收齐后改名为
//! `mobile-<毫秒>-<清洗过的原名>`,再交宿主落到**最终位置**(见
//! [`RelayEvents::upload_received`]:本机 / WSL 项目移进 `<项目根>/.mini-term/pasted/`,
//! SSH 项目传到远程粘贴目录)。宿主回执插入文本与落地后的本机文件([`UploadLanded`])后
//! 登记为「就绪」。发送指令时 [`MobileRelayManager::claim_attachments`] 按 id 取回插入
//! 文本 —— 手机只用 id 引用附件,从不接触路径。
//!
//! # 每个上传一条接收任务
//!
//! 连接循环逐条**同步**分发中转消息,而写盘必须进阻塞线程池。每个上传在 `UploadBegin`
//! 时起一条自己的接收任务([`receive_task`]),块经无界通道按到达顺序交给它:序号校验、
//! base64 解码、追加写、确认全在这条任务里串行做 —— 手机即便没守停等、块挤在一起到,
//! 也不会乱序写。闲置回收([`UPLOAD_IDLE_TIMEOUT`])也是它自己计时。
//!
//! # 文件归属(谁负责删)
//!
//! - **接收中**:`.part` 归接收任务。登记被摘(取消 / 断线 / pane 消失)时通道发送端随
//!   登记一起丢掉,任务处理完手上这一块就发现自己不在册,删掉 `.part` 退出、不再确认;
//! - **落盘中 / 就绪**:本机文件归登记表,摘登记的一方负责删 —— 落盘中是暂存目录里的
//!   定名文件,就绪是宿主回执的落地文件(项目内那份;SSH 项目本机不留)。已随指令发出过的
//!   (`used`)不删,agent 可能还在读;
//! - 宿主回执迟到(期间已被取消 / 回收)时,它报来的落地文件没人认领,由回执处删掉。
//!
//! 「改名 → 转入落盘中」与「摘登记」在登记表锁内凭身份([`Upload::serial`])交接,
//! 不会两边都删或都不删。
//!
//! [`RelayEvents::upload_received`]: crate::host::RelayEvents::upload_received

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use mt_relay_protocol::{CommandFailReason, DesktopToRelay, UPLOAD_CHUNK_BYTES, UploadFailReason};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::host::AgentAttachment;

use super::MobileRelayManager;

/// 接收中的上传这么久没有新块就回收(删半截文件、摘登记,不另行通知)。
/// 手机端 15s 无进展就判失败,这里只是兜住「手机走了再也不回来」的半截文件。
const UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// 就绪登记(含已随指令发出过的)的有效期。到期只摘登记、删未发出过的文件;
/// 发出过的文件留给 agent,不再由这里管。
const UPLOAD_READY_TTL: Duration = Duration::from_secs(6 * 3600);

/// 暂存目录的缺省目录名:与 mt-app 桌面剪贴板粘贴的临时目录同名
/// (`crates/mt-app/src/clipboard.rs` 的 `TEMP_DIR`),启动时的 24h 清理顺带收拾没清干净的
/// 半截 / 暂存文件。宿主用 [`MobileRelayManager::set_upload_dir`] 注入同一份,免得两处
/// 常量漂移。这里只是**暂存**,最终落点由宿主决定(见 [`UploadLanded`])。
const DEFAULT_UPLOAD_DIR_NAME: &str = "mini-term-clipboard";

/// 清洗后原名的字符数上限(含扩展名)。
const MAX_NAME_CHARS: usize = 80;

/// 当作扩展名保留的最长后缀(字符数,不含点);更长的不像扩展名,随主干一起截。
const MAX_EXT_CHARS: usize = 16;

/// 原名里除字母数字与空格外保留的字符。其余一律换成 `_`:控制字符、Windows 保留字符
/// `<>:"/\|?*`、`$` `%` `` ` `` `!` `&` `;` `'` 这类 shell 会展开或截断的字符、方括号
/// (PowerShell 通配符)、双向文本控制符 —— 路径要带引号粘进终端,agent 也可能把它
/// 原样交给 shell,远端粘贴还会沿用这个文件名。
const NAME_EXTRA_CHARS: &str = "-_.()+,@#=~";

/// `UploadResult.detail` 的字符上限:错误原文只供展示。
const MAX_DETAIL_CHARS: usize = 300;

// ─── 宿主接口的载荷 ───────────────────────────────────────────

/// [`RelayEvents::upload_received`] 的载荷:附件字节已收齐,在暂存目录落成定名文件。
///
/// [`RelayEvents::upload_received`]: crate::host::RelayEvents::upload_received
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadReceivedPayload {
    pub upload_id: String,
    pub pane_id: String,
    /// 该 pane 此刻的 PTY(终端 pane 为 `Some(pty_id)`，PC 原生 GUI 会话为 `None`)
    pub pty_id: Option<u32>,
    /// 暂存目录里的定名文件(`mobile-<毫秒>-<清洗过的原名>`,不会覆盖已有文件)。
    /// 宿主可以把它移走(移进项目),落地位置经 [`UploadLanded::local_path`] 告知
    pub local_path: PathBuf,
}

/// 宿主落盘成功的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadLanded {
    /// 插入文本:加好引号的路径,发送指令时原样作为一次粘贴写进终端
    pub insert_text: String,
    /// 落地后附件在本机的那份文件:取消(未发出过的)/ pane 离开 / 过期时删的就是它。
    /// - 移走了(本机 / WSL 项目移进 `<项目根>/.mini-term/pasted/`):新位置,暂存文件已不在;
    /// - 原地没动:就是 [`UploadReceivedPayload::local_path`];
    /// - `None`:本机不留(SSH 项目已传到远端),暂存文件由这里删掉
    pub local_path: Option<PathBuf>,
}

/// 宿主落盘失败的原因与可选的错误原文(如 SFTP 报错),原样进 `UploadResult`。
/// 失败时宿主自己收拾落了一半的目标文件;暂存文件由这里删。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadLandError {
    pub reason: UploadFailReason,
    pub detail: Option<String>,
}

/// 宿主对「附件收齐」的答复。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadLanding {
    /// 当场落定
    Ready(UploadLanded),
    /// 当场失败
    Failed(UploadLandError),
    /// 宿主接手(要回主线程判定目标 / 要跨网络上传),做完调
    /// [`MobileRelayManager::upload_landed`] 回执
    Deferred,
}

// ─── 登记表 ───────────────────────────────────────────────────

/// 一块分块,经通道交给该上传的接收任务。
struct Chunk {
    seq: u32,
    data: String,
}

enum Stage {
    /// 分块接收中;发送端随登记一起丢 = 通知接收任务收摊
    Receiving { tx: mpsc::UnboundedSender<Chunk> },
    /// 字节已收齐、暂存目录里的定名文件已落盘,等宿主落到最终位置
    Landing { path: PathBuf },
    /// 就绪:可被指令引用(`used` = 随指令发出过,文件不再由登记表删)。
    /// `path` = 宿主回执的落地文件,`None` = 本机不留(SSH 项目)
    Ready {
        path: Option<PathBuf>,
        insert_text: String,
        used: bool,
        since: Instant,
    },
}

struct Upload {
    /// 本条登记的身份。同一 upload_id 重来(手机整份重传)会换新身份,旧接收任务
    /// 与迟到的宿主回执凭它认出自己已不在册
    serial: u64,
    pane_id: String,
    /// 清洗过的展示文件名（供 GUI 会话构建图片/文件引用附件使用）
    file_name: String,
    stage: Stage,
}

impl Upload {
    /// 摘登记之后该由摘的一方删的文件(见模块注释「文件归属」)。
    fn into_orphan(self) -> Option<PathBuf> {
        match self.stage {
            Stage::Receiving { .. } => None,
            Stage::Landing { path } => Some(path),
            Stage::Ready { path, used, .. } => path.filter(|_| !used),
        }
    }
}

/// 附件登记表:`upload_id → 登记`。锁是叶子锁,持锁期间不发消息、不碰宿主。
pub(super) struct UploadRegistry {
    map: Mutex<HashMap<String, Upload>>,
    serial: AtomicU64,
    dir: Mutex<PathBuf>,
    /// 闲置回收时限:生产恒为 [`UPLOAD_IDLE_TIMEOUT`],单测改短
    idle_timeout: Duration,
}

impl UploadRegistry {
    pub(super) fn new() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
            serial: AtomicU64::new(0),
            dir: Mutex::new(std::env::temp_dir().join(DEFAULT_UPLOAD_DIR_NAME)),
            idle_timeout: UPLOAD_IDLE_TIMEOUT,
        }
    }
}

// ─── manager 上的附件操作 ─────────────────────────────────────

impl MobileRelayManager {
    /// 注入附件的**暂存**目录(分块写 `.part`、收齐改名都在这里)。mt-app 传桌面剪贴板
    /// 粘贴的临时目录,没收拾干净的文件由启动时的 24h 清理兜底。缺省
    /// `temp_dir()/mini-term-clipboard`。最终落点不在这里,由宿主决定(见 [`UploadLanded`])。
    pub fn set_upload_dir(&self, dir: PathBuf) {
        *self.uploads.dir.lock() = dir;
    }

    /// 宿主落盘完成后回执([`UploadLanding::Deferred`] 之后调,任意线程)。
    ///
    /// - 成功 → 登记就绪(本机文件换成回执里的落地文件;暂存文件没被宿主沿用的删掉)并回
    ///   `UploadResult { ok: true }`;
    /// - 失败(含插入文本为空)→ 删暂存文件、摘登记并回失败原因;
    /// - 期间已被取消 / 回收(或重复回执):不回任何消息;回执里报来的落地文件没人认领,
    ///   删掉(仍在册的同一份不动)。
    pub fn upload_landed(&self, upload_id: &str, result: Result<UploadLanded, UploadLandError>) {
        let mut map = self.uploads.map.lock();
        let staging = match map.get(upload_id).map(|u| &u.stage) {
            Some(Stage::Landing { path }) => path.clone(),
            current => {
                let kept = match current {
                    Some(Stage::Ready { path, .. }) => path.clone(),
                    _ => None,
                };
                drop(map);
                if let Ok(UploadLanded {
                    local_path: Some(landed),
                    ..
                }) = result
                    && kept.as_ref() != Some(&landed)
                {
                    self.remove_files(vec![landed]);
                }
                return;
            }
        };
        match result {
            Ok(landed) if !landed.insert_text.trim().is_empty() => {
                let moved = landed.local_path.as_ref() != Some(&staging);
                if let Some(upload) = map.get_mut(upload_id) {
                    upload.stage = Stage::Ready {
                        path: landed.local_path,
                        insert_text: landed.insert_text,
                        used: false,
                        since: Instant::now(),
                    };
                }
                drop(map);
                if moved {
                    self.remove_files(vec![staging]);
                }
                self.send_upload_result(upload_id, None);
            }
            other => {
                map.remove(upload_id);
                drop(map);
                let mut orphans = vec![staging];
                let err = match other {
                    Err(err) => err,
                    // 插入文本为空:落了地也没法引用,当失败收拾
                    Ok(landed) => {
                        orphans.extend(landed.local_path);
                        UploadLandError {
                            reason: UploadFailReason::WriteFailed,
                            detail: None,
                        }
                    }
                };
                tracing::warn!(
                    "[mobile-relay] attachment {upload_id} landing failed: {:?}",
                    err.reason
                );
                orphans.dedup();
                self.remove_files(orphans);
                self.send_upload_result(upload_id, Some(err));
            }
        }
    }

    /// 指令引用的附件整体校验并取回插入文本(按引用顺序)。全部存在、已就绪且属于
    /// 这个 pane 才放行,并当场标记 `used`(此后取消也不删文件);任一不满足整条拒绝,
    /// 什么都不标。
    pub(super) fn claim_attachments(
        &self,
        pane_id: &str,
        ids: &[String],
    ) -> Result<Vec<String>, CommandFailReason> {
        let mut map = self.uploads.map.lock();
        let all_ready = ids.iter().all(|id| {
            map.get(id)
                .is_some_and(|u| u.pane_id == pane_id && matches!(u.stage, Stage::Ready { .. }))
        });
        if !all_ready {
            return Err(CommandFailReason::AttachmentNotReady);
        }
        let mut inserts = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(Upload {
                stage: Stage::Ready {
                    insert_text, used, ..
                },
                ..
            }) = map.get_mut(id)
            {
                *used = true;
                inserts.push(insert_text.clone());
            }
        }
        Ok(inserts)
    }

    /// 供 PC 原生 GUI 会话取回已就绪附件的落地路径与文件名（与 [`Self::claim_attachments`] 同一原子校验语义）。
    pub(super) fn claim_agent_attachments(
        &self,
        pane_id: &str,
        ids: &[String],
    ) -> Result<Vec<AgentAttachment>, CommandFailReason> {
        let mut map = self.uploads.map.lock();
        let all_ready = ids.iter().all(|id| {
            map.get(id).is_some_and(|u| {
                u.pane_id == pane_id && matches!(u.stage, Stage::Ready { path: Some(_), .. })
            })
        });
        if !all_ready {
            return Err(CommandFailReason::AttachmentNotReady);
        }
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(Upload {
                file_name,
                stage:
                    Stage::Ready {
                        path: Some(local_path),
                        insert_text,
                        used,
                        ..
                    },
                ..
            }) = map.get_mut(id)
            {
                *used = true;
                out.push(AgentAttachment {
                    local_path: local_path.clone(),
                    name: file_name.clone(),
                    insert_text: insert_text.clone(),
                });
            }
        }
        Ok(out)
    }

    /// 与中转断线:丢弃全部接收中 / 落盘中的上传(手机那边已判失败,重连后整份重传);
    /// 就绪的保留,手机重连后还能发。
    pub(super) fn discard_inflight_uploads(&self) {
        let gone: Vec<Upload> = self
            .uploads
            .map
            .lock()
            .extract_if(|_, u| !matches!(u.stage, Stage::Ready { .. }))
            .map(|(_, u)| u)
            .collect();
        self.discard_uploads(gone);
    }

    /// 结构同步时调:pane 已离开活跃集合的登记全部摘掉;就绪超过有效期的一并过期。
    pub(super) fn prune_uploads(&self, live_panes: &HashMap<String, String>, now: Instant) {
        let gone: Vec<Upload> = self
            .uploads
            .map
            .lock()
            .extract_if(|_, u| {
                let expired = matches!(
                    u.stage,
                    Stage::Ready { since, .. } if now.saturating_duration_since(since) >= UPLOAD_READY_TTL
                );
                expired || !live_panes.contains_key(&u.pane_id)
            })
            .map(|(_, u)| u)
            .collect();
        self.discard_uploads(gone);
    }

    /// 摘下来的登记收尾:删该由摘的一方删的文件。接收中的那份 `.part` 由接收任务自己删
    /// (发送端随登记一起丢掉,它收到通道关闭就收摊)。
    fn discard_uploads(&self, uploads: impl IntoIterator<Item = Upload>) {
        let paths = uploads
            .into_iter()
            .filter_map(Upload::into_orphan)
            .collect();
        self.remove_files(paths);
    }

    /// 在阻塞线程池删一批文件。删不掉 / 已不在都无妨:暂存目录有 24h 清理兜底,
    /// 项目内的落在自带 `.gitignore` 的 `.mini-term/pasted/` 里,不碍用户仓库。
    fn remove_files(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                for path in paths {
                    let _ = std::fs::remove_file(path);
                }
            })
            .await;
        });
    }

    /// 这条登记还在册且仍在接收中(身份对得上)。
    fn upload_is_receiving(&self, upload_id: &str, serial: u64) -> bool {
        self.uploads
            .map
            .lock()
            .get(upload_id)
            .is_some_and(|u| u.serial == serial && matches!(u.stage, Stage::Receiving { .. }))
    }

    /// 摘掉自己那条登记(身份对得上才摘)。返回是否摘到 —— 摘到才该给手机回失败确认。
    fn forget_upload(&self, upload_id: &str, serial: u64) -> bool {
        let mut map = self.uploads.map.lock();
        if map.get(upload_id).is_some_and(|u| u.serial == serial) {
            map.remove(upload_id);
            true
        } else {
            false
        }
    }

    /// 收齐改名之后转入「落盘中」。身份对不上(期间被取消 / 回收)返回 false,
    /// 定名文件由调用方删。
    fn enter_landing(&self, upload_id: &str, serial: u64, path: PathBuf) -> bool {
        let mut map = self.uploads.map.lock();
        match map.get_mut(upload_id) {
            Some(u) if u.serial == serial && matches!(u.stage, Stage::Receiving { .. }) => {
                u.stage = Stage::Landing { path };
                true
            }
            _ => false,
        }
    }

    fn send_upload_ack(&self, upload_id: String, next_seq: u32, reason: Option<UploadFailReason>) {
        if let Some(reason) = reason {
            tracing::warn!("[mobile-relay] attachment {upload_id} rejected: {reason:?}");
        }
        let _ = self.send(DesktopToRelay::UploadAck {
            upload_id,
            ok: reason.is_none(),
            next_seq,
            reason,
        });
    }

    fn send_upload_result(&self, upload_id: &str, failure: Option<UploadLandError>) {
        let (reason, detail) = match failure {
            Some(err) => (
                Some(err.reason),
                err.detail
                    .map(|d| d.trim().chars().take(MAX_DETAIL_CHARS).collect::<String>())
                    .filter(|d| !d.is_empty()),
            ),
            None => (None, None),
        };
        let _ = self.send(DesktopToRelay::UploadResult {
            upload_id: upload_id.to_string(),
            ok: reason.is_none(),
            reason,
            detail,
        });
    }
}

// ─── 中转消息入口 ─────────────────────────────────────────────

/// `UploadBegin`:pane 必须在活跃 AI pane 集合里(且有 PTY);登记后起接收任务,
/// 由它建 `.part` 并回 `UploadAck { next_seq: 0 }`。同一 id 再来一次 = 手机整份重传,
/// 旧的按取消处理。
pub(super) fn handle_upload_begin(
    manager: &Arc<MobileRelayManager>,
    upload_id: String,
    pane_id: String,
    file_name: String,
    size: u64,
) {
    let old = manager.uploads.map.lock().remove(&upload_id);
    manager.discard_uploads(old);
    // 过期清理平时随结构同步做;结构长时间不变时靠这里兜一把
    let live = manager.pane_paths.lock().clone();
    manager.prune_uploads(&live, Instant::now());

    let pty_id = manager.pane_ptys.lock().get(&pane_id).copied();
    let is_agent = manager.pane_is_agent.lock().contains(&pane_id);
    if pty_id.is_none() && !is_agent {
        manager.send_upload_ack(upload_id, 0, Some(UploadFailReason::PaneNotFound));
        return;
    }
    let clean_name = sanitize_upload_name(&file_name);
    let (tx, rx) = mpsc::unbounded_channel();
    let serial = manager.uploads.serial.fetch_add(1, Ordering::Relaxed);
    manager.uploads.map.lock().insert(
        upload_id.clone(),
        Upload {
            serial,
            pane_id: pane_id.clone(),
            file_name: clean_name.clone(),
            stage: Stage::Receiving { tx },
        },
    );
    let job = ReceiveJob {
        upload_id,
        serial,
        pane_id,
        pty_id,
        size,
        name: clean_name,
        dir: manager.uploads.dir.lock().clone(),
    };
    let task_manager = Arc::clone(manager);
    // 连接循环本就跑在这个运行时上,不会落到「运行时建不起来」那一支
    manager.spawn(receive_task(task_manager, job, rx));
}

/// `UploadChunk`:交给该上传的接收任务按序处理。未知 id → `UploadNotFound`;
/// 已收齐的上传又来一块 = 超出声明大小 → `InvalidChunk`,本次上传作废。
pub(super) fn handle_upload_chunk(
    manager: &Arc<MobileRelayManager>,
    upload_id: String,
    seq: u32,
    data: String,
) {
    enum Route {
        Queued,
        NotFound,
        Overflow(Upload),
    }
    let route = {
        let mut map = manager.uploads.map.lock();
        match map.get(&upload_id).map(|u| &u.stage) {
            Some(Stage::Receiving { tx }) => {
                if tx.send(Chunk { seq, data }).is_ok() {
                    Route::Queued
                } else {
                    // 接收任务已经没了(只在它 panic 时发生):这条登记作废
                    map.remove(&upload_id);
                    Route::NotFound
                }
            }
            Some(_) => match map.remove(&upload_id) {
                Some(upload) => Route::Overflow(upload),
                None => Route::NotFound,
            },
            None => Route::NotFound,
        }
    };
    match route {
        Route::Queued => {}
        Route::NotFound => {
            manager.send_upload_ack(upload_id, 0, Some(UploadFailReason::UploadNotFound));
        }
        Route::Overflow(upload) => {
            manager.discard_uploads(Some(upload));
            manager.send_upload_ack(upload_id, 0, Some(UploadFailReason::InvalidChunk));
        }
    }
}

/// `UploadCancel`(无回执):未随指令发出过的连文件一并删掉;发出过的只摘登记。
pub(super) fn handle_upload_cancel(manager: &Arc<MobileRelayManager>, upload_id: String) {
    let old = manager.uploads.map.lock().remove(&upload_id);
    manager.discard_uploads(old);
}

// ─── 接收任务 ─────────────────────────────────────────────────

struct ReceiveJob {
    upload_id: String,
    serial: u64,
    pane_id: String,
    /// `UploadBegin` 时该 pane 的 PTY(终端 pane 为 Some,GUI 会话为 None)
    pty_id: Option<u32>,
    size: u64,
    /// 清洗过的原名
    name: String,
    dir: PathBuf,
}

/// 一个上传的接收任务:建 `.part` → 逐块校验 / 解码 / 追加写 / 确认 → 收齐改名 →
/// 转入落盘中并交宿主。每一步写盘之后都核对自己是否还在册:被摘了就删文件、不再确认。
async fn receive_task(
    manager: Arc<MobileRelayManager>,
    job: ReceiveJob,
    mut rx: mpsc::UnboundedReceiver<Chunk>,
) {
    let dir = job.dir.clone();
    let created = tokio::task::spawn_blocking(move || create_part_file(&dir)).await;
    let Ok(Ok((mut file, part))) = created else {
        if manager.forget_upload(&job.upload_id, job.serial) {
            manager.send_upload_ack(job.upload_id, 0, Some(UploadFailReason::WriteFailed));
        }
        return;
    };
    if !manager.upload_is_receiving(&job.upload_id, job.serial) {
        drop(file);
        remove_file_quietly(part).await;
        return;
    }
    manager.send_upload_ack(job.upload_id.clone(), 0, None);

    let mut next_seq: u32 = 0;
    let mut received: u64 = 0;
    while received < job.size {
        let chunk = match tokio::time::timeout(manager.uploads.idle_timeout, rx.recv()).await {
            Ok(Some(chunk)) => chunk,
            // 登记已被摘(取消 / 断线 / pane 消失):手机那边不再等确认
            Ok(None) => {
                drop(file);
                remove_file_quietly(part).await;
                return;
            }
            Err(_) => {
                tracing::warn!(
                    "[mobile-relay] attachment {} idle for {:?}, discarded",
                    job.upload_id,
                    manager.uploads.idle_timeout
                );
                manager.forget_upload(&job.upload_id, job.serial);
                drop(file);
                remove_file_quietly(part).await;
                return;
            }
        };
        if !manager.upload_is_receiving(&job.upload_id, job.serial) {
            drop(file);
            remove_file_quietly(part).await;
            return;
        }
        let Some(bytes) = decode_chunk(chunk.seq, &chunk.data, next_seq, received, job.size) else {
            drop(file);
            abort_receiving(
                &manager,
                &job,
                part,
                next_seq,
                UploadFailReason::InvalidChunk,
            )
            .await;
            return;
        };
        let len = bytes.len() as u64;
        let written =
            tokio::task::spawn_blocking(move || file.write_all(&bytes).map(|()| file)).await;
        file = match written {
            Ok(Ok(file)) => file,
            _ => {
                abort_receiving(
                    &manager,
                    &job,
                    part,
                    next_seq,
                    UploadFailReason::WriteFailed,
                )
                .await;
                return;
            }
        };
        received += len;
        next_seq = next_seq.saturating_add(1);
        if !manager.upload_is_receiving(&job.upload_id, job.serial) {
            drop(file);
            remove_file_quietly(part).await;
            return;
        }
        manager.send_upload_ack(job.upload_id.clone(), next_seq, None);
    }
    drop(file);

    // 收齐:改名为定名文件(不覆盖已有文件;失败时 `.part` 已在阻塞线程里删掉)
    let (dir, name) = (job.dir.clone(), job.name.clone());
    let promoted = tokio::task::spawn_blocking(move || promote_part(&part, &dir, &name)).await;
    let Ok(Ok(path)) = promoted else {
        if manager.forget_upload(&job.upload_id, job.serial) {
            manager.send_upload_result(
                &job.upload_id,
                Some(UploadLandError {
                    reason: UploadFailReason::WriteFailed,
                    detail: None,
                }),
            );
        }
        return;
    };
    if !manager.enter_landing(&job.upload_id, job.serial, path.clone()) {
        remove_file_quietly(path).await;
        return;
    }

    let pty_id = manager
        .pane_ptys
        .lock()
        .get(&job.pane_id)
        .copied()
        .or(job.pty_id);
    let landing = manager.events.upload_received(UploadReceivedPayload {
        upload_id: job.upload_id.clone(),
        pane_id: job.pane_id,
        pty_id,
        local_path: path,
    });
    match landing {
        UploadLanding::Ready(landed) => manager.upload_landed(&job.upload_id, Ok(landed)),
        UploadLanding::Failed(err) => manager.upload_landed(&job.upload_id, Err(err)),
        UploadLanding::Deferred => {}
    }
}

/// 接收中出错:摘登记、删 `.part`,还在册的话给手机回失败确认(先删后回,手机重传时
/// 不会撞上半截文件)。
async fn abort_receiving(
    manager: &MobileRelayManager,
    job: &ReceiveJob,
    part: PathBuf,
    next_seq: u32,
    reason: UploadFailReason,
) {
    let current = manager.forget_upload(&job.upload_id, job.serial);
    remove_file_quietly(part).await;
    if current {
        manager.send_upload_ack(job.upload_id.clone(), next_seq, Some(reason));
    }
}

async fn remove_file_quietly(path: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(path)).await;
}

/// 一块的校验与解码:序号必须正好是下一块、base64(标准字母表)解得开、单块不超过
/// [`UPLOAD_CHUNK_BYTES`]、累计不超过声明大小。任一不满足返回 None(`InvalidChunk`)。
fn decode_chunk(seq: u32, data: &str, next_seq: u32, received: u64, size: u64) -> Option<Vec<u8>> {
    if seq != next_seq {
        return None;
    }
    // 先按编码长度挡掉明显超限的块,不为它分配解码缓冲
    if data.len() > UPLOAD_CHUNK_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    let total = received.checked_add(bytes.len() as u64)?;
    (bytes.len() <= UPLOAD_CHUNK_BYTES && total <= size).then_some(bytes)
}

// ─── 落盘(阻塞 IO,只在阻塞线程池上调) ──────────────────────

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// 半截文件名里的随机段:进程号 + 纳秒 + 进程内计数。只求不撞名(撞了 `create_new`
/// 会失败重来),不求不可预测。
fn part_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    format!("{:x}{nanos:08x}{n:x}", std::process::id())
}

/// 建 `mobile-<毫秒>-<随机>.part`(`create_new`,不碰已有文件)。
fn create_part_file(dir: &Path) -> io::Result<(File, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    for _ in 0..16 {
        let path = dir.join(format!("mobile-{}-{}.part", unix_millis(), part_token()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for upload part file",
    ))
}

/// `.part` → `mobile-<毫秒>-<清洗过的原名>`,**不覆盖已有文件**:`rename` 在 Windows /
/// Unix 上都会顶掉同名文件,所以先用 `create_new` 占住名字(撞名就加序号重试),
/// 再把 `.part` 改名到自己占住的那个空文件上。失败时删掉 `.part`。
fn promote_part(part: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    let result = reserve_and_rename(part, dir, name);
    if result.is_err() {
        let _ = std::fs::remove_file(part);
    }
    result
}

fn reserve_and_rename(part: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    let ms = unix_millis();
    for i in 0..100u32 {
        let file_name = if i == 0 {
            format!("mobile-{ms}-{name}")
        } else {
            format!("mobile-{ms}-{i}-{name}")
        };
        let dest = dir.join(file_name);
        match OpenOptions::new().write(true).create_new(true).open(&dest) {
            Ok(reserved) => {
                drop(reserved);
                return match std::fs::rename(part, &dest) {
                    Ok(()) => Ok(dest),
                    Err(e) => {
                        let _ = std::fs::remove_file(&dest);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for upload file",
    ))
}

/// 手机传来的原名 → 落盘名里 `mobile-<毫秒>-` 之后的那一段。原名只作展示与扩展名参考,
/// 不可信:
///
/// - 只取最后一段(`/` `\` 之后),目录部分丢掉;
/// - 只留字母数字(含中日韩等 Unicode 字母)、空格与 [`NAME_EXTRA_CHARS`],其余换成 `_`,
///   空白一律归一成空格(换行等控制字符因此进不了终端);
/// - 连续的点收成一个(不会出现 `..`),去掉首尾空格与点(Windows 不认结尾的空格和点,
///   开头的点会变成隐藏文件);
/// - 限长 [`MAX_NAME_CHARS`] 个字符,保留扩展名;清洗完为空用 `file`。
///
/// Windows 设备名(`CON` / `NUL` …)不必另挡:落盘名总带 `mobile-<毫秒>-` 前缀。
pub(super) fn sanitize_upload_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut cleaned = String::with_capacity(base.len());
    for c in base.chars() {
        let c = if c.is_whitespace() {
            ' '
        } else if c.is_alphanumeric() || NAME_EXTRA_CHARS.contains(c) {
            c
        } else {
            '_'
        };
        if c == '.' && cleaned.ends_with('.') {
            continue;
        }
        cleaned.push(c);
    }
    let trimmed = cleaned.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        return "file".into();
    }
    if trimmed.chars().count() <= MAX_NAME_CHARS {
        return trimmed.to_string();
    }
    let ext = trimmed
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| !ext.is_empty() && ext.chars().count() <= MAX_EXT_CHARS);
    match ext {
        Some(ext) => {
            let keep = MAX_NAME_CHARS - ext.chars().count() - 1;
            let stem: String = trimmed.chars().take(keep).collect();
            format!("{}.{ext}", stem.trim_end_matches([' ', '.']))
        }
        None => {
            let head: String = trimmed.chars().take(MAX_NAME_CHARS).collect();
            head.trim_end_matches([' ', '.']).to_string()
        }
    }
}

// ─── 镜像来源改标 ─────────────────────────────────────────────

/// 带附件的移动端指令与镜像回流比对用的归一化文本:剔掉本条指令的附件插入文本
/// (带引号与不带引号两种形态)与 `[Image #N]` 标记,再把空白压成单个空格。
///
/// 回流的用户文本可能是 `[Image #1]\n\n正文`、`[Image #1][Image #2]正文`(Claude 把
/// 粘进来的图片路径换成了占位符,图片块本身被镜像滤掉),也可能是
/// `"C:\…\mobile-xxx.png" 正文`(agent 没认出图片,路径原样留在正文里)。指令原文与
/// 回流文本两边都过同一个函数;只有附件、正文为空的指令,两边都归一成空串。
pub(super) fn attachment_echo_key(text: &str, inserts: &[String]) -> String {
    let mut s = text.to_string();
    for insert in inserts {
        if !insert.is_empty() {
            s = s.replace(insert.as_str(), " ");
        }
    }
    // 不带引号的形态放在带引号的之后剔,长的先剔(一条路径可能是另一条的前缀)
    let mut bare: Vec<&str> = inserts
        .iter()
        .map(|i| i.trim_matches('"'))
        .filter(|b| !b.is_empty())
        .collect();
    bare.sort_by_key(|b| std::cmp::Reverse(b.len()));
    for b in bare {
        s = s.replace(b, " ");
    }
    strip_image_markers(&s)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 把 `[Image #N]`(大小写不敏感)换成空格。
fn strip_image_markers(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('[') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        match image_marker_len(tail) {
            Some(len) => {
                out.push(' ');
                rest = &tail[len..];
            }
            None => {
                out.push('[');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `s` 以 `[Image #<数字>]` 开头时返回该标记的字节长度。
fn image_marker_len(s: &str) -> Option<usize> {
    const HEAD: &str = "[image #";
    if !s.get(..HEAD.len())?.eq_ignore_ascii_case(HEAD) {
        return None;
    }
    let digits = s.as_bytes()[HEAD.len()..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let end = HEAD.len() + digits;
    (digits > 0 && s.as_bytes().get(end) == Some(&b']')).then_some(end + 1)
}

#[cfg(test)]
mod tests;
