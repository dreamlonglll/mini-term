//! 移动端中转体系:桌面端 → 中转服务器的出站 WebSocket 长连(docs/adr/0001)。
//!
//! 连接由本 crate 持有:握手校验协议版本,断线后指数退避自动重连;
//! 状态变化经 [`RelayEvents::status_changed`] 交给上层(设置页「移动端」区域展示)。
//! 版本不匹配时停止重连(重试无意义),等待用户升级。

use parking_lot::Mutex;
use std::time::{Duration, Instant, SystemTime};

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use futures_util::{SinkExt, StreamExt};
use mt_ai::AgentKind;
use mt_core::path_key::windows_eq_key;
use mt_relay_protocol::{
    ApprovalAction, AssistFailReason, CommandFailReason, DesktopRejectReason, DesktopToRelay,
    HistoryFailReason, MirrorMessage, MobileHistorySession, MobileLauncher, MobilePane,
    MobileProject, PROTOCOL_VERSION, QuestionAnswerItem, RelayToDesktop, StartSessionFailReason,
    TerminalKey, TerminalStreamCursor,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::assist;
use crate::host::{AiLauncher, HostTerminalScreen, RelayEvents, RelayHost};
use crate::mirror::{
    self, AnswerBatchPlan, AnswerStepKind, AnswerStepPause, CodexPeers, HeuristicScope,
    MIRROR_PAGE_SIZE, MirrorAgent, MirrorParser, history_slice,
};
use crate::util::is_wsl_unc_path;

mod terminal_stream;
mod upload;
use terminal_stream::{
    StreamTiming, TerminalStreamSub, handle_terminal_scroll, terminal_stream_task,
};
pub use upload::{UploadLandError, UploadLanded, UploadLanding, UploadReceivedPayload};

/// 握手 ack 等待超时。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 镜像会话文件轮询间隔。
const MIRROR_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// GUI 会话流式镜像的合并节流窗口（收到变更唤醒后等一小拍再投影，防 60Hz 流式刷爆中转）。
const AGENT_MIRROR_COALESCE: Duration = Duration::from_millis(120);

/// GUI 会话镜像的兜底轮询间隔（防偶发漏唤醒，revision 不变时零开销跳过）。
const AGENT_MIRROR_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// 终端视图快照轮询间隔的最快档（只查 `AtomicU64` 代数，有变化才锁 grid 推送）。
/// 画面持续在变时按 [`TerminalPacer`] 逐级放慢到 [`TERMINAL_POLL_STEADY`] /
/// [`TERMINAL_POLL_SLOWEST`]。
const TERMINAL_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// 画面连续 [`TERMINAL_BACKOFF_ROUNDS`] 轮都在变之后降到的第二档。
const TERMINAL_POLL_STEADY: Duration = Duration::from_millis(400);
/// 最慢一档:画面一直在变时手机端看到新画面的最坏延迟,不超过 1s。
const TERMINAL_POLL_SLOWEST: Duration = Duration::from_millis(800);
/// 连续推了这么多轮新画面才降一档(最快档 5 轮 ≈ 1s,第二档 5 轮 ≈ 2s)。
const TERMINAL_BACKOFF_ROUNDS: u32 = 5;

/// 移动端指令:正文写进 PTY 之后、单独补写提交回车之前的间隔。
///
/// 正文与回车**分两次写、中间隔一段**,模仿真人「粘贴 → 按回车」。此前一次写入
/// `正文\r`,长指令的回车被当成正文里的换行、没有提交(E2E:约 30 字正常,121 字
/// 中文、约 230 字的 curl 只进了输入框)。根因在 Claude Code(2.1.292)的 stdin 分词:
/// 一次读到的数据 ≥ 64 个 UTF-16 码元时,控制字符(退格除外)不再切成单独的按键,
/// `\r` 留在文本块里被输入框当换行插入 —— 30 字 + `\r` 不到 64,长指令超了。
/// 所以回车必须落在 agent 的**另一次读**里:
/// - bracketed paste 开着(Claude Code 会开;实测便携与系统 ConPTY 都把 `?2004h`
///   透给终端、把 `ESC[200~` / `ESC[201~` 原样交给 agent):正文包成
///   `ESC[200~ … ESC[201~`,结束标记之后的 `\r` 必定切成独立的回车键,与读的批次
///   无关(Claude Code 自己往 PTY 里给会话回话也是「包裹正文 → 10ms 后单独写 `\r`」);
/// - 没开:只能靠间隔让 agent 先把正文读走 —— 事件循环被渲染占住期间到的输入,
///   下一次读会并成一块。实测(ConPTY + Bun 回显探针,事件循环每 100ms 忙 80ms):
///   间隔 30ms 时 10 次里并块 5 次,150ms 时 0 次;空闲时 1ms 就分得开。取 150ms,
///   比真人粘贴后按回车还快,只多压回执一拍。
///
/// 经 ConPTY 的 Codex 光靠间隔不够(要等多久随正文长度涨),回车之前另补一个键,见
/// [`MobileRelayManager::paste_burst_breaker`]。
const MOBILE_SUBMIT_DELAY: Duration = Duration::from_millis(150);

/// 桌面端 ↔ 中转长连的保活与探活参数(生产恒为 [`KEEPALIVE`],单测改短)。
#[derive(Debug, Clone, Copy)]
struct Keepalive {
    /// 已连接时多久发一次 WebSocket ping
    interval: Duration,
    /// 这么久没从中转收到任何帧(pong 也算)就判连接已死、断开重连
    timeout: Duration,
}

/// 保活:中间网络会悄悄回收空闲长连 —— CF 橙云约 100s,运营商 NAT 几分钟。连接一断,
/// 桌面端就撤掉全部镜像订阅,手机那边正在看的会话收不到内容;定时 ping 让连接不空闲。
///
/// 探活:TCP 半开(笔记本睡眠唤醒、切网络、对端被掐但没收到 FIN)时读不到 EOF,
/// 不主动判就一直以为在线,手机发来的订阅与指令全部落空。中转读到 ping 会自动回 pong,
/// 超过 `timeout`(约三个 ping 周期)一个帧都没收到就当连接已死。
const KEEPALIVE: Keepalive = Keepalive {
    interval: Duration::from_secs(25),
    timeout: Duration::from_secs(70),
};

/// 启发式绑定(无 hook 会话身份)**已绑上**时多久重新定位一次。
///
/// 启发式定位要把四家的会话目录各扫一遍 —— Codex 那条递归整个
/// `~/.codex/sessions`、逐个 stat 再打开最新 30 个读头,实测一次 30ms 量级
/// (本机 378 个 rollout);已绑上时每秒扫一遍纯属浪费。增量泵照旧每轮跑,
/// 只把「项目里有没有更新的会话文件」这个问题降到 10s 问一次。代价如实记:
/// 无 hook 时切会话(`/clear` 等)的换绑最多晚 10s。
const HEURISTIC_RELOCATE_INTERVAL: Duration = Duration::from_secs(10);

/// 启发式绑定**还没绑上**(本轮会话的文件尚未落盘)时多久重新定位一次。
/// 比已绑上时勤一些:这段时间移动端看到的是空镜像,等的就是第一个文件出现。
const HEURISTIC_PENDING_INTERVAL: Duration = Duration::from_secs(3);

/// 桌面侧 store 喂入的同步载荷:比 wire 类型多项目路径(镜像绑定用,不发给移动端)。
///
/// v2 起上报 `config.projects` **全集**(不再只报有活跃 AI 会话的项目),
/// "仅 AI 会话 pane 可见"的裁剪只作用于 `panes`。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProject {
    pub project_id: String,
    pub name: String,
    pub path: String,
    /// SSH 远程项目引用的连接 id;本地项目为 None(判定能否远程发起会话用)
    #[serde(default)]
    pub ssh_connection_id: Option<String>,
    pub panes: Vec<SyncPane>,
    /// 桌面端项目树里的祖先分组名链(根→父),顶层项目为空。原样透传给移动端。
    #[serde(default)]
    pub group_path: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPane {
    pub pane_id: String,
    pub title: String,
    pub status: String,
    /// 该 pane 当前的 PTY id(移动端指令写穿目标);终端未创建时缺省
    #[serde(default)]
    pub pty_id: Option<u32>,
    /// 桌面端黄灯(agent 提问待答/等待授权批准),原样透传给移动端
    #[serde(default)]
    pub needs_attention: bool,
    /// 累计完成次数(原生移动端「任务完成」通知的信号),原样透传给移动端
    #[serde(default)]
    pub done_seq: u64,
    /// 会话宿主种类: `"agent"` = PC 原生 GUI 会话(不支持切终端);缺省 = 终端会话
    #[serde(default)]
    pub session_kind: Option<String>,
    /// GUI 会话底层驱动标识(`"claude"` | `"codex"` | `"agy"`)
    #[serde(default)]
    pub driver: Option<String>,
}

/// 一个镜像绑定的运行态:解析器 + 绑定文件与读取游标(偏移 + 续读锚)。
/// 三者必须同锁——增量泵的「读文件→喂解析→挪偏移」要原子,拆开就会把同一段
/// 字节喂两次(消息重复、seq 漂移)。
struct MirrorRuntime {
    parser: MirrorParser,
    path: PathBuf,
    cursor: mirror::TailCursor,
}

/// 决定「这个 pane 该镜像哪个文件」的全部输入。与上一次定位时不同 = 当轮必须
/// 重新定位(hook 上报了新身份、AI 换了一轮、PTY 换了),时机与原来每轮都定位一致。
#[derive(Debug, Clone, PartialEq, Eq)]
enum LocateKey {
    /// hook 上报过会话身份:按身份精确定位
    Hook {
        pty_id: u32,
        agent: Option<String>,
        session_id: String,
    },
    /// 输入检测认出的 agent 没有可解析的记录(opencode):恒为空镜像,不做 IO
    NoLog { pty_id: Option<u32>, agent: String },
    /// 无会话身份:项目最新文件 + AI 启动时刻下限的启发式
    Heuristic {
        pty_id: Option<u32>,
        agent: Option<String>,
        started: Option<SystemTime>,
        /// 同项目里其他 Codex pane 划的范围:别的 pane 起停、拿到 hook 身份都会变,
        /// 变了当轮重新定位
        codex_peers: CodexPeers,
    },
}

/// 一个镜像订阅的定位状态:上一次用什么输入、在什么时刻、定位到了哪个文件。
///
/// 只在轮询任务里流转(每轮随阻塞任务带进带出),不与点选作答的泵共享 ——
/// 那条只碰 [`MirrorRuntime`]。
#[derive(Default)]
struct MirrorLocator {
    key: Option<LocateKey>,
    /// 上一次定位的结果。`None` = 本轮会话的文件尚未落盘 / 该 agent 没有记录:
    /// 此时**不泵**旧绑定(与原来「定位落空的那一轮不泵」同口径)
    resolved: Option<(PathBuf, MirrorAgent)>,
    at: Option<Instant>,
    /// 已给过首个(可能为空的)快照
    sent_initial: bool,
}

impl MirrorLocator {
    /// 这一轮要不要重新定位。`bound` = 运行态当前绑着的文件(`None` = 从没绑过,
    /// 或增量泵发现文件被截断/删掉而清了运行态)。
    fn needs_locate(&self, key: &LocateKey, bound: Option<&Path>, now: Instant) -> bool {
        if self.key.as_ref() != Some(key) {
            return true;
        }
        let resolved = self.resolved.as_ref().map(|(path, _)| path.as_path());
        match key {
            // 精确绑定:身份没变且已绑在定位结果上 → 只做增量泵。文件还没落盘、
            // 或被截断清掉了运行态,才每轮再找(与原来同一节奏)
            LocateKey::Hook { .. } => resolved.is_none() || resolved != bound,
            // 结果恒为 None,输入没变就不必再算
            LocateKey::NoLog { .. } => false,
            LocateKey::Heuristic { .. } => {
                let elapsed = self
                    .at
                    .map_or(Duration::MAX, |at| now.saturating_duration_since(at));
                match bound {
                    // 绑过但运行态被泵清掉了(文件截断/重写):立刻重绑,
                    // 与原来「下一轮重新绑定」同时机
                    None if resolved.is_some() => true,
                    None => elapsed >= HEURISTIC_PENDING_INTERVAL,
                    Some(_) => elapsed >= HEURISTIC_RELOCATE_INTERVAL,
                }
            }
        }
    }
}

/// 一条镜像订阅在轮询任务手上的那几样。每轮连同 `Arc` 一起带进阻塞线程池。
struct MirrorJob {
    pane_id: String,
    project_path: String,
    messages: Arc<Mutex<Vec<MirrorMessage>>>,
    runtime: Arc<Mutex<Option<MirrorRuntime>>>,
}

/// 按定位输入找会话文件(阻塞 IO,只在阻塞线程池上调)。
fn locate_session_file(project_path: &str, key: &LocateKey) -> Option<(PathBuf, MirrorAgent)> {
    match key {
        LocateKey::Hook {
            agent, session_id, ..
        } => mirror::resolve_session_file_by_id(project_path, agent.as_deref(), session_id),
        LocateKey::NoLog { .. } => None,
        LocateKey::Heuristic {
            agent,
            started,
            codex_peers,
            ..
        } => mirror::resolve_session_file(
            project_path,
            &HeuristicScope {
                agent: agent.as_deref(),
                started: *started,
                codex_peers,
            },
        ),
    }
}

/// 一个被订阅 pane 的镜像状态:取消句柄 + 已解析消息(分页取数用)
/// + 绑定运行态(共享持有:1s 轮询之外,移动端点选作答也要先泵一次再校验)。
struct MirrorSub {
    cancel_tx: watch::Sender<bool>,
    messages: Arc<Mutex<Vec<MirrorMessage>>>,
    runtime: Arc<Mutex<Option<MirrorRuntime>>>,
    /// 是否为 PC 原生 GUI 会话镜像（决定分页是否按需从 `agent_sessions.db` 拉取更早回合）
    is_agent: bool,
    /// GUI 会话持久化库中是否仍有未载入内存的更早回合
    has_older_in_db: Arc<AtomicBool>,
    /// 宿主事件到达时即时唤醒 GUI 会话镜像推送任务
    kick: Arc<Notify>,
}

/// 一个被订阅 pane 的终端视图推送:取消句柄 + 「回最快档」的催促(见
/// [`MobileRelayManager::kick_terminal`])。
struct TerminalSub {
    cancel_tx: watch::Sender<bool>,
    kick: Arc<Notify>,
}

/// 异步任务(连接循环 + 镜像轮询)的落脚处。
///
/// Tauri 时代这些任务跑在 `tauri::async_runtime::spawn`(Tauri 自带的全局 tokio
/// 运行时)上;GPUI 壳里没有这个东西,故默认自持一个小的多线程运行时。
/// 宿主若已有 tokio 运行时,用 [`MobileRelayManager::with_runtime`] 注入它的
/// Handle,避免进程里多出一个线程池。
enum Spawner {
    Owned(tokio::runtime::Runtime),
    External(tokio::runtime::Handle),
}

impl Spawner {
    fn handle(&self) -> &tokio::runtime::Handle {
        match self {
            Spawner::Owned(rt) => rt.handle(),
            Spawner::External(h) => h,
        }
    }
}

/// 桌面端在中转上的身份信息(单中转接入多桌面端时隔离各自房间与展示名,issue #106)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopIdentity {
    /// 本机稳定唯一标识(32 位十六进制);空串 = 缺省槽位(兼容旧中转/旧配置)。
    pub id: String,
    /// 移动端展示的设备名;None 或空白 = 未提供。
    pub name: Option<String>,
}

/// 探测本机默认设备名(用于移动端展示名留空时的缺省值与面板 placeholder)。
/// 优先读环境变量(`COMPUTERNAME` / `HOSTNAME` / `HOST`),Unix 再回落 `/etc/hostname`,
/// 不派生子进程;结果统一经标题收敛。
pub fn default_desktop_name() -> String {
    let from_env = |key: &str| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    #[allow(unused_mut)]
    let mut raw = from_env("COMPUTERNAME")
        .or_else(|| from_env("HOSTNAME"))
        .or_else(|| from_env("HOST"));
    #[cfg(unix)]
    if raw.is_none() {
        raw = std::fs::read_to_string("/etc/hostname")
            .ok()
            .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
            .filter(|s| !s.is_empty());
    }
    raw.map(|s| sanitize_pane_title(&s)).unwrap_or_default()
}

/// 连接状态(serde camelCase 与移动端面板的展示模型对齐)。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MobileRelayStatusPayload {
    /// "disconnected" | "connecting" | "connected" | "reconnecting" | "versionMismatch"
    /// | "authFailed"(密钥不匹配)| "keyNotConfigured"(中转未配置密钥)
    /// | "invalidDesktopId"(桌面标识非法)| "roomLimitReached"(中转房间数已满)。
    /// 后五者都是配置/上限问题:停止重连,等用户调整。
    pub status: String,
    /// versionMismatch 时携带,供 UI 给出明确升级提示
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_version: Option<u32>,
    /// 移动端配对状态(中转 PairingUpdate 推送);None = 尚未知悉(未连上中转)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paired: Option<bool>,
    /// 中转是否支持单实例接入多台桌面端(来自 HelloAck;未连接时 None)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_multi_desktop: Option<bool>,
}

impl MobileRelayStatusPayload {
    fn simple(status: &str) -> Self {
        Self {
            status: status.into(),
            expected_version: None,
            actual_version: None,
            paired: None,
            supports_multi_desktop: None,
        }
    }
}

/// 每 pane 留存的移动端指令登记上限(含已认领的)。已认领的要留着:移动端退出
/// 镜像再进 = 重订阅 = 整份重解析,得靠它们把早先的移动端指令再认回来,
/// 一屏快照([`MIRROR_PAGE_SIZE`] 条)里的都该认得回。
const MOBILE_CMD_KEEP: usize = MIRROR_PAGE_SIZE;

/// 回流消息时间戳相对登记时刻的容差:登记在 PTY 投递之后,grok 的时间戳又只到秒,
/// 真回显的时间戳可能略早于登记时刻。
const MOBILE_ECHO_SLACK: Duration = Duration::from_secs(5);

/// 一条已写入 PTY 的移动端指令原文(或点选作答的选中项),等会话记录回流时改标来源。
struct MobileCmd {
    text: String,
    /// 随这条指令粘进终端的附件插入文本(按写入顺序);空 = 普通指令
    attachments: Vec<String>,
    /// 带附件时的比对键([`upload::attachment_echo_key`]):回流文本里混着 `[Image #N]`
    /// 占位符或附件路径,不能逐字比。None = 普通指令,照旧逐字比
    echo_key: Option<String>,
    /// 登记时刻:回流消息的时间戳比它早(超出容差)就不可能是这条指令的回显
    recorded_at: SystemTime,
    /// 认领了这条登记的回流消息的时间戳;None = 回显还没到
    claimed_ts: Option<String>,
}

/// 改标口径:增量新行与整份历史分开对待。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelabelScope {
    /// 增量泵读到的新行:只认未认领的登记。时间戳解析不了照样放行 —— 新行本就是
    /// 刚落盘的,这是改标一直以来的口径
    Appended,
    /// 换绑 / 重订阅整份解析出的历史:已认领的登记按 (原文, 时间戳) 认回原来那条;
    /// 未认领的只认时间戳不早于登记时刻的消息,解析不了的一律不认 —— 历史里
    /// 同文的旧桌面输入不能被近期的移动端指令认走
    History,
}

impl MobileCmd {
    fn accepts(&self, text: &str, ts: &str, at: Option<SystemTime>, scope: RelabelScope) -> bool {
        let same = match &self.echo_key {
            None => self.text == text,
            Some(key) => upload::attachment_echo_key(text, &self.attachments) == *key,
        };
        if !same {
            return false;
        }
        match &self.claimed_ts {
            // 已认领:只在整份重解析时认回同一条消息
            Some(claimed) => scope == RelabelScope::History && !ts.is_empty() && claimed == ts,
            None => match at {
                Some(at) => at + MOBILE_ECHO_SLACK >= self.recorded_at,
                None => scope == RelabelScope::Appended,
            },
        }
    }
}

/// 镜像消息时间戳(RFC 3339,四家解析器都产出这个形态)→ 时刻;空串 / 认不得 → None。
fn parse_mirror_timestamp(ts: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(ts.trim())
        .ok()
        .map(SystemTime::from)
}

/// 为回流消息里的一段原文找一条登记(跳过这一轮改标里已被占用的 `used`):
/// 先找已认领的(重解析时认回同一条),再找未认领的。
fn find_mobile_cmd(
    list: &[MobileCmd],
    used: &[usize],
    text: &str,
    ts: &str,
    at: Option<SystemTime>,
    scope: RelabelScope,
) -> Option<usize> {
    let ok = |i: &usize| !used.contains(i) && list[*i].accepts(text, ts, at, scope);
    (0..list.len())
        .filter(|i| list[*i].claimed_ts.is_some())
        .find(ok)
        .or_else(|| {
            (0..list.len())
                .filter(|i| list[*i].claimed_ts.is_none())
                .find(ok)
        })
}

/// 最近一次历史预览的全量消息缓存(单槽):上拉翻页时直接从内存按 `before_seq` 切片,
/// 不必每次翻页都重新扫盘解析整个 JSONL;换看别的会话或断线即覆盖/清空。
struct HistoryPreviewCache {
    project_id: String,
    agent: String,
    session_id: String,
    messages: Vec<MirrorMessage>,
}

/// 当前连接会话的取消句柄;整个 manager 由上层用 `Arc` 长期持有。
pub struct MobileRelayManager {
    cancel: Mutex<Option<watch::Sender<bool>>>,
    status: Mutex<MobileRelayStatusPayload>,
    /// 已连接会话的出站消息通道(请求配对码/重置配对经此送往中转)
    outbound: Mutex<Option<mpsc::UnboundedSender<DesktopToRelay>>>,
    /// 最近一次 PairingUpdate 的配对状态(断线清空)
    paired: Mutex<Option<bool>>,
    /// 项目结构的最新快照(上层 store 经 update_sessions 喂入,后端据此组装增量)
    sessions: Mutex<Vec<MobileProject>>,
    /// pane → 项目路径(镜像订阅与输入辅助定位用)
    pane_paths: Mutex<HashMap<String, String>>,
    /// pane → 是否属于 SSH 远程项目(本地文件/技能扫描需拒绝远程项目)
    pane_is_ssh: Mutex<HashMap<String, bool>>,
    /// pane → PTY id(移动端指令写穿与终端视图快照目标)
    pane_ptys: Mutex<HashMap<String, u32>>,
    /// 属于 PC 原生 GUI 会话的 pane 集合（无 PTY，不支持终端视图，走 AgentSessionManager 桥接）
    pane_is_agent: Mutex<HashSet<String>>,
    /// GUI 会话 pane → 底层驱动键名（供技能扫描回落用）
    pane_drivers: Mutex<HashMap<String, String>>,
    /// 已订阅镜像的 pane 集合
    mirror_subs: Mutex<HashMap<String, MirrorSub>>,
    /// 已订阅终端屏幕快照流的 pane 集合
    terminal_subs: Mutex<HashMap<String, TerminalSub>>,
    /// 已订阅流式终端字节流的 pane 集合（与 `terminal_subs` 对同一 pane 互斥）
    terminal_stream_subs: Mutex<HashMap<String, TerminalStreamSub>>,
    /// 流式终端推送的定时与窗口参数（生产恒为 [`StreamTiming::DEFAULT`]，单测改短）
    stream_timing: StreamTiming,
    /// 历史会话只读预览的单槽分页缓存(断线清空)
    history_preview_cache: Mutex<Option<HistoryPreviewCache>>,
    /// 每 pane 最近成功写入的移动端指令原文:会话记录回流时把匹配的
    /// user 消息来源改标为 "mobile"(见 relabel_mobile_sources)
    recent_mobile_cmds: Mutex<HashMap<String, Vec<MobileCmd>>>,
    /// 上一条移动端指令写完(含提交回车)的信号:指令按到达顺序串行写入,
    /// 见 [`handle_mobile_command`]
    command_tail: Mutex<Option<oneshot::Receiver<()>>>,
    /// 指令正文与提交回车之间的间隔:生产恒为 [`MOBILE_SUBMIT_DELAY`],单测改短
    submit_delay: Duration,
    /// 移动端附件登记表(分块接收 / 就绪 / 回收,见 [`upload`])
    uploads: upload::UploadRegistry,
    /// 长连保活 / 探活参数:生产恒为 [`KEEPALIVE`],单测改短
    keepalive: Keepalive,
    /// 桌面侧状态查询(项目表 / 启动器 / PTY 写穿 / AI 会话身份)
    host: Arc<dyn RelayHost>,
    /// 状态与动作出口(原来的四个 Tauri 事件)
    events: Arc<dyn RelayEvents>,
    /// 异步任务的落脚运行时,首次 `apply` 时惰性创建
    spawner: OnceLock<Option<Spawner>>,
}

impl MobileRelayManager {
    /// 自持一个后台 tokio 运行时(2 个工作线程,首次 [`apply`] 时才创建)。
    ///
    /// [`apply`]: MobileRelayManager::apply
    pub fn new(host: Arc<dyn RelayHost>, events: Arc<dyn RelayEvents>) -> Self {
        Self {
            cancel: Mutex::new(None),
            status: Mutex::new(MobileRelayStatusPayload::simple("disconnected")),
            outbound: Mutex::new(None),
            paired: Mutex::new(None),
            sessions: Mutex::new(Vec::new()),
            pane_paths: Mutex::new(HashMap::new()),
            pane_is_ssh: Mutex::new(HashMap::new()),
            pane_ptys: Mutex::new(HashMap::new()),
            pane_is_agent: Mutex::new(HashSet::new()),
            pane_drivers: Mutex::new(HashMap::new()),
            mirror_subs: Mutex::new(HashMap::new()),
            terminal_subs: Mutex::new(HashMap::new()),
            terminal_stream_subs: Mutex::new(HashMap::new()),
            stream_timing: StreamTiming::DEFAULT,
            history_preview_cache: Mutex::new(None),
            recent_mobile_cmds: Mutex::new(HashMap::new()),
            command_tail: Mutex::new(None),
            submit_delay: MOBILE_SUBMIT_DELAY,
            uploads: upload::UploadRegistry::new(),
            keepalive: KEEPALIVE,
            host,
            events,
            spawner: OnceLock::new(),
        }
    }

    /// 复用调用方已有的 tokio 运行时(需要 time + net 两个驱动)。
    pub fn with_runtime(
        host: Arc<dyn RelayHost>,
        events: Arc<dyn RelayEvents>,
        handle: tokio::runtime::Handle,
    ) -> Self {
        let manager = Self::new(host, events);
        let _ = manager.spawner.set(Some(Spawner::External(handle)));
        manager
    }

    /// 把一个后台任务丢上运行时;运行时建不起来时返回 false(仅在系统资源耗尽时发生)。
    fn spawn<F>(&self, fut: F) -> bool
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let spawner = self.spawner.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("mt-relay")
                .enable_all()
                .build()
                .map(Spawner::Owned)
                .map_err(|e| tracing::error!("[mobile-relay] tokio runtime unavailable: {e}"))
                .ok()
        });
        match spawner {
            Some(s) => {
                s.handle().spawn(fut);
                true
            }
            None => false,
        }
    }

    fn set_status(&self, mut payload: MobileRelayStatusPayload) {
        // 断开/重连中时配对状态不可知,清空避免陈旧值误导 UI
        if payload.status != "connected" {
            *self.paired.lock() = None;
        }
        payload.paired = *self.paired.lock();
        *self.status.lock() = payload.clone();
        self.events.status_changed(payload);
    }

    /// 中转推送 PairingUpdate 时更新配对状态并重发 status。
    fn set_paired(&self, paired: bool) {
        *self.paired.lock() = Some(paired);
        let mut payload = self.status.lock().clone();
        payload.paired = Some(paired);
        *self.status.lock() = payload.clone();
        self.events.status_changed(payload);
    }

    /// 查询当前连接状态(打开设置页时取初始值,后续靠 [`RelayEvents`] 增量更新)。
    pub fn current_status(&self) -> MobileRelayStatusPayload {
        self.status.lock().clone()
    }

    /// 向中转发送消息(仅已连接时可用)。
    fn send(&self, msg: DesktopToRelay) -> Result<(), String> {
        let outbound = self.outbound.lock();
        match outbound.as_ref() {
            Some(tx) => tx.send(msg).map_err(|_| "connection closing".into()),
            None => Err("not connected to relay".into()),
        }
    }

    /// 请求中转签发一次性配对码;结果经 [`RelayEvents::pairing_code`] 推回。
    pub fn request_pairing_code(&self) -> Result<(), String> {
        self.send(DesktopToRelay::RequestPairingCode)
    }

    /// 重置配对:吊销移动端全部凭证;结果经状态回调的 `paired` 字段推回。
    pub fn reset_pairing(&self) -> Result<(), String> {
        self.send(DesktopToRelay::ResetPairing)
    }

    /// 启动器或可用 GUI 驱动名单变化后重发一次全量快照(不为启动器单开增量消息)。
    pub fn launchers_changed(&self) {
        self.send_snapshot();
    }

    /// 桌面端 GUI 会话内容/交互有变动时调用：立即唤醒正在订阅该 GUI 会话的推送任务。
    pub fn kick_agent_mirror(&self, pane_id: &str) {
        if let Some(sub) = self.mirror_subs.lock().get(pane_id)
            && sub.is_agent
        {
            sub.kick.notify_one();
        }
    }

    /// 接收上层 store 喂入的项目全量状态:组装增量推给中转,存下新状态,
    /// 更新 pane→路径映射;被订阅镜像的 pane 消失时通知移动端并撤销订阅。
    pub fn update_sessions(&self, projects: Vec<SyncProject>) {
        let mut pane_paths: HashMap<String, String> = HashMap::new();
        let mut pane_is_ssh: HashMap<String, bool> = HashMap::new();
        let mut pane_ptys: HashMap<String, u32> = HashMap::new();
        let mut pane_is_agent: HashSet<String> = HashSet::new();
        let mut pane_drivers: HashMap<String, String> = HashMap::new();
        for p in &projects {
            let is_ssh = p.ssh_connection_id.is_some();
            for pane in &p.panes {
                pane_paths.insert(pane.pane_id.clone(), p.path.clone());
                pane_is_ssh.insert(pane.pane_id.clone(), is_ssh);
                if let Some(pty_id) = pane.pty_id {
                    pane_ptys.insert(pane.pane_id.clone(), pty_id);
                }
                if pane.session_kind.as_deref() == Some("agent") {
                    pane_is_agent.insert(pane.pane_id.clone());
                }
                if let Some(driver) = pane.driver.as_ref() {
                    pane_drivers.insert(pane.pane_id.clone(), driver.clone());
                }
            }
        }
        *self.pane_ptys.lock() = pane_ptys;
        *self.pane_is_agent.lock() = pane_is_agent;
        *self.pane_drivers.lock() = pane_drivers;

        // 订阅中（对话镜像或终端视图）的 pane 已不在活跃集合 → 撤订并通知 PaneClosed
        let mut gone_set: HashSet<String> = {
            let subs = self.mirror_subs.lock();
            subs.keys()
                .filter(|id| !pane_paths.contains_key(*id))
                .cloned()
                .collect()
        };
        {
            let term_subs = self.terminal_subs.lock();
            for id in term_subs.keys() {
                if !pane_paths.contains_key(id) {
                    gone_set.insert(id.clone());
                }
            }
        }
        {
            let stream_subs = self.terminal_stream_subs.lock();
            for id in stream_subs.keys() {
                if !pane_paths.contains_key(id) {
                    gone_set.insert(id.clone());
                }
            }
        }
        for pane_id in gone_set {
            self.unsubscribe_pane(&pane_id);
            self.unsubscribe_terminal(&pane_id);
            let _ = self.send(DesktopToRelay::PaneClosed { pane_id });
        }
        // 离开活跃集合的 pane 的附件登记一并摘掉(未发出过的连文件删),就绪过期的顺手清
        self.prune_uploads(&pane_paths, Instant::now());
        *self.pane_paths.lock() = pane_paths;
        *self.pane_is_ssh.lock() = pane_is_ssh;

        let next: Vec<MobileProject> = projects
            .into_iter()
            .map(|p| MobileProject {
                can_start_session: can_start_session(&p.path, p.ssh_connection_id.as_deref()),
                project_id: p.project_id,
                name: p.name,
                group_path: p.group_path,
                panes: p
                    .panes
                    .into_iter()
                    .map(|x| MobilePane {
                        pane_id: x.pane_id,
                        title: x.title,
                        status: x.status,
                        needs_attention: x.needs_attention,
                        done_seq: x.done_seq,
                        session_kind: x.session_kind,
                        driver: x.driver,
                    })
                    .collect(),
            })
            .collect();

        let delta = {
            let mut sessions = self.sessions.lock();
            let delta = diff_sessions(&sessions, &next);
            *sessions = next;
            delta
        };
        if let Some((upserts, removed_project_ids)) = delta {
            // 未连接/无移动端时发送失败无妨:移动端上线会拿到全量快照
            let _ = self.send(DesktopToRelay::SessionsDelta {
                upserts,
                removed_project_ids,
            });
        }
    }

    /// 回发一条发起会话回执(成功带 pane_id,失败带 reason)。
    fn send_start_receipt(
        &self,
        request_id: String,
        pane_id: Option<String>,
        reason: Option<StartSessionFailReason>,
    ) {
        let _ = self.send(DesktopToRelay::StartSessionReceipt {
            request_id,
            ok: reason.is_none(),
            pane_id,
            reason,
        });
    }

    /// 桌面侧执行完发起流程后回执:ok = pane 已建且启动命令已写入 PTY。
    /// `reason` 仅失败时携带。
    pub fn start_session_result(
        &self,
        request_id: String,
        ok: bool,
        pane_id: Option<String>,
        reason: Option<StartSessionFailReason>,
    ) {
        self.send_start_receipt(
            request_id,
            if ok { pane_id } else { None },
            if ok {
                None
            } else {
                reason.or(Some(StartSessionFailReason::SpawnFailed))
            },
        );
    }

    /// 撤销单个镜像订阅(幂等)。
    fn unsubscribe_pane(&self, pane_id: &str) {
        if let Some(sub) = self.mirror_subs.lock().remove(pane_id) {
            let _ = sub.cancel_tx.send(true);
        }
    }

    /// 撤销单个终端屏幕快照 / 流式终端订阅(幂等)。
    fn unsubscribe_terminal(&self, pane_id: &str) {
        if let Some(sub) = self.terminal_subs.lock().remove(pane_id) {
            let _ = sub.cancel_tx.send(true);
        }
        if let Some(sub) = self.terminal_stream_subs.lock().remove(pane_id) {
            let _ = sub.cancel_tx.send(true);
        }
    }

    /// 移动端刚对这个 pane 有过操作(按键 / 指令 / 点选作答 / 滑动):它的终端推送回最快档并当场
    /// 查一轮,回显不吃慢档的延迟(见 [`TerminalPacer`])。没订阅终端视图就什么都不做。
    fn kick_terminal(&self, pane_id: &str) {
        if let Some(sub) = self.terminal_subs.lock().get(pane_id) {
            sub.kick.notify_one();
        }
        if let Some(sub) = self.terminal_stream_subs.lock().get(pane_id) {
            sub.kick.notify_one();
        }
    }

    /// 撤销全部镜像与终端订阅并清空历史预览缓存(与中转断线时调用;移动端重连后会重新订阅)。
    fn clear_mirror_subs(&self) {
        *self.history_preview_cache.lock() = None;
        let subs: Vec<MirrorSub> = self
            .mirror_subs
            .lock()
            .drain()
            .map(|(_, s)| s)
            .collect();
        for sub in subs {
            let _ = sub.cancel_tx.send(true);
        }
        let term_subs: Vec<TerminalSub> = self
            .terminal_subs
            .lock()
            .drain()
            .map(|(_, sub)| sub)
            .collect();
        for sub in term_subs {
            let _ = sub.cancel_tx.send(true);
        }
        let stream_subs: Vec<TerminalStreamSub> = self
            .terminal_stream_subs
            .lock()
            .drain()
            .map(|(_, sub)| sub)
            .collect();
        for sub in stream_subs {
            let _ = sub.cancel_tx.send(true);
        }
    }

    /// 登记一条已写入 PTY 的移动端指令原文(镜像回流改标来源用,每 pane 上限
    /// [`MOBILE_CMD_KEEP`] 条)。
    fn record_mobile_cmd(&self, pane_id: &str, text: &str) {
        self.record_mobile_cmd_at(pane_id, text, SystemTime::now());
    }

    fn record_mobile_cmd_at(&self, pane_id: &str, text: &str, recorded_at: SystemTime) {
        self.record_mobile_cmd_with(pane_id, text, &[], recorded_at);
    }

    /// 同 [`Self::record_mobile_cmd_at`],另带这条指令随附粘进终端的附件插入文本
    /// (回流比对时要从用户文本里剔掉,见 [`upload::attachment_echo_key`])。
    fn record_mobile_cmd_with(
        &self,
        pane_id: &str,
        text: &str,
        attachments: &[String],
        recorded_at: SystemTime,
    ) {
        let echo_key =
            (!attachments.is_empty()).then(|| upload::attachment_echo_key(text, attachments));
        let mut map = self.recent_mobile_cmds.lock();
        let list = map.entry(pane_id.to_string()).or_default();
        list.push(MobileCmd {
            text: text.trim().to_string(),
            attachments: attachments.to_vec(),
            echo_key,
            recorded_at,
            claimed_ts: None,
        });
        if list.len() > MOBILE_CMD_KEEP {
            list.remove(0);
        }
    }

    /// 镜像消息回流时调用:与移动端指令登记逐字匹配的 user 消息改标 "mobile"。
    /// 不匹配保持 "desktop"(误差方向安全:最多把移动端指令标成桌面输入)。
    ///
    /// 一条登记只认领一条消息(认领后记下该消息的时间戳,不再匹配新消息);
    /// 整份历史([`RelabelScope::History`])另有两条约束,见该枚举。
    /// 只持 `recent_mobile_cmds` 一把锁且期间不碰别的锁(叶子锁):增量泵持着
    /// runtime 锁调、换绑在不持锁时调,两种顺序都不会与点选作答的泵死锁。
    fn relabel_mobile_sources(
        &self,
        pane_id: &str,
        messages: &mut [MirrorMessage],
        scope: RelabelScope,
    ) {
        let mut map = self.recent_mobile_cmds.lock();
        let Some(list) = map.get_mut(pane_id) else {
            return;
        };
        // 这一轮已被认领 / 认回的登记:同一轮里一条登记只配一条消息
        // (重解析时时间戳与原文都相同的两条消息,也只认回一条)
        let mut used: Vec<usize> = Vec::new();
        for msg in messages.iter_mut() {
            if msg.source != "desktop" {
                continue;
            }
            // 作答标记按结构化 labels 对账——多题标记的 content 是合并文本,
            // 与逐条登记的单个 label 对不上。全部选中项都出自本端登记才改标;
            // 打断标记(labels 为空)不参与
            let texts: Vec<&str> = if msg.kind.as_deref() == Some("questionAnswered") {
                msg.labels.iter().map(String::as_str).collect()
            } else {
                vec![msg.content.trim()]
            };
            if texts.is_empty() {
                continue;
            }
            let at = parse_mirror_timestamp(&msg.timestamp);
            let start = used.len();
            for text in &texts {
                match find_mobile_cmd(list, &used, text, &msg.timestamp, at, scope) {
                    Some(i) => used.push(i),
                    None => break,
                }
            }
            if used.len() - start == texts.len() {
                msg.source = "mobile".into();
                for &i in &used[start..] {
                    list[i].claimed_ts = Some(msg.timestamp.clone());
                }
            } else {
                used.truncate(start);
            }
        }
    }

    /// 回发一条指令/作答回执(成功时 reason 为 None)。
    fn send_command_receipt(
        &self,
        pane_id: String,
        command_id: String,
        result: Result<(), CommandFailReason>,
    ) {
        let _ = self.send(DesktopToRelay::CommandReceipt {
            pane_id,
            command_id,
            ok: result.is_ok(),
            reason: result.err(),
        });
    }

    /// 提交回车之前要先补的按键:只有输入经过 ConPTY 的 Codex 需要,其余返回 None。
    ///
    /// 便携 ConPTY 下 Codex(0.177.3 实测)不开控制台的 VT input,conhost 把
    /// `ESC[200~` / `ESC[201~` 丢掉,正文到它手里只是一串快速按键。它靠自带的粘贴突发检测
    /// 认粘贴:处理完最后一个字之后约 120ms 内的回车算正文里的换行。处理一个字约 1ms,
    /// [`MOBILE_SUBMIT_DELAY`] 因此只够短句用 —— 36 字时好时坏,126 字从不提交(issue #117)。
    ///
    /// End 是非字符键,Codex 读到它就结束突发,后面的回车照常提交;靠的是按键先后而不是
    /// 时长,与正文多长无关(实测到 4000 字)。光标本来就在末尾,没有别的效果。
    ///
    /// agent 以 hook 上报的为准,没有再看输入检测,最后才是 pane 上记着的会话身份。
    fn paste_burst_breaker(&self, pty_id: u32) -> Option<&'static str> {
        if !self.host.win32_input_mode(pty_id) {
            return None;
        }
        let agent = self
            .host
            .hook_session(pty_id)
            .and_then(|s| s.agent)
            .or_else(|| self.host.ai_session_agent(pty_id))
            .or_else(|| self.host.pane_session(pty_id).and_then(|s| s.agent))?;
        (AgentKind::parse(&agent) == Some(AgentKind::Codex)).then(|| {
            assist::encode_terminal_key(TerminalKey::End, self.host.app_cursor_mode(pty_id))
        })
    }

    /// 把一条移动端指令写穿到 pane:附件 → 正文 → 等 [`Self::submit_delay`] → 单独一个
    /// `\r`(为什么分开写见 [`MOBILE_SUBMIT_DELAY`];Codex 在回车之前多一个 End,见
    /// [`Self::paste_burst_breaker`])。全写同一个 PTY;回车写不进去
    /// 同样算失败 —— 正文停在输入框里没提交,回执不能报成功。
    ///
    /// 带附件时先整体校验([`Self::claim_attachments`]):任一附件不存在 / 未就绪 / 属于
    /// 别的 pane 就回 `AttachmentNotReady`,**一个字节都不写**。通过后每个附件的插入文本
    /// (加好引号的路径)作为**一次粘贴**单独写入(开着 bracketed paste 就包起来 —— 与桌面
    /// 粘贴剪贴板图片同形:粘贴内容恰好是一个路径、不带尾随空白,agent 才有机会把图片路径
    /// 认成附件),分隔用的空格写在粘贴结束标记**之外**,当作敲入的字符;各隔一拍。
    /// 有附件时正文可以为空。Ok 带回写进去的附件插入文本(登记改标用)。
    ///
    /// 等待是 `tokio::time::sleep`,不占运行时线程,也不持任何锁。
    async fn write_mobile_command(
        &self,
        pane_id: &str,
        text: &str,
        attachments: &[String],
    ) -> Result<Vec<String>, CommandFailReason> {
        let pty_id = self.pane_ptys.lock().get(pane_id).copied();
        let pty_id = pty_id.ok_or(CommandFailReason::PaneNotFound)?;
        let inserts = if attachments.is_empty() {
            Vec::new()
        } else {
            self.claim_attachments(pane_id, attachments)?
        };
        let bracketed = self.host.bracketed_paste(pty_id);
        for insert in &inserts {
            let mut body = mobile_command_body(insert, bracketed);
            body.push(' ');
            self.host
                .write_pty(pty_id, body)
                .map_err(|_| CommandFailReason::WriteFailed)?;
            tokio::time::sleep(self.submit_delay).await;
        }
        if !text.is_empty() {
            let body = mobile_command_body(text, bracketed);
            self.host
                .write_pty(pty_id, body)
                .map_err(|_| CommandFailReason::WriteFailed)?;
            tokio::time::sleep(self.submit_delay).await;
        }
        if let Some(key) = self.paste_burst_breaker(pty_id) {
            self.host
                .write_pty(pty_id, key.into())
                .map_err(|_| CommandFailReason::WriteFailed)?;
        }
        self.host
            .write_pty(pty_id, "\r".into())
            .map_err(|_| CommandFailReason::WriteFailed)?;
        Ok(inserts)
    }

    /// 增量泵一次镜像:读绑定文件的新字节喂解析器,新消息改标来源、并入缓存并
    /// 推送 MirrorAppend。全程持 runtime 锁——泵有两个调用方(1s 轮询与点选
    /// 作答),「读文件→喂解析→挪偏移」必须原子,否则同一段字节会被喂两次。
    /// 文件被截断/整份重写(偏移之前的原文对不上,见 [`mirror::TailCursor`])时清空
    /// runtime,下一轮轮询重新绑定。
    fn pump_mirror(
        &self,
        pane_id: &str,
        messages: &Mutex<Vec<MirrorMessage>>,
        runtime: &Mutex<Option<MirrorRuntime>>,
    ) {
        let mut slot = runtime.lock();
        let Some(rt) = slot.as_mut() else { return };
        match mirror::read_appended(&rt.path, &mut rt.cursor) {
            Some(bytes) => {
                if bytes.is_empty() {
                    return;
                }
                let mut new_msgs = rt.parser.feed(&bytes);
                if new_msgs.is_empty() {
                    return;
                }
                // 移动端指令/作答回流:匹配的消息改标 "mobile"
                self.relabel_mobile_sources(pane_id, &mut new_msgs, RelabelScope::Appended);
                messages.lock().extend(new_msgs.clone());
                let _ = self.send(DesktopToRelay::MirrorAppend {
                    pane_id: pane_id.into(),
                    messages: new_msgs,
                });
            }
            None => *slot = None,
        }
    }

    /// 某 PTY 已知的精确会话身份:hook 上报优先(会随 `/clear` / `/new` 实时切换),
    /// 缺席时回落桌面端 pane 上记录的会话身份(如未开 hook 或 Codex resume 不重报 SessionStart)。
    fn known_session(&self, pty_id: u32) -> Option<crate::host::HookSessionId> {
        self.host
            .hook_session(pty_id)
            .or_else(|| self.host.pane_session(pty_id))
    }

    /// 这一轮的定位输入。绑定分两层,每轮重取(PTY 映射、hook 上报都可能后到):
    /// 1. 已有精确会话身份(hook 上报或 resume 写回的 pane 身份)→ 只认该会话的文件,
    ///    未落盘就等(空镜像),不退启发式——退了就会串到同项目其他 pane 的会话;
    /// 2. 无会话身份(未启用 hook)→ 退回"项目最新文件 + AI 启动时刻下限"启发式,
    ///    只找本 pane 那家 agent 的记录;同项目多个 Codex pane 按 [`CodexPeers`] 分。
    ///
    /// 这几问都是查内存表,每轮问一遍没有代价;贵的是拿着答案去扫磁盘,
    /// 那一步由 [`MirrorLocator::needs_locate`] 把关。
    fn mirror_locate_key(&self, pane_id: &str) -> LocateKey {
        let pty_id = self.pane_ptys.lock().get(pane_id).copied();
        if let Some(pty) = pty_id
            && let Some(s) = self.known_session(pty)
        {
            return LocateKey::Hook {
                pty_id: pty,
                agent: s.agent,
                session_id: s.session_id,
            };
        }
        // 启发式的前提是"这个 agent 会往磁盘写我们认识的会话记录"。
        // opencode 不写(或格式不认),此时退启发式就会绑到同项目里 Claude/
        // Codex 的最新文件,把别人的对话贴到这个 pane 上——比空镜像更糟。
        let agent = pty_id.and_then(|id| self.host.ai_session_agent(id));
        if let Some(agent) = agent.as_deref()
            && !mirror::agent_has_session_log(agent)
        {
            return LocateKey::NoLog {
                pty_id,
                agent: agent.to_string(),
            };
        }
        let started = pty_id.and_then(|id| self.host.ai_session_started_at(id));
        let codex_peers = self.codex_peers(pane_id, agent.as_deref(), started);
        LocateKey::Heuristic {
            pty_id,
            agent,
            started,
            codex_peers,
        }
    }

    /// 同项目里其他 Codex pane 划给本 pane 的范围(口径见 [`CodexPeers`])。
    ///
    /// 只在本 pane 跑的是 Codex、且知道启动时刻时才算:别家的记录不带建会话时刻,
    /// 分不出来,照旧镜像项目最新的那个。同伴分两种 ——
    /// - 有 hook 身份的:它的会话是哪个已经确定,记进 `claimed` 不许别人绑;它的启动
    ///   时刻**不**当区间上界(hook 扶正记的启动时刻可能晚于它建会话,也没必要)。
    /// - 没有 hook 身份的:按启动时刻排队,晚于本 pane 的最早一个就是上界。
    ///   同一时刻启动的按 pane id 排,保证两个 pane 不会认领同一段。
    fn codex_peers(
        &self,
        pane_id: &str,
        agent: Option<&str>,
        started: Option<SystemTime>,
    ) -> CodexPeers {
        let is_codex =
            |agent: Option<&str>| agent.and_then(AgentKind::parse) == Some(AgentKind::Codex);
        let mut peers = CodexPeers::default();
        let Some(started) = started.filter(|_| is_codex(agent)) else {
            return peers;
        };
        let peer_panes: Vec<String> = {
            let paths = self.pane_paths.lock();
            let Some(own) = paths.get(pane_id).map(|p| windows_eq_key(p)) else {
                return peers;
            };
            paths
                .iter()
                .filter(|(id, path)| id.as_str() != pane_id && windows_eq_key(path) == own)
                .map(|(id, _)| id.clone())
                .collect()
        };
        let peer_ptys: Vec<(String, u32)> = {
            let ptys = self.pane_ptys.lock();
            peer_panes
                .into_iter()
                .filter_map(|id| ptys.get(&id).map(|pty| (id, *pty)))
                .collect()
        };
        for (peer_id, pty) in peer_ptys {
            let peer_agent = self.host.ai_session_agent(pty);
            if let Some(hook) = self.known_session(pty) {
                // codex 的 SessionStart 会被误推断成 claude-code,输入检测那边认的是 codex 也算
                if is_codex(hook.agent.as_deref()) || is_codex(peer_agent.as_deref()) {
                    peers.claimed.push(hook.session_id);
                }
                continue;
            }
            if !is_codex(peer_agent.as_deref()) {
                continue;
            }
            peers.contested = true;
            if let Some(peer_started) = self.host.ai_session_started_at(pty)
                && (peer_started, peer_id.as_str()) > (started, pane_id)
            {
                peers.next_start = Some(
                    peers
                        .next_start
                        .map_or(peer_started, |cur| cur.min(peer_started)),
                );
            }
        }
        peers.claimed.sort();
        peers.claimed.dedup();
        peers
    }

    /// 镜像轮询的一轮:必要时重新定位,换绑或增量泵。**全是阻塞文件 IO**,
    /// 只在阻塞线程池上跑(见 [`mirror_task`])。
    ///
    /// `locate` 是定位函数本身(生产传 [`locate_session_file`]),单测注入计数替身。
    fn mirror_round(
        &self,
        job: &MirrorJob,
        locator: &mut MirrorLocator,
        now: Instant,
        locate: impl Fn(&str, &LocateKey) -> Option<(PathBuf, MirrorAgent)>,
    ) {
        let key = self.mirror_locate_key(&job.pane_id);
        let bound = job.runtime.lock().as_ref().map(|rt| rt.path.clone());
        if locator.needs_locate(&key, bound.as_deref(), now) {
            locator.resolved = locate(&job.project_path, &key);
            locator.key = Some(key);
            locator.at = Some(now);
        }
        match locator.resolved.clone() {
            None => {
                // 属于本轮会话的文件尚未出现(AI 刚启动还没落盘):先给空快照,出现后再重发
                if !locator.sent_initial {
                    locator.sent_initial = true;
                    let _ = self.send(DesktopToRelay::MirrorSnapshot {
                        pane_id: job.pane_id.clone(),
                        messages: vec![],
                        has_more: false,
                    });
                }
            }
            Some((path, agent)) if bound.as_deref() != Some(path.as_path()) => {
                // 首次绑定或换绑到更新的会话文件:全量解析 + 重发快照
                if self.rebind_mirror(job, path, agent) {
                    locator.sent_initial = true;
                }
            }
            // 增量与「文件被截断→清运行态待重绑」都在泵里
            Some(_) => self.pump_mirror(&job.pane_id, &job.messages, &job.runtime),
        }
    }

    /// 换绑:整份解析新文件并重发快照。返回是否绑上(文件读不了 = 没绑上,下一轮再试)。
    ///
    /// 解析用一只新解析器、在锁外做完(文件可能不小,解析可能几百毫秒,不该让点选
    /// 作答的泵干等);换入运行态与替换消息缓存在同一次持锁内完成,防点选作答的泵
    /// 在中间插进来喂错解析器。
    ///
    /// 全量同样要改标来源:移动端发起的新会话里第一条指令、重订阅时早先发过的
    /// 移动端指令都只在这份全量里出现,不改标就一律显示成桌面输入。改标也在锁外
    /// (只取叶子锁 `recent_mobile_cmds`)。
    fn rebind_mirror(&self, job: &MirrorJob, path: PathBuf, agent: MirrorAgent) -> bool {
        let mut parser = MirrorParser::new(agent, &job.project_path);
        let Some((mut msgs, cursor)) = mirror::parse_whole_file(&path, &mut parser) else {
            return false;
        };
        self.relabel_mobile_sources(&job.pane_id, &mut msgs, RelabelScope::History);
        let (page, has_more) = {
            let mut slot = job.runtime.lock();
            *slot = Some(MirrorRuntime {
                parser,
                path,
                cursor,
            });
            let mut m = job.messages.lock();
            *m = msgs;
            history_slice(&m, None, MIRROR_PAGE_SIZE)
        };
        let _ = self.send(DesktopToRelay::MirrorSnapshot {
            pane_id: job.pane_id.clone(),
            messages: page,
            has_more,
        });
        true
    }

    /// 分页取数:从订阅的消息缓存里取 seq < before_seq 的最近一页并回发。
    /// GUI 会话在内存触顶且持久化库仍有更早回合时，异步补载一页后再切片返回。
    fn send_mirror_history(self: &Arc<Self>, pane_id: &str, before_seq: u64) {
        let (slice, needs_db_load, messages_arc, has_older_arc) = {
            let subs = self.mirror_subs.lock();
            let Some(sub) = subs.get(pane_id) else { return };
            let messages = sub.messages.lock();
            let (page, has_more_in_mem) =
                history_slice(&messages, Some(before_seq), MIRROR_PAGE_SIZE);
            let db_more = sub.has_older_in_db.load(Ordering::Acquire);
            let needs_load = sub.is_agent && !has_more_in_mem && db_more;
            (
                (page, has_more_in_mem || db_more),
                needs_load,
                sub.messages.clone(),
                sub.has_older_in_db.clone(),
            )
        };
        if !needs_db_load {
            let (messages, has_more) = slice;
            let _ = self.send(DesktopToRelay::MirrorHistory {
                pane_id: pane_id.into(),
                messages,
                has_more,
            });
            return;
        }
        let mgr = Arc::clone(self);
        let pid = pane_id.to_string();
        self.spawn(async move {
            let host = Arc::clone(&mgr.host);
            let pid_load = pid.clone();
            let _ = tokio::task::spawn_blocking(move || host.agent_load_older(&pid_load)).await;
            if let Some(mut snap) = mgr.host.agent_mirror(&pid) {
                mgr.relabel_mobile_sources(&pid, &mut snap.messages, RelabelScope::History);
                has_older_arc.store(snap.has_older_in_db, Ordering::Release);
                *messages_arc.lock() = snap.messages;
            }
            let (messages, has_more_in_mem) = {
                let locked = messages_arc.lock();
                history_slice(&locked, Some(before_seq), MIRROR_PAGE_SIZE)
            };
            let has_more = has_more_in_mem || has_older_arc.load(Ordering::Acquire);
            let _ = mgr.send(DesktopToRelay::MirrorHistory {
                pane_id: pid,
                messages,
                has_more,
            });
        });
    }

    /// 发送当前全量快照(握手成功后 / 收到中转的快照请求时 / 启动器配置变化时)。
    /// 启动器名单从宿主现取:它是低频数据,没必要在内存里再维护一份副本。
    fn send_snapshot(&self) {
        let projects = self.sessions.lock().clone();
        let launchers = self
            .host
            .launchers()
            .into_iter()
            .map(|l| MobileLauncher {
                id: l.id,
                name: l.name,
            })
            .collect();
        let gui_drivers = self.host.gui_drivers();
        let _ = self.send(DesktopToRelay::SessionsSnapshot {
            projects,
            launchers,
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            gui_drivers,
            supports_agent_sessions: true,
            supports_terminal_stream: true,
        });
    }

    /// 应用新的中转地址、桌面端密钥与桌面身份:先停旧连接;地址非空则启动新的重连循环。
    /// 地址为空字符串 = 断开并停用。
    pub fn apply(self: &Arc<Self>, relay_url: &str, desktop_key: &str, identity: DesktopIdentity) {
        if let Some(tx) = self.cancel.lock().take() {
            let _ = tx.send(true);
        }
        let url = match normalize_relay_url(relay_url) {
            Some(u) => u,
            None => {
                self.set_status(MobileRelayStatusPayload::simple("disconnected"));
                return;
            }
        };

        // WSS 需要 rustls CryptoProvider;显式装 ring 后端(依赖树只编译了 ring)。
        let _ = rustls::crypto::ring::default_provider().install_default();

        let (cancel_tx, cancel_rx) = watch::channel(false);
        *self.cancel.lock() = Some(cancel_tx);
        let desktop_key = desktop_key.to_string();
        let manager = Arc::clone(self);
        let spawned = self.spawn(async move {
            connection_loop(manager, url, desktop_key, identity, cancel_rx).await;
        });
        if !spawned {
            self.set_status(MobileRelayStatusPayload::simple("disconnected"));
        }
    }

    /// 建立镜像订阅:终端 pane 走会话文件轮询,PC 原生 GUI 会话走内存实时事件流推送。
    /// 重复订阅先撤旧再建新(移动端重连后重订阅拿到新快照)。
    fn subscribe_pane(self: &Arc<Self>, pane_id: String) {
        self.unsubscribe_pane(&pane_id);
        let Some(project_path) = self.pane_paths.lock().get(&pane_id).cloned() else {
            // pane 已不存在(或从未同步):直接告知已关闭
            let _ = self.send(DesktopToRelay::PaneClosed { pane_id });
            return;
        };

        let is_agent = self.pane_is_agent.lock().contains(&pane_id);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let messages = Arc::new(Mutex::new(Vec::new()));
        let runtime = Arc::new(Mutex::new(None));
        let has_older_in_db = Arc::new(AtomicBool::new(false));
        let kick = Arc::new(Notify::new());
        self.mirror_subs.lock().insert(
            pane_id.clone(),
            MirrorSub {
                cancel_tx,
                messages: messages.clone(),
                runtime: runtime.clone(),
                is_agent,
                has_older_in_db: has_older_in_db.clone(),
                kick: kick.clone(),
            },
        );
        let manager = Arc::clone(self);
        if is_agent {
            self.spawn(async move {
                agent_mirror_task(manager, pane_id, messages, has_older_in_db, kick, cancel_rx)
                    .await;
            });
            return;
        }
        let job = Arc::new(MirrorJob {
            pane_id,
            project_path,
            messages,
            runtime,
        });
        self.spawn(async move {
            mirror_task(manager, job, cancel_rx).await;
        });
    }

    /// 建立终端屏幕快照订阅：仅允许订阅当前活跃终端 AI pane（守住 ADR 0002）。
    /// PC 原生 GUI 会话没有 PTY，直接忽略订阅（不发 PaneClosed，避免误关对话页）。
    fn subscribe_terminal(self: &Arc<Self>, pane_id: String) {
        self.unsubscribe_terminal(&pane_id);
        if self.pane_is_agent.lock().contains(&pane_id) {
            return;
        }
        if !self.pane_paths.lock().contains_key(&pane_id) {
            let _ = self.send(DesktopToRelay::PaneClosed { pane_id });
            return;
        }
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let kick = Arc::new(Notify::new());
        self.terminal_subs.lock().insert(
            pane_id.clone(),
            TerminalSub {
                cancel_tx,
                kick: kick.clone(),
            },
        );
        let manager = Arc::clone(self);
        self.spawn(async move {
            terminal_screen_task(manager, pane_id, kick, cancel_rx).await;
        });
    }

    /// 建立流式终端订阅：仅允许订阅当前活跃终端 AI pane（守住 ADR 0002），与旧快照订阅互斥。
    /// PC 原生 GUI 会话没有 PTY，直接忽略订阅（不发 PaneClosed，避免误关对话页）。
    fn subscribe_terminal_stream(
        self: &Arc<Self>,
        pane_id: String,
        resume: Option<TerminalStreamCursor>,
    ) {
        self.unsubscribe_terminal(&pane_id);
        if self.pane_is_agent.lock().contains(&pane_id) {
            return;
        }
        if !self.pane_paths.lock().contains_key(&pane_id) {
            let _ = self.send(DesktopToRelay::PaneClosed { pane_id });
            return;
        }
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let kick = Arc::new(Notify::new());
        let (ack_tx, ack_rx) = mpsc::unbounded_channel();
        self.terminal_stream_subs.lock().insert(
            pane_id.clone(),
            TerminalStreamSub {
                cancel_tx,
                kick: kick.clone(),
                ack_tx,
            },
        );
        let manager = Arc::clone(self);
        self.spawn(async move {
            terminal_stream_task(manager, pane_id, resume, kick, ack_rx, cancel_rx).await;
        });
    }

    /// 收到移动端发来的流式终端确认，推给对应 pane 的流任务推进窗口。
    fn handle_terminal_stream_ack(&self, pane_id: &str, epoch: u64, seq: u64) {
        if let Some(sub) = self.terminal_stream_subs.lock().get(pane_id) {
            let _ = sub.ack_tx.send((epoch, seq));
        }
    }
}

/// 能否在该项目远程发起 AI 会话。
///
/// SSH 远程项目与 WSL 根项目一律为否:它们的对话镜像目前一定是空的
/// (`mirror` 只认本机 Windows 宿主来源),在那儿开会话等于盲发指令。
/// WSL **关联**项目(根路径是普通 Windows 路径)不在此列——它的镜像可用与否取决于
/// 启动器把 AI 起在哪一侧,那是既有的 v1 镜像限制,不由本判定兜底。
pub fn can_start_session(path: &str, ssh_connection_id: Option<&str>) -> bool {
    ssh_connection_id.is_none() && !is_wsl_unc_path(path)
}

/// 一次连接尝试的结局。
enum Attempt {
    /// 握手成功且后来断线(网络抖动/中转重启) → 立即从头重连
    ConnectedThenLost,
    /// 没连上/握手失败 → 退避后重试
    Failed,
    /// 版本不匹配 → 停止循环
    VersionMismatch { expected: u32, actual: u32 },
    /// 密钥被拒(填错 / 中转未配置) → 停止循环,重试无意义
    Rejected(DesktopRejectReason),
    /// 用户取消(改地址/清空地址) → 停止循环,状态由调用方设置
    Cancelled,
}

async fn connection_loop(
    manager: Arc<MobileRelayManager>,
    url: String,
    desktop_key: String,
    identity: DesktopIdentity,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut attempt: u32 = 0;
    loop {
        let status = if attempt == 0 {
            "connecting"
        } else {
            "reconnecting"
        };
        manager.set_status(MobileRelayStatusPayload::simple(status));

        match connect_once(&manager, &url, &desktop_key, &identity, &mut cancel_rx).await {
            Attempt::Cancelled => return,
            Attempt::VersionMismatch { expected, actual } => {
                manager.set_status(MobileRelayStatusPayload {
                    status: "versionMismatch".into(),
                    expected_version: Some(expected),
                    actual_version: Some(actual),
                    paired: None,
                    supports_multi_desktop: None,
                });
                return;
            }
            // 配置问题不是网络问题:停在明确状态上,等用户改配置后重新「保存并连接」
            Attempt::Rejected(reason) => {
                manager.set_status(MobileRelayStatusPayload::simple(reject_status(reason)));
                return;
            }
            Attempt::ConnectedThenLost => attempt = 1,
            Attempt::Failed => attempt = attempt.saturating_add(1),
        }

        let delay = backoff_delay(attempt);
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = cancel_rx.changed() => return,
        }
    }
}

/// 握手拒绝原因 → 上层状态串(各类配置/上限问题的修法与文案各自独立)。
fn reject_status(reason: DesktopRejectReason) -> &'static str {
    match reason {
        DesktopRejectReason::InvalidKey => "authFailed",
        DesktopRejectReason::KeyNotConfigured => "keyNotConfigured",
        DesktopRejectReason::InvalidDesktopId => "invalidDesktopId",
        DesktopRejectReason::RoomLimitReached => "roomLimitReached",
        // 版本不匹配走 Attempt::VersionMismatch 分支,不会到这里
        DesktopRejectReason::VersionMismatch => "versionMismatch",
    }
}

/// 单次连接:建连 → hello(带密钥与桌面身份)→ 等 ack → 已连接后挂住直到断线/取消。
async fn connect_once(
    manager: &Arc<MobileRelayManager>,
    url: &str,
    desktop_key: &str,
    identity: &DesktopIdentity,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Attempt {
    let connect = tokio_tungstenite::connect_async(url);
    let mut ws = tokio::select! {
        r = connect => match r {
            Ok((ws, _)) => ws,
            Err(e) => {
                tracing::warn!("[mobile-relay] connect failed: {e}");
                return Attempt::Failed;
            }
        },
        _ = cancel_rx.changed() => return Attempt::Cancelled,
    };

    let desktop_id = {
        let trimmed = identity.id.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    let desktop_name = identity
        .name
        .as_deref()
        .map(sanitize_pane_title)
        .filter(|s| !s.is_empty());
    let hello = DesktopToRelay::Hello {
        protocol_version: PROTOCOL_VERSION,
        desktop_key: desktop_key.to_string(),
        desktop_id,
        desktop_name,
    };
    let hello_text = match serde_json::to_string(&hello) {
        Ok(text) => text,
        Err(e) => {
            tracing::error!("[mobile-relay] failed to serialize hello message: {e}");
            return Attempt::Failed;
        }
    };
    if ws.send(Message::Text(hello_text.into())).await.is_err() {
        return Attempt::Failed;
    }

    // 等待握手响应
    let ack = tokio::select! {
        r = tokio::time::timeout(HANDSHAKE_TIMEOUT, ws.next()) => r,
        _ = cancel_rx.changed() => return Attempt::Cancelled,
    };
    let supports_multi_desktop = match ack {
        Ok(Some(Ok(Message::Text(text)))) => match serde_json::from_str::<RelayToDesktop>(&text) {
            Ok(RelayToDesktop::HelloAck {
                supports_multi_desktop,
                ..
            }) => supports_multi_desktop,
            Ok(RelayToDesktop::HelloReject {
                reason,
                expected_version,
                actual_version,
            }) => {
                return match reason {
                    DesktopRejectReason::VersionMismatch => Attempt::VersionMismatch {
                        expected: expected_version.unwrap_or(PROTOCOL_VERSION),
                        actual: actual_version.unwrap_or(PROTOCOL_VERSION),
                    },
                    other => Attempt::Rejected(other),
                }
            }
            // 握手期不该出现其他消息;当协议错乱处理
            Ok(_) | Err(_) => return Attempt::Failed,
        },
        _ => return Attempt::Failed,
    };

    manager.set_status(MobileRelayStatusPayload {
        supports_multi_desktop: Some(supports_multi_desktop),
        ..MobileRelayStatusPayload::simple("connected")
    });

    // 注册出站通道(配对码请求/重置配对/结构快照经此发送)
    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<DesktopToRelay>();
    *manager.outbound.lock() = Some(outbound_tx);

    // 连上即推一份全量快照:覆盖"桌面端重连时移动端已在线"的场景
    manager.send_snapshot();

    // 保活 / 探活:定时 ping,中转(axum)读到即自动回 pong;收到任何帧都算活着
    let keepalive = manager.keepalive;
    let mut last_rx = Instant::now();
    let mut ping = tokio::time::interval_at(
        tokio::time::Instant::now() + keepalive.interval,
        keepalive.interval,
    );
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // 已连接:读循环 + 出站转发,直到断线/取消
    let outcome = loop {
        tokio::select! {
            msg = ws.next() => {
                if matches!(msg, Some(Ok(_))) {
                    last_rx = Instant::now();
                }
                match msg {
                    Some(Ok(Message::Text(text))) => handle_relay_message(manager, &text),
                    Some(Ok(Message::Close(_))) | None => break Attempt::ConnectedThenLost,
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        tracing::warn!("[mobile-relay] connection lost: {e}");
                        break Attempt::ConnectedThenLost;
                    }
                }
            },
            _ = ping.tick() => {
                let silent = last_rx.elapsed();
                if silent >= keepalive.timeout {
                    tracing::warn!(
                        "[mobile-relay] no frame from relay for {}s, reconnecting",
                        silent.as_secs()
                    );
                    break Attempt::ConnectedThenLost;
                }
                if ws.send(Message::Ping(Default::default())).await.is_err() {
                    break Attempt::ConnectedThenLost;
                }
            },
            out = outbound_rx.recv() => {
                if let Some(msg) = out {
                    let text = match serde_json::to_string(&msg) {
                        Ok(text) => text,
                        Err(e) => {
                            tracing::error!("[mobile-relay] failed to serialize outbound message: {e}");
                            continue;
                        }
                    };
                    if ws.send(Message::Text(text.into())).await.is_err() {
                        break Attempt::ConnectedThenLost;
                    }
                }
            },
            _ = cancel_rx.changed() => {
                let _ = ws.close(None).await;
                break Attempt::Cancelled;
            }
        }
    };
    *manager.outbound.lock() = None;
    // 断线后镜像推送无处可去,撤销全部订阅;移动端重连会重新订阅
    manager.clear_mirror_subs();
    // 正在传的附件手机那边已判失败(重连后整份重传),丢掉;就绪的留着,重连后还能发
    manager.discard_inflight_uploads();
    outcome
}

/// 处理中转推来的消息(已握手连接上)。
fn handle_relay_message(manager: &Arc<MobileRelayManager>, text: &str) {
    match serde_json::from_str::<RelayToDesktop>(text) {
        Ok(RelayToDesktop::PairingCode { code }) => manager.events.pairing_code(code),
        Ok(RelayToDesktop::PairingUpdate { paired }) => manager.set_paired(paired),
        // 移动端上线,回发最新结构快照(中转不缓存)
        Ok(RelayToDesktop::SessionsSnapshotRequest) => manager.send_snapshot(),
        // 对话镜像:订阅/退订/分页
        Ok(RelayToDesktop::SubscribePane { pane_id }) => manager.subscribe_pane(pane_id),
        Ok(RelayToDesktop::UnsubscribePane { pane_id }) => manager.unsubscribe_pane(&pane_id),
        Ok(RelayToDesktop::RequestMirrorHistory {
            pane_id,
            before_seq,
        }) => manager.send_mirror_history(&pane_id, before_seq),
        // 移动端指令:按到达顺序写穿目标 pane 的 PTY(附件、正文与回车分开写),写完回执
        Ok(RelayToDesktop::MobileCommand {
            pane_id,
            command_id,
            text,
            attachments,
        }) => handle_mobile_command(manager, pane_id, command_id, text, attachments),
        // 移动端附件上传:开始 / 分块 / 取消(见 upload 模块)
        Ok(RelayToDesktop::UploadBegin {
            upload_id,
            pane_id,
            file_name,
            mime: _,
            size,
        }) => upload::handle_upload_begin(manager, upload_id, pane_id, file_name, size),
        Ok(RelayToDesktop::UploadChunk {
            upload_id,
            seq,
            data,
        }) => upload::handle_upload_chunk(manager, upload_id, seq, data),
        Ok(RelayToDesktop::UploadCancel { upload_id }) => {
            upload::handle_upload_cancel(manager, upload_id);
        }
        // 移动端点选作答 agent 提问:校验挂起后注入按键,回执复用 CommandReceipt
        Ok(RelayToDesktop::AnswerQuestion {
            pane_id,
            command_id,
            seq,
            question_id,
            question_index,
            option_index,
        }) => handle_answer_question(
            manager,
            pane_id,
            command_id,
            seq,
            question_id,
            question_index,
            option_index,
        ),
        // 移动端整组作答 agent 提问:校验仍挂起后按 CLI 规则分拍写入 PTY,回执复用 CommandReceipt
        Ok(RelayToDesktop::AnswerQuestionBatch {
            pane_id,
            command_id,
            seq,
            question_id,
            answers,
        }) => handle_answer_question_batch(manager, pane_id, command_id, seq, question_id, answers),
        // 移动端重命名会话:pane 标题归上层布局状态所有,本 crate 只做长度收敛后转交
        Ok(RelayToDesktop::RenamePane { pane_id, title }) => {
            manager.events.rename_pane(RenamePanePayload {
                pane_id,
                title: sanitize_pane_title(&title),
            });
        }
        // 移动端发起新 AI 会话:校验后交给上层建 pane(PTY 与布局都归上层管)
        Ok(RelayToDesktop::StartAiSession {
            request_id,
            project_id,
            launcher_id,
        }) => handle_start_ai_session(manager, request_id, project_id, launcher_id),
        // 移动端请求项目的历史会话列表
        Ok(RelayToDesktop::RequestSessionHistory {
            request_id,
            project_id,
        }) => handle_request_session_history(manager, request_id, project_id),
        // 移动端请求单条历史会话的只读正文(分页)
        Ok(RelayToDesktop::RequestSessionContent {
            request_id,
            project_id,
            agent,
            session_id,
            before_seq,
        }) => handle_request_session_content(
            manager, request_id, project_id, agent, session_id, before_seq,
        ),
        // 移动端基于历史会话继续对话:校验归属与白名单、反查 cwd 后交给上层建 pane
        Ok(RelayToDesktop::ResumeAiSession {
            request_id,
            project_id,
            agent,
            session_id,
        }) => handle_resume_ai_session(manager, request_id, project_id, agent, session_id),
        // 终端视图订阅/退订/应急按键/流式确认/远程滚动
        Ok(RelayToDesktop::SubscribeTerminal { pane_id }) => manager.subscribe_terminal(pane_id),
        Ok(RelayToDesktop::SubscribeTerminalStream { pane_id, resume }) => {
            manager.subscribe_terminal_stream(pane_id, resume);
        }
        Ok(RelayToDesktop::TerminalStreamAck {
            pane_id,
            epoch,
            seq,
        }) => manager.handle_terminal_stream_ack(&pane_id, epoch, seq),
        Ok(RelayToDesktop::UnsubscribeTerminal { pane_id }) => {
            manager.unsubscribe_terminal(&pane_id);
        }
        Ok(RelayToDesktop::SendTerminalKey {
            pane_id,
            command_id,
            key,
        }) => handle_send_terminal_key(manager, pane_id, command_id, key),
        Ok(RelayToDesktop::TerminalScroll {
            pane_id,
            command_id,
            lines,
        }) => handle_terminal_scroll(manager, pane_id, command_id, lines),
        // 输入辅助：@ 文件补全、/ 技能补全
        Ok(RelayToDesktop::RequestProjectFiles {
            request_id,
            pane_id,
            query,
        }) => handle_request_project_files(manager, request_id, pane_id, query),
        Ok(RelayToDesktop::RequestProjectSkills {
            request_id,
            pane_id,
        }) => handle_request_project_skills(manager, request_id, pane_id),
        Ok(RelayToDesktop::ReplyApproval {
            pane_id,
            command_id,
            request_id,
            action,
            reason,
            suggestion_payload,
        }) => handle_reply_approval(
            manager,
            pane_id,
            command_id,
            request_id,
            action,
            reason,
            suggestion_payload,
        ),
        Ok(RelayToDesktop::InterruptSession {
            pane_id,
            command_id,
        }) => handle_interrupt_session(manager, pane_id, command_id),
        Ok(RelayToDesktop::StartGuiSession {
            request_id,
            project_id,
            driver,
        }) => handle_start_gui_session(manager, request_id, project_id, driver),
        Ok(_) => {}
        Err(_) => tracing::warn!("[mobile-relay] unparseable relay message (ignored)"),
    }
}

/// pane 自定义标题的字符数上限。桌面端 tab 栏是一行横排,超长标题会把同组其它
/// tab 挤出可视区;截断而不是拒绝——用户改的名字过长是手滑,不该整条改名失败。
const MAX_PANE_TITLE_CHARS: usize = 64;

/// 收敛移动端传来的标题:去首尾空白、砍掉控制字符、限长。
/// 空串是合法输入(= 清除自定义名),原样交给上层处理。
fn sanitize_pane_title(title: &str) -> String {
    title
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PANE_TITLE_CHARS)
        .collect()
}

/// [`RelayEvents::rename_pane`] 的载荷:交给上层改布局里那个 pane 的自定义标题。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenamePanePayload {
    pub pane_id: String,
    /// 已收敛过的标题;空串 = 清除自定义名,回落 shell 名
    pub title: String,
}

/// [`RelayEvents::start_session`] 的载荷:校验通过后交给上层执行的启动指令。
/// 命令与 shell 只在桌面端进程内流转,不回传中转(ADR 0002)。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartSessionPayload {
    pub request_id: String,
    pub project_id: String,
    pub launcher_id: String,
    /// 启动器展示名(桌面端通知文案用)
    pub launcher_name: String,
    /// 绑定的 shell 名;None = 用默认 shell
    pub shell_name: Option<String>,
    /// 要写入 PTY 的启动命令
    pub command: String,
}

/// [`RelayEvents::start_gui_session`] 的载荷：校验通过后交给上层新建 PC 原生 GUI 会话。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartGuiSessionPayload {
    pub request_id: String,
    pub project_id: String,
    /// 规范驱动键名: `"claude"` | `"codex"` | `"agy"`
    pub driver: String,
    /// 展示名(桌面端通知文案用)
    pub driver_name: String,
}

/// [`RelayEvents::resume_session`] 的载荷:历史会话校验与 cwd 反查完成后交给上层执行。
/// 命令由桌面端按 `mt_ai::agent::resume_command` 本地模板生成,从不经过移动端或中转。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeSessionPayload {
    pub request_id: String,
    pub project_id: String,
    /// 规范标识("claude" / "codex" / …)
    pub agent: String,
    /// 展示名("Claude Code" / "Codex" / …),用于桌面端审计通知
    pub agent_label: String,
    pub session_id: String,
    /// 收敛后的展示标题,用作新 pane 的自定义名
    pub title: String,
    /// 要写入 PTY 的续接命令
    pub command: String,
    /// 反查所得的会话原始启动目录(Claude 子目录会话续接用)
    pub cwd: Option<String>,
}

/// 历史会话标题 → 适合放到桌面端 tab 栏的 pane 标题:取第一个非空行、走
/// [`sanitize_pane_title`] 收敛,仍为空则回落 agent 展示名。
fn resume_pane_title(raw_title: &str, agent_label: &str) -> String {
    let first_line = raw_title
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let cleaned = sanitize_pane_title(first_line);
    if cleaned.is_empty() {
        sanitize_pane_title(agent_label)
    } else {
        cleaned
    }
}

/// 把 `mt_ai::sessions::AiSession` 映射成移动端历史条目。
fn to_mobile_history_session(
    session: mt_ai::sessions::AiSession,
    live_pane_id: Option<String>,
) -> MobileHistorySession {
    let kind = AgentKind::parse(&session.session_type);
    let agent = kind
        .map(|k| k.key().to_string())
        .unwrap_or_else(|| session.session_type.clone());
    let agent_label = kind
        .map(|k| k.spec().label.to_string())
        .unwrap_or_else(|| session.session_type.clone());
    let can_resume = mt_ai::agent::resume_command(Some(&agent), &session.id).is_some();
    MobileHistorySession {
        session_id: session.id,
        agent,
        agent_label,
        title: session.title,
        timestamp: session.timestamp,
        can_resume,
        live_pane_id,
    }
}

/// 处理移动端拉取某项目的历史会话列表。
///
/// 范围与 `StartAiSession` 一致:只覆盖本机宿主来源(SSH 远程项目与 WSL 根项目拒绝),
/// 磁盘扫描放到 tokio 阻塞线程池,不阻塞 WebSocket 读写与心跳。
fn handle_request_session_history(
    manager: &Arc<MobileRelayManager>,
    request_id: String,
    project_id: String,
) {
    let Some(project) = manager.host.project(&project_id) else {
        let _ = manager.send(DesktopToRelay::SessionHistory {
            request_id,
            project_id,
            ok: false,
            sessions: Vec::new(),
            reason: Some(HistoryFailReason::ProjectNotFound),
        });
        return;
    };
    if !can_start_session(&project.path, project.ssh_connection_id.as_deref()) {
        let _ = manager.send(DesktopToRelay::SessionHistory {
            request_id,
            project_id,
            ok: false,
            sessions: Vec::new(),
            reason: Some(HistoryFailReason::NotSupported),
        });
        return;
    }

    let mgr = Arc::clone(manager);
    let path = project.path;
    manager.spawn(async move {
        let result = tokio::task::spawn_blocking(move || mt_ai::sessions::get_ai_sessions(path))
            .await
            .map_err(|_| "history task cancelled".to_string())
            .and_then(|r| r);
        match result {
            Ok(raw) => {
                let sessions = raw
                    .into_iter()
                    .map(|s| {
                        let live = mgr.host.live_session_pane(&s.id);
                        to_mobile_history_session(s, live)
                    })
                    .collect();
                let _ = mgr.send(DesktopToRelay::SessionHistory {
                    request_id,
                    project_id,
                    ok: true,
                    sessions,
                    reason: None,
                });
            }
            Err(_) => {
                let _ = mgr.send(DesktopToRelay::SessionHistory {
                    request_id,
                    project_id,
                    ok: false,
                    sessions: Vec::new(),
                    reason: Some(HistoryFailReason::ReadFailed),
                });
            }
        }
    });
}

/// 处理移动端拉取某条历史会话的只读正文(按 `before_seq` 分页)。
///
/// 首次打开(`before_seq = None`)或缓存未命中时,先核对该会话确实归属目标项目
/// (防跨项目按 id 读全局目录里的 Codex / agy 记录),再整份解析并写入单槽缓存;
/// 上拉翻页(`before_seq = Some(_)`)命中缓存直接内存切片,零磁盘 IO。
fn handle_request_session_content(
    manager: &Arc<MobileRelayManager>,
    request_id: String,
    project_id: String,
    agent: String,
    session_id: String,
    before_seq: Option<u64>,
) {
    let send_fail = |mgr: &MobileRelayManager,
                     request_id: String,
                     project_id: String,
                     session_id: String,
                     reason: HistoryFailReason| {
        let _ = mgr.send(DesktopToRelay::SessionContent {
            request_id,
            project_id,
            session_id,
            ok: false,
            messages: Vec::new(),
            has_more: false,
            reason: Some(reason),
        });
    };

    let Some(project) = manager.host.project(&project_id) else {
        send_fail(
            manager,
            request_id,
            project_id,
            session_id,
            HistoryFailReason::ProjectNotFound,
        );
        return;
    };
    if !can_start_session(&project.path, project.ssh_connection_id.as_deref()) {
        send_fail(
            manager,
            request_id,
            project_id,
            session_id,
            HistoryFailReason::NotSupported,
        );
        return;
    }
    let Some(kind) = AgentKind::parse(&agent) else {
        send_fail(
            manager,
            request_id,
            project_id,
            session_id,
            HistoryFailReason::UnsupportedAgent,
        );
        return;
    };
    if !kind.spec().history || !mt_ai::agent::session_id_ok(&session_id) {
        send_fail(
            manager,
            request_id,
            project_id,
            session_id,
            HistoryFailReason::UnsupportedAgent,
        );
        return;
    }

    let canonical_agent = kind.key().to_string();
    // 翻页命中同会话单槽缓存:直接内存切片返回
    if let Some(before) = before_seq {
        let cached = manager.history_preview_cache.lock();
        if let Some(entry) = cached.as_ref()
            && entry.project_id == project_id
            && entry.agent == canonical_agent
            && entry.session_id == session_id
        {
            let (messages, has_more) =
                history_slice(&entry.messages, Some(before), MIRROR_PAGE_SIZE);
            drop(cached);
            let _ = manager.send(DesktopToRelay::SessionContent {
                request_id,
                project_id,
                session_id,
                ok: true,
                messages,
                has_more,
                reason: None,
            });
            return;
        }
    }

    let mgr = Arc::clone(manager);
    let path = project.path;
    manager.spawn(async move {
        let pid = project_id.clone();
        let sid = session_id.clone();
        let agent_key = canonical_agent.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let sessions = mt_ai::sessions::get_ai_sessions(path.clone())
                .map_err(|_| HistoryFailReason::ReadFailed)?;
            let belongs = sessions
                .iter()
                .any(|s| s.id == sid && AgentKind::parse(&s.session_type) == Some(kind));
            if !belongs {
                return Err(HistoryFailReason::SessionNotFound);
            }
            mirror::parse_session_history_messages(&path, &agent_key, &sid)
                .map_err(|_| HistoryFailReason::ReadFailed)
        })
        .await
        .map_err(|_| HistoryFailReason::ReadFailed)
        .and_then(|r| r);

        match loaded {
            Ok(all_messages) => {
                let (messages, has_more) =
                    history_slice(&all_messages, before_seq, MIRROR_PAGE_SIZE);
                *mgr.history_preview_cache.lock() = Some(HistoryPreviewCache {
                    project_id: pid,
                    agent: canonical_agent,
                    session_id: session_id.clone(),
                    messages: all_messages,
                });
                let _ = mgr.send(DesktopToRelay::SessionContent {
                    request_id,
                    project_id,
                    session_id,
                    ok: true,
                    messages,
                    has_more,
                    reason: None,
                });
            }
            Err(reason) => {
                let _ = mgr.send(DesktopToRelay::SessionContent {
                    request_id,
                    project_id,
                    session_id,
                    ok: false,
                    messages: Vec::new(),
                    has_more: false,
                    reason: Some(reason),
                });
            }
        }
    });
}

/// 处理移动端基于历史会话继续对话:校验项目、白名单、项目归属并反查 cwd,
/// 再把本地模板生成的 resume 命令交由上层在后台新建 pane(或直接复用已在运行的 pane)。
fn handle_resume_ai_session(
    manager: &Arc<MobileRelayManager>,
    request_id: String,
    project_id: String,
    agent: String,
    session_id: String,
) {
    let Some(project) = manager.host.project(&project_id) else {
        manager.send_start_receipt(
            request_id,
            None,
            Some(StartSessionFailReason::ProjectNotFound),
        );
        return;
    };
    if !can_start_session(&project.path, project.ssh_connection_id.as_deref()) {
        manager.send_start_receipt(request_id, None, Some(StartSessionFailReason::NotSupported));
        return;
    }
    let Some(kind) = AgentKind::parse(&agent) else {
        manager.send_start_receipt(
            request_id,
            None,
            Some(StartSessionFailReason::ResumeUnsupported),
        );
        return;
    };
    if kind.resume_command(&session_id).is_none() {
        manager.send_start_receipt(
            request_id,
            None,
            Some(StartSessionFailReason::ResumeUnsupported),
        );
        return;
    }

    let mgr = Arc::clone(manager);
    let path = project.path;
    manager.spawn(async move {
        let sid = session_id.clone();
        let resolved = tokio::task::spawn_blocking(move || {
            let sessions = mt_ai::sessions::get_ai_sessions(path)
                .map_err(|_| StartSessionFailReason::SessionNotFound)?;
            let matched = sessions
                .into_iter()
                .find(|s| s.id == sid && AgentKind::parse(&s.session_type) == Some(kind))
                .ok_or(StartSessionFailReason::SessionNotFound)?;
            let command = kind
                .resume_command(&matched.id)
                .ok_or(StartSessionFailReason::ResumeUnsupported)?;
            let cwd = if kind.looks_up_session_cwd() {
                mt_ai::sessions::lookup_ai_session_cwd(matched.id.clone())
            } else {
                None
            };
            Ok((matched, command, cwd))
        })
        .await
        .map_err(|_| StartSessionFailReason::SpawnFailed)
        .and_then(|r| r);

        match resolved {
            Ok((matched, command, cwd)) => {
                let agent_label = kind.spec().label.to_string();
                let title = resume_pane_title(&matched.title, &agent_label);
                mgr.events.resume_session(ResumeSessionPayload {
                    request_id,
                    project_id,
                    agent: kind.key().to_string(),
                    agent_label,
                    session_id: matched.id,
                    title,
                    command,
                    cwd,
                });
            }
            Err(reason) => {
                mgr.send_start_receipt(request_id, None, Some(reason));
            }
        }
    });
}

/// 校验移动端的发起请求,通过则交给上层执行,不通过直接回失败回执。
///
/// 校验的是"目标存在且支持",**不**校验命令内容——命令来自桌面端配置,
/// 这是 ADR 0002 的防线本身,再做内容白名单也挡不住拼接。
fn handle_start_ai_session(
    manager: &Arc<MobileRelayManager>,
    request_id: String,
    project_id: String,
    launcher_id: String,
) {
    let Some(project) = manager.host.project(&project_id) else {
        manager.send_start_receipt(
            request_id,
            None,
            Some(StartSessionFailReason::ProjectNotFound),
        );
        return;
    };
    if !can_start_session(&project.path, project.ssh_connection_id.as_deref()) {
        manager.send_start_receipt(request_id, None, Some(StartSessionFailReason::NotSupported));
        return;
    }
    let launchers = manager.host.launchers();
    let launcher = match resolve_launcher(&launchers, &launcher_id) {
        Ok(l) => l,
        Err(reason) => {
            manager.send_start_receipt(request_id, None, Some(reason));
            return;
        }
    };

    manager.events.start_session(StartSessionPayload {
        request_id,
        project_id,
        launcher_id,
        launcher_name: launcher.name,
        shell_name: launcher.shell,
        command: launcher.command,
    });
}

/// launcher id → 启动这次会话需要的东西。空白 shell 名等同未绑定(不能拿去
/// `available_shells` 里找一个空名条目)。
fn resolve_launcher(
    launchers: &[AiLauncher],
    launcher_id: &str,
) -> Result<AiLauncher, StartSessionFailReason> {
    launchers
        .iter()
        .find(|l| l.id == launcher_id)
        .map(|l| AiLauncher {
            shell: l.shell.clone().filter(|s| !s.trim().is_empty()),
            ..l.clone()
        })
        .ok_or(StartSessionFailReason::LauncherNotFound)
}

/// 写穿移动端指令:等价本人在桌面对该终端粘贴同样内容、再按回车。走宿主的
/// 写穿口(输入跟踪 / AI marker / SSH autofill 解除全语义);AI 工作中依赖 CLI
/// 自身的输入缓冲。回执仅表示"已写入 PTY"(附件、正文与回车都写进去了),AI 真正
/// 接收以镜像回流为准。
///
/// 正文与回车之间要隔一段([`MOBILE_SUBMIT_DELAY`]),不能在连接循环里干等:整条
/// 丢进运行时异步写。多条指令**按到达顺序串行**——每条先等上一条连同回车写完
/// 再动手,否则紧挨着到的两条会交错成「正文A 正文B \r \r」。接龙(换上自己的完成
/// 信号、拿走上一条的)在这里同步做,连接循环又是逐条处理消息,队序即到达序。
/// 附件的整体校验也在轮到这条时才做(见 [`MobileRelayManager::write_mobile_command`])。
/// 移动端发起新 PC 原生 GUI 会话：校验项目存在、支持发起且驱动在本机可用后交宿主创建。
fn handle_start_gui_session(
    manager: &Arc<MobileRelayManager>,
    request_id: String,
    project_id: String,
    driver: String,
) {
    let Some(project) = manager.host.project(&project_id) else {
        manager.send_start_receipt(
            request_id,
            None,
            Some(StartSessionFailReason::ProjectNotFound),
        );
        return;
    };
    if !can_start_session(&project.path, project.ssh_connection_id.as_deref()) {
        manager.send_start_receipt(request_id, None, Some(StartSessionFailReason::NotSupported));
        return;
    }
    let drivers = manager.host.gui_drivers();
    let Some(found) = drivers.into_iter().find(|d| d.id == driver) else {
        manager.send_start_receipt(
            request_id,
            None,
            Some(StartSessionFailReason::LauncherNotFound),
        );
        return;
    };
    manager.events.start_gui_session(StartGuiSessionPayload {
        request_id,
        project_id,
        driver: found.id,
        driver_name: found.name,
    });
}

/// 移动端响应 PC 原生 GUI 会话的工具权限审批或计划审批，回执复用 CommandReceipt。
fn handle_reply_approval(
    manager: &Arc<MobileRelayManager>,
    pane_id: String,
    command_id: String,
    request_id: String,
    action: ApprovalAction,
    reason: Option<String>,
    suggestion_payload: Option<String>,
) {
    if !manager.pane_is_agent.lock().contains(&pane_id) {
        let err = if manager.pane_paths.lock().contains_key(&pane_id) {
            CommandFailReason::NotSupported
        } else {
            CommandFailReason::PaneNotFound
        };
        manager.send_command_receipt(pane_id, command_id, Err(err));
        return;
    }
    let rx = match manager.host.agent_reply_approval(
        &pane_id,
        request_id,
        action,
        reason,
        suggestion_payload,
    ) {
        Ok(rx) => rx,
        Err(reason) => {
            manager.send_command_receipt(pane_id, command_id, Err(reason));
            return;
        }
    };
    let task_manager = Arc::clone(manager);
    manager.spawn(async move {
        let result = match rx.await {
            Ok(res) => res,
            Err(_) => Err(CommandFailReason::WriteFailed),
        };
        if result.is_ok() {
            task_manager.kick_agent_mirror(&pane_id);
        }
        task_manager.send_command_receipt(pane_id, command_id, result);
    });
}

/// 移动端打断/停止正在执行的会话回合：GUI 会话调宿主 `agent_interrupt`，终端会话写 Escape。
fn handle_interrupt_session(
    manager: &Arc<MobileRelayManager>,
    pane_id: String,
    command_id: String,
) {
    let result = if manager.pane_is_agent.lock().contains(&pane_id) {
        let res = manager.host.agent_interrupt(&pane_id);
        if res.is_ok() {
            manager.kick_agent_mirror(&pane_id);
        }
        res
    } else if let Some(pty_id) = manager.pane_ptys.lock().get(&pane_id).copied() {
        let app_cursor = manager.host.app_cursor_mode(pty_id);
        let bytes = assist::encode_terminal_key(TerminalKey::Escape, app_cursor);
        let res = manager
            .host
            .write_terminal_key(pty_id, bytes.to_string())
            .map_err(|_| CommandFailReason::WriteFailed);
        if res.is_ok() {
            manager.kick_terminal(&pane_id);
        }
        res
    } else {
        Err(CommandFailReason::PaneNotFound)
    };
    manager.send_command_receipt(pane_id, command_id, result);
}

fn handle_mobile_command(
    manager: &Arc<MobileRelayManager>,
    pane_id: String,
    command_id: String,
    text: String,
    attachments: Vec<String>,
) {
    if manager.pane_is_agent.lock().contains(&pane_id) {
        let claimed = if attachments.is_empty() {
            Ok(Vec::new())
        } else {
            manager.claim_agent_attachments(&pane_id, &attachments)
        };
        let result = claimed.and_then(|files| {
            manager
                .host
                .agent_send_command(&pane_id, text.clone(), files)
        });
        if result.is_ok() {
            if !text.trim().is_empty() {
                manager.record_mobile_cmd(&pane_id, &text);
            }
            manager.kick_agent_mirror(&pane_id);
        }
        manager.send_command_receipt(pane_id, command_id, result);
        return;
    }
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let prev = manager.command_tail.lock().replace(done_rx);
    let task_manager = Arc::clone(manager);
    // 连接循环本就跑在这个运行时上,不会落到「运行时建不起来」那一支
    manager.spawn(async move {
        // 上一条的任务没了(panic / 运行时收摊)时 Err,同样放行
        if let Some(prev) = prev {
            let _ = prev.await;
        }
        let result = task_manager
            .write_mobile_command(&pane_id, &text, &attachments)
            .await
            .map(|inserts| {
                task_manager.record_mobile_cmd_with(&pane_id, &text, &inserts, SystemTime::now());
                task_manager.kick_terminal(&pane_id);
            });
        task_manager.send_command_receipt(pane_id, command_id, result);
        let _ = done_tx.send(());
    });
}

/// 移动端指令正文 → 写进 PTY 的那一段(不含提交回车)。
///
/// - bracketed paste 开着:与桌面端粘贴(mt-ui `paste_to_bytes`)共用
///   [`mt_core::paste::bracketed_paste`] —— 换行归一成 `\r`、剔掉正文里的开始 /
///   结束标记(含剔掉之后重新拼出来的;防正文提前「结束粘贴」、后半段被当按键)、
///   包上 `ESC[200~ … ESC[201~`。多行指令因此整块是粘贴内容,中途不会提交;
/// - 没开:裸写,换行一律归一成 `\n`(LF = Ctrl+J,Claude Code 输入框里是「插入
///   换行」),只让随后单独写的那个 `\r` 承担提交。
fn mobile_command_body(text: &str, bracketed: bool) -> String {
    if bracketed {
        mt_core::paste::bracketed_paste(text)
    } else {
        text.replace("\r\n", "\n").replace('\r', "\n")
    }
}

/// 移动端点选作答:回执复用 CommandReceipt,成功时登记选中项供回流改标来源。
fn handle_answer_question(
    manager: &Arc<MobileRelayManager>,
    pane_id: String,
    command_id: String,
    seq: u64,
    question_id: String,
    question_index: u32,
    option_index: u32,
) {
    let result = try_answer_question(
        manager,
        &pane_id,
        seq,
        &question_id,
        question_index,
        option_index,
    );
    if let Ok(label) = &result {
        // 登记选中项:作答回流的 questionAnswered 标记按 labels 对账改标 "mobile"
        manager.record_mobile_cmd(&pane_id, label);
        manager.kick_terminal(&pane_id);
    }
    manager.send_command_receipt(pane_id, command_id, result.map(|_| ()));
}

/// 点选作答的校验与注入,Ok 携带选中项 label。
///
/// 先增量泵一次镜像——桌面刚作答/打断而轮询还没读到时,靠泵把这 1s 窗口压到
/// 毫秒级,否则挂起校验会放行一次盲注(按键落进普通输入框)。校验→写入→推进
/// 进度在同一次 runtime 持锁内完成,防两次点按撞进度;write_pty 只是投递
/// channel(乐观 Ok),持锁跨它没有阻塞与重入风险。
/// 仍防不住的残余:桌面只把高亮移走没作答、多题在桌面先答了一题(都不落
/// 会话记录),这类错位注入无法从记录侧感知。
fn try_answer_question(
    manager: &Arc<MobileRelayManager>,
    pane_id: &str,
    seq: u64,
    question_id: &str,
    question_index: u32,
    option_index: u32,
) -> Result<String, CommandFailReason> {
    // 克隆出共享句柄立即放开订阅表锁:泵要做文件 IO,不该顶着 subs 锁做
    let handles = manager
        .mirror_subs
        .lock()
        .get(pane_id)
        .map(|sub| (sub.messages.clone(), sub.runtime.clone()));
    let Some((messages, runtime)) = handles else {
        return Err(CommandFailReason::QuestionNotPending);
    };
    manager.pump_mirror(pane_id, &messages, &runtime);

    let app_cursor = manager
        .pane_ptys
        .lock()
        .get(pane_id)
        .copied()
        .is_some_and(|pty_id| manager.host.app_cursor_mode(pty_id));

    let mut slot = runtime.lock();
    let Some(rt) = slot.as_mut() else {
        return Err(CommandFailReason::QuestionNotPending);
    };
    let Some(answer) = rt.parser.answer_keys_with_cursor(
        seq,
        question_id,
        question_index,
        option_index,
        app_cursor,
    ) else {
        return Err(CommandFailReason::QuestionNotPending);
    };
    let Some(pty_id) = manager.pane_ptys.lock().get(pane_id).copied() else {
        return Err(CommandFailReason::PaneNotFound);
    };
    manager
        .host
        .write_pty(pty_id, answer.keys)
        .map_err(|_| CommandFailReason::WriteFailed)?;
    rt.parser.mark_answered(seq);
    Ok(answer.label)
}

/// 移动端整组批量作答(t3code 风格表单统一提交):接入与 `handle_mobile_command` 同一条
/// `command_tail` 串行接龙,防与手输指令交错写进 PTY,也不阻塞 WS 连接循环。
fn handle_answer_question_batch(
    manager: &Arc<MobileRelayManager>,
    pane_id: String,
    command_id: String,
    seq: u64,
    question_id: String,
    answers: Vec<QuestionAnswerItem>,
) {
    if manager.pane_is_agent.lock().contains(&pane_id) {
        let rx = match manager
            .host
            .agent_answer_questions(&pane_id, question_id, answers)
        {
            Ok(rx) => rx,
            Err(reason) => {
                manager.send_command_receipt(pane_id, command_id, Err(reason));
                return;
            }
        };
        let task_manager = Arc::clone(manager);
        manager.spawn(async move {
            let result = match rx.await {
                Ok(res) => res,
                Err(_) => Err(CommandFailReason::WriteFailed),
            };
            if result.is_ok() {
                task_manager.kick_agent_mirror(&pane_id);
            }
            task_manager.send_command_receipt(pane_id, command_id, result);
        });
        return;
    }
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let prev = manager.command_tail.lock().replace(done_rx);
    let task_manager = Arc::clone(manager);
    manager.spawn(async move {
        if let Some(prev) = prev {
            let _ = prev.await;
        }
        let result =
            try_answer_question_batch(&task_manager, &pane_id, seq, &question_id, &answers).await;
        if let Ok(labels) = &result {
            for label in labels {
                task_manager.record_mobile_cmd(&pane_id, label);
            }
            task_manager.kick_terminal(&pane_id);
        }
        task_manager.send_command_receipt(pane_id, command_id, result.map(|_| ()));
        let _ = done_tx.send(());
    });
}

/// 分拍停顿档位 → 实际等待。`submit_delay` 为零(单测)时一律不等。
fn answer_step_pause_duration(submit_delay: Duration, pause: AnswerStepPause) -> Duration {
    if submit_delay.is_zero() {
        return Duration::ZERO;
    }
    match pause {
        AnswerStepPause::None => Duration::ZERO,
        AnswerStepPause::Key => Duration::from_millis(50),
        AnswerStepPause::Step => Duration::from_millis(100),
        AnswerStepPause::InputMode => Duration::from_millis(120),
        // 自定义文本 → 单独的提交回车:与移动端指令正文 → 回车同一个间隔
        AnswerStepPause::Submit => submit_delay,
    }
}

/// 整组批量作答的校验、进度锁定与分拍 PTY 注入。
///
/// 在持锁生成分拍计划的同时立即将 `answered_items` 置满防重入;随后放开锁按拍写入 PTY。
/// 若第一拍就写入失败则回滚进度允许重试,中途失败不回滚(PTY 状态已前移,应由终端视图兜底)。
///
/// 自定义文本拍([`AnswerStepKind::Text`])与 [`MobileRelayManager::write_mobile_command`]
/// 写指令正文完全同口径:经 [`mobile_command_body`] 编码(终端开着 bracketed paste 就包裹),
/// 等 `submit_delay`,提交回车是计划里单独的下一拍——一次写入 `文本\r` 时,稍长的回答在
/// Claude Code 里只会停在输入框不提交(见 [`MOBILE_SUBMIT_DELAY`])。
async fn try_answer_question_batch(
    manager: &Arc<MobileRelayManager>,
    pane_id: &str,
    seq: u64,
    question_id: &str,
    answers: &[QuestionAnswerItem],
) -> Result<Vec<String>, CommandFailReason> {
    let handles = manager
        .mirror_subs
        .lock()
        .get(pane_id)
        .map(|sub| (sub.messages.clone(), sub.runtime.clone()));
    let Some((messages, runtime)) = handles else {
        return Err(CommandFailReason::QuestionNotPending);
    };
    manager.pump_mirror(pane_id, &messages, &runtime);

    let Some(pty_id) = manager.pane_ptys.lock().get(pane_id).copied() else {
        return Err(CommandFailReason::PaneNotFound);
    };
    let app_cursor = manager.host.app_cursor_mode(pty_id);

    let plan: AnswerBatchPlan = {
        let mut slot = runtime.lock();
        let Some(rt) = slot.as_mut() else {
            return Err(CommandFailReason::QuestionNotPending);
        };
        let Some(plan) =
            rt.parser
                .answer_batch_plan_with_cursor(seq, question_id, answers, app_cursor)
        else {
            return Err(CommandFailReason::QuestionNotPending);
        };
        rt.parser.mark_all_answered(seq, question_id);
        plan
    };

    for (idx, step) in plan.steps.iter().enumerate() {
        let data = match step.kind {
            AnswerStepKind::Keys => step.keys.clone(),
            AnswerStepKind::Text => {
                mobile_command_body(&step.keys, manager.host.bracketed_paste(pty_id))
            }
        };
        if manager.host.write_pty(pty_id, data).is_err() {
            if idx == 0
                && let Some(rt) = runtime.lock().as_mut()
            {
                rt.parser.rollback_answered(seq, question_id);
            }
            return Err(CommandFailReason::WriteFailed);
        }
        let wait = answer_step_pause_duration(manager.submit_delay, step.pause);
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    Ok(plan.labels)
}

/// 终端视图快照轮询任务：按 [`TerminalPacer`] 定的节拍查目标 PTY 的无锁画面代数，
/// 代数变了才提取快照，内容也变了才推送 [`DesktopToRelay::TerminalScreen`]。
async fn terminal_screen_task(
    manager: Arc<MobileRelayManager>,
    pane_id: String,
    kick: Arc<Notify>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut pacer = TerminalPacer::default();
    loop {
        let mut pushed = false;
        if let Some(pty_id) = manager.pane_ptys.lock().get(&pane_id).copied()
            && let Some(generation) = manager.host.terminal_generation(pty_id)
            && pacer.is_new(pty_id, generation)
            && let Some(screen) = manager.host.terminal_screen(pty_id)
            && pacer.admit(pty_id, screen.generation, screen_fingerprint(&screen))
        {
            pushed = true;
            let _ = manager.send(DesktopToRelay::TerminalScreen {
                pane_id: pane_id.clone(),
                cols: screen.cols,
                rows: screen.rows,
                cursor_row: screen.cursor_row,
                cursor_col: screen.cursor_col,
                cursor_visible: screen.cursor_visible,
                alt_screen: screen.alt_screen,
                lines: screen.lines,
            });
        }

        let wait = pacer.next_interval(pushed);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = kick.notified() => pacer.kick(),
            _ = cancel_rx.changed() => return,
        }
    }
}

/// 终端视图推送的节拍与去重(纯状态机,单测钉它)。三道闸:
///
/// - **代数没变不取快照**:代数是无锁读的 `AtomicU64`;取快照要锁 grid,与 reader 线程抢锁;
/// - **内容没变不发**:代数每推进一批字节就 +1,可只改窗口标题、响铃、模式位、光标原地重定位
///   这类输出画面逐字不变。照发等于把整屏连同最多 120 行回滚原样再传一遍(每帧数十 KB),
///   所以按内容指纹([`screen_fingerprint`])比,与上次推出去的相同就不发;
/// - **一直在变就放慢**:AI 干活时 TUI 的转圈与计时每一轮都在变,按 200ms 推就是每秒 5 整屏。
///   连续推满 [`TERMINAL_BACKOFF_ROUNDS`] 轮降一档(200 → 400 → 800ms),手机端看到新画面的
///   最坏延迟停在 800ms(上限 1s 以内)。任何一轮查下来没有新画面、或移动端对这个 pane 有操作
///   ([`MobileRelayManager::kick_terminal`]),当场回到最快档 —— 回显与收尾那一屏不吃慢档的延迟。
#[derive(Debug, Default)]
struct TerminalPacer {
    /// 上次看过的 `(pty, 画面代数)`:没变就不取快照
    seen: Option<(u32, u64)>,
    /// 上次推出去的那一屏的内容指纹
    sent: Option<u64>,
    /// 连续几轮都推了新画面
    streak: u32,
}

impl TerminalPacer {
    /// 这个 `(pty, 代数)` 还没看过(值得锁 grid 取一份快照)。
    fn is_new(&self, pty_id: u32, generation: u64) -> bool {
        self.seen != Some((pty_id, generation))
    }

    /// 取到快照之后定夺发不发:内容与上次推出去的相同就不发。
    fn admit(&mut self, pty_id: u32, generation: u64, fingerprint: u64) -> bool {
        self.seen = Some((pty_id, generation));
        if self.sent == Some(fingerprint) {
            return false;
        }
        self.sent = Some(fingerprint);
        true
    }

    /// 一轮查完(`pushed` = 这一轮推了新画面),返回下一轮之前该等多久。
    fn next_interval(&mut self, pushed: bool) -> Duration {
        self.streak = if pushed {
            self.streak.saturating_add(1)
        } else {
            0
        };
        match self.streak / TERMINAL_BACKOFF_ROUNDS {
            0 => TERMINAL_POLL_INTERVAL,
            1 => TERMINAL_POLL_STEADY,
            _ => TERMINAL_POLL_SLOWEST,
        }
    }

    /// 移动端刚对这个 pane 有过操作:回最快档。
    fn kick(&mut self) {
        self.streak = 0;
    }
}

/// 一屏终端快照的内容指纹:尺寸、光标、备用屏标志与逐行逐段的文字和样式,不含代数。
fn screen_fingerprint(screen: &HostTerminalScreen) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (
        screen.cols,
        screen.rows,
        screen.cursor_row,
        screen.cursor_col,
        screen.cursor_visible,
        screen.alt_screen,
    )
        .hash(&mut hasher);
    screen.lines.len().hash(&mut hasher);
    for line in &screen.lines {
        line.wrapped.hash(&mut hasher);
        line.spans.len().hash(&mut hasher);
        for span in &line.spans {
            span.text.hash(&mut hasher);
            span.fg.hash(&mut hasher);
            span.bg.hash(&mut hasher);
            (span.bold, span.dim, span.inverse).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// 移动端终端应急按键：校验目标 pane 在活跃 AI 集合且存在活 PTY，按当前 `APP_CURSOR` 模式
/// 编码成传统字节，交宿主按终端输入协议（win32-input-mode）定稿后立即写入 PTY，
/// 复用 [`DesktopToRelay::CommandReceipt`] 回执。
fn handle_send_terminal_key(
    manager: &Arc<MobileRelayManager>,
    pane_id: String,
    command_id: String,
    key: TerminalKey,
) {
    if manager.pane_is_agent.lock().contains(&pane_id) {
        manager.send_command_receipt(pane_id, command_id, Err(CommandFailReason::NotSupported));
        return;
    }
    let result = match manager.pane_ptys.lock().get(&pane_id).copied() {
        Some(pty_id) => {
            let app_cursor = manager.host.app_cursor_mode(pty_id);
            let bytes = assist::encode_terminal_key(key, app_cursor);
            manager
                .host
                .write_terminal_key(pty_id, bytes.to_string())
                .map_err(|_| CommandFailReason::WriteFailed)
        }
        None => Err(CommandFailReason::PaneNotFound),
    };
    if result.is_ok() {
        manager.kick_terminal(&pane_id);
    }
    manager.send_command_receipt(pane_id, command_id, result);
}

/// 移动端 `@` 文件补全：校验 pane 归属且非 SSH 远程项目后，在阻塞线程池扫描相对路径。
fn handle_request_project_files(
    manager: &Arc<MobileRelayManager>,
    request_id: String,
    pane_id: String,
    query: String,
) {
    let Some(project_path) = manager.pane_paths.lock().get(&pane_id).cloned() else {
        let _ = manager.send(DesktopToRelay::ProjectFiles {
            request_id,
            pane_id,
            ok: false,
            files: Vec::new(),
            truncated: false,
            reason: Some(AssistFailReason::PaneNotFound),
        });
        return;
    };
    if manager
        .pane_is_ssh
        .lock()
        .get(&pane_id)
        .copied()
        .unwrap_or(false)
    {
        let _ = manager.send(DesktopToRelay::ProjectFiles {
            request_id,
            pane_id,
            ok: false,
            files: Vec::new(),
            truncated: false,
            reason: Some(AssistFailReason::NotSupported),
        });
        return;
    }

    let mgr = Arc::clone(manager);
    manager.spawn(async move {
        let res = tokio::task::spawn_blocking(move || {
            assist::search_project_files(Path::new(&project_path), &query)
        })
        .await
        .map_err(|_| AssistFailReason::ReadFailed)
        .and_then(|r| r);

        match res {
            Ok((files, truncated)) => {
                let _ = mgr.send(DesktopToRelay::ProjectFiles {
                    request_id,
                    pane_id,
                    ok: true,
                    files,
                    truncated,
                    reason: None,
                });
            }
            Err(reason) => {
                let _ = mgr.send(DesktopToRelay::ProjectFiles {
                    request_id,
                    pane_id,
                    ok: false,
                    files: Vec::new(),
                    truncated: false,
                    reason: Some(reason),
                });
            }
        }
    });
}

/// 移动端 `/` 技能补全：按目标 pane 的项目路径与当前 AI agent 扫描本地 Skills / Commands。
fn handle_request_project_skills(
    manager: &Arc<MobileRelayManager>,
    request_id: String,
    pane_id: String,
) {
    let Some(project_path) = manager.pane_paths.lock().get(&pane_id).cloned() else {
        let _ = manager.send(DesktopToRelay::ProjectSkills {
            request_id,
            pane_id,
            ok: false,
            prefix: String::new(),
            skills: Vec::new(),
            reason: Some(AssistFailReason::PaneNotFound),
        });
        return;
    };
    if manager
        .pane_is_ssh
        .lock()
        .get(&pane_id)
        .copied()
        .unwrap_or(false)
    {
        let _ = manager.send(DesktopToRelay::ProjectSkills {
            request_id,
            pane_id,
            ok: false,
            prefix: String::new(),
            skills: Vec::new(),
            reason: Some(AssistFailReason::NotSupported),
        });
        return;
    }

    // 先取出布尔值再进 let-chain：不把 pane_is_agent 的锁带进块体（块里还要回调宿主、发消息）。
    let is_agent = manager.pane_is_agent.lock().contains(&pane_id);
    if is_agent && let Some((prefix, skills)) = manager.host.agent_project_skills(&pane_id) {
        let _ = manager.send(DesktopToRelay::ProjectSkills {
            request_id,
            pane_id,
            ok: true,
            prefix,
            skills,
            reason: None,
        });
        return;
    }

    let pty_id = manager.pane_ptys.lock().get(&pane_id).copied();
    let tracker_agent = pty_id.and_then(|id| manager.host.ai_session_agent(id));
    let hook_agent = pty_id
        .and_then(|id| manager.known_session(id))
        .and_then(|s| s.agent);
    let gui_driver = manager.pane_drivers.lock().get(&pane_id).cloned();
    // Codex 的 SessionStart hook 会被误推断成 claude-code，输入检测已识别为 codex 时以其为准
    let agent = if tracker_agent.as_deref().and_then(AgentKind::parse) == Some(AgentKind::Codex) {
        tracker_agent
    } else {
        hook_agent.or(tracker_agent).or(gui_driver)
    };

    let mgr = Arc::clone(manager);
    manager.spawn(async move {
        let res = tokio::task::spawn_blocking(move || {
            assist::scan_project_skills(Path::new(&project_path), agent.as_deref())
        })
        .await;

        match res {
            Ok((prefix, skills)) => {
                let _ = mgr.send(DesktopToRelay::ProjectSkills {
                    request_id,
                    pane_id,
                    ok: true,
                    prefix,
                    skills,
                    reason: None,
                });
            }
            Err(_) => {
                let _ = mgr.send(DesktopToRelay::ProjectSkills {
                    request_id,
                    pane_id,
                    ok: false,
                    prefix: String::new(),
                    skills: Vec::new(),
                    reason: Some(AssistFailReason::ReadFailed),
                });
            }
        }
    });
}

/// 镜像轮询任务:解析 pane 应镜像的最新会话文件,增量读取新行推送;
/// 出现更新的会话文件时重新绑定并重发快照。
///
/// 每一轮([`MobileRelayManager::mirror_round`])整个丢进 tokio 的**阻塞线程池**:
/// 定位要扫会话目录、换绑要把整份记录解析一遍、增量泵也是文件读,而中转运行时
/// 只有两个工作线程,WebSocket 收发也在上面 —— 让它们去等磁盘,移动端的指令
/// 回执与镜像推送就一起卡住。
async fn mirror_task(
    manager: Arc<MobileRelayManager>,
    job: Arc<MirrorJob>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut locator = MirrorLocator::default();

    loop {
        let round = {
            let manager = manager.clone();
            let job = job.clone();
            let mut locator = std::mem::take(&mut locator);
            tokio::task::spawn_blocking(move || {
                manager.mirror_round(&job, &mut locator, Instant::now(), locate_session_file);
                locator
            })
        };
        // 阻塞任务 panic / 运行时收摊:这条订阅就此结束(与原来任务体 panic 同结局)
        locator = match round.await {
            Ok(locator) => locator,
            Err(_) => return,
        };

        tokio::select! {
            _ = tokio::time::sleep(MIRROR_POLL_INTERVAL) => {}
            _ = cancel_rx.changed() => return,
        }
    }
}

/// 比较 PC 原生 GUI 会话前后两份完整镜像消息，决定发 `MirrorAppend` / `MirrorUpsert` / `MirrorSnapshot`
/// 或无变化 (`None`)。
///
/// 规则：
/// - `prev` 仅看 `seq >= prev_first` 之后的区间：如果宿主因 `agent_load_older` 在头部前插了老回合，
///   不发 `MirrorSnapshot` 覆盖手机当前位置（老回合走 `MirrorHistory` 回传），只比较原有起点之后的增量变化；
/// - 若任一旧 `seq` 被删除（rewind 截断、挂起审批卡已处理移除等），发 `MirrorSnapshot` 精确收敛；
/// - 若只有尾部新增且旧条完全未变 → `MirrorAppend`；
/// - 若只有少量旧条原地更新（流式打字、工具状态切换）或叠加尾部新增（总数 ≤ 16）→ `MirrorUpsert`；
/// - 否则 → `MirrorSnapshot`。
#[derive(Debug, PartialEq)]
enum AgentMirrorDiff {
    NoChange,
    Append(Vec<MirrorMessage>),
    Upsert(Vec<MirrorMessage>),
    Snapshot,
}

fn diff_agent_mirror(prev: &[MirrorMessage], next: &[MirrorMessage]) -> AgentMirrorDiff {
    if prev.is_empty() {
        return if next.is_empty() {
            AgentMirrorDiff::NoChange
        } else {
            AgentMirrorDiff::Snapshot
        };
    }
    let prev_first = prev[0].seq;
    let next_start = next.partition_point(|m| m.seq < prev_first);
    let next_tail = &next[next_start..];
    if next_tail.len() < prev.len() {
        return AgentMirrorDiff::Snapshot;
    }

    let mut next_by_seq: HashMap<u64, &MirrorMessage> = HashMap::with_capacity(next_tail.len());
    for m in next_tail {
        next_by_seq.insert(m.seq, m);
    }

    let mut mutated: Vec<MirrorMessage> = Vec::new();
    for old in prev {
        match next_by_seq.get(&old.seq) {
            Some(cur) if **cur == *old => {}
            Some(cur) => mutated.push((*cur).clone()),
            // 有旧条被移除（如挂起审批卡被解决或 rewind 截断）→ 用快照收敛
            None => return AgentMirrorDiff::Snapshot,
        }
    }

    let prev_last = prev[prev.len() - 1].seq;
    let mut appended: Vec<MirrorMessage> = Vec::new();
    for m in next_tail {
        if m.seq > prev_last {
            appended.push(m.clone());
        } else if !prev.iter().any(|o| o.seq == m.seq) {
            // 在旧区间中间插进了新 seq → 用快照保持严格顺序与一致性
            return AgentMirrorDiff::Snapshot;
        }
    }

    if mutated.is_empty() && appended.is_empty() {
        return AgentMirrorDiff::NoChange;
    }
    if mutated.is_empty() {
        return AgentMirrorDiff::Append(appended);
    }
    mutated.extend(appended);
    if mutated.len() <= 16 {
        AgentMirrorDiff::Upsert(mutated)
    } else {
        AgentMirrorDiff::Snapshot
    }
}

/// PC 原生 GUI 会话的实时镜像推送任务：直接消费内存 `AgentSessionManager` 投影，
/// 首屏推 `MirrorSnapshot`，后续流式变化按 `AGENT_MIRROR_COALESCE` 合并后推 `MirrorAppend` / `MirrorUpsert` / `MirrorSnapshot`。
async fn agent_mirror_task(
    manager: Arc<MobileRelayManager>,
    pane_id: String,
    messages_arc: Arc<Mutex<Vec<MirrorMessage>>>,
    has_older_arc: Arc<AtomicBool>,
    kick: Arc<Notify>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut last_revision: Option<u64> = None;
    let mut sent_initial = false;

    loop {
        let cur_rev = manager.host.agent_revision(&pane_id);
        let should_pull = !sent_initial || cur_rev.is_none() || cur_rev != last_revision;
        if should_pull {
            if let Some(mut snap) = manager.host.agent_mirror(&pane_id) {
                manager.relabel_mobile_sources(&pane_id, &mut snap.messages, RelabelScope::History);
                last_revision = Some(snap.revision);
                has_older_arc.store(snap.has_older_in_db, Ordering::Release);

                if !sent_initial {
                    sent_initial = true;
                    let (page, slice_more) = history_slice(&snap.messages, None, MIRROR_PAGE_SIZE);
                    *messages_arc.lock() = snap.messages;
                    let _ = manager.send(DesktopToRelay::MirrorSnapshot {
                        pane_id: pane_id.clone(),
                        messages: page,
                        has_more: slice_more || snap.has_older_in_db,
                    });
                } else {
                    let prev = messages_arc.lock().clone();
                    let diff = diff_agent_mirror(&prev, &snap.messages);
                    *messages_arc.lock() = snap.messages;
                    match diff {
                        AgentMirrorDiff::NoChange => {}
                        AgentMirrorDiff::Append(msgs) => {
                            let _ = manager.send(DesktopToRelay::MirrorAppend {
                                pane_id: pane_id.clone(),
                                messages: msgs,
                            });
                        }
                        AgentMirrorDiff::Upsert(msgs) => {
                            let _ = manager.send(DesktopToRelay::MirrorUpsert {
                                pane_id: pane_id.clone(),
                                messages: msgs,
                            });
                        }
                        AgentMirrorDiff::Snapshot => {
                            let locked = messages_arc.lock();
                            let (page, slice_more) = history_slice(&locked, None, MIRROR_PAGE_SIZE);
                            let has_more = slice_more || snap.has_older_in_db;
                            drop(locked);
                            let _ = manager.send(DesktopToRelay::MirrorSnapshot {
                                pane_id: pane_id.clone(),
                                messages: page,
                                has_more,
                            });
                        }
                    }
                }
            } else if !sent_initial {
                sent_initial = true;
                let _ = manager.send(DesktopToRelay::MirrorSnapshot {
                    pane_id: pane_id.clone(),
                    messages: Vec::new(),
                    has_more: false,
                });
            }
        }

        let kicked = tokio::select! {
            _ = kick.notified() => true,
            _ = tokio::time::sleep(AGENT_MIRROR_POLL_INTERVAL) => false,
            _ = cancel_rx.changed() => return,
        };
        if kicked {
            tokio::select! {
                _ = tokio::time::sleep(AGENT_MIRROR_COALESCE) => {}
                _ = cancel_rx.changed() => return,
            }
        }
    }
}

/// 组装结构增量:整项目 upsert(新增或内容变化)+ 项目移除。无变化返回 None。
fn diff_sessions(
    prev: &[MobileProject],
    next: &[MobileProject],
) -> Option<(Vec<MobileProject>, Vec<String>)> {
    let prev_map: HashMap<&str, &MobileProject> =
        prev.iter().map(|p| (p.project_id.as_str(), p)).collect();
    let mut upserts: Vec<MobileProject> = Vec::new();
    for p in next {
        match prev_map.get(p.project_id.as_str()) {
            Some(old) if **old == *p => {}
            _ => upserts.push(p.clone()),
        }
    }

    let next_ids: HashSet<&str> = next.iter().map(|p| p.project_id.as_str()).collect();
    let removed: Vec<String> = prev
        .iter()
        .filter(|p| !next_ids.contains(p.project_id.as_str()))
        .map(|p| p.project_id.clone())
        .collect();

    if upserts.is_empty() && removed.is_empty() {
        None
    } else {
        Some((upserts, removed))
    }
}

/// 指数退避:1s → 2s → 4s → … 封顶 60s。attempt 从 1 计。
fn backoff_delay(attempt: u32) -> Duration {
    let secs = 1u64 << attempt.saturating_sub(1).min(6); // 1,2,4,8,16,32,64
    Duration::from_secs(secs.min(60))
}

/// 用户输入的中转地址 → 桌面端 WebSocket 端点 URL。
///
/// 接受 wss/ws/https/http 前缀或无前缀(默认 wss);去尾部斜杠后拼 `/ws/desktop`。
/// 空白输入返回 None(= 未配置,不建连)。
fn normalize_relay_url(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_scheme = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        format!("wss://{trimmed}")
    };
    Some(format!("{}/ws/desktop", with_scheme.trim_end_matches('/')))
}

/// 中转设置界面要不要亮「明文传输」警告:地址会走 `ws://`(非 TLS),且主机
/// 不是回环 / 私网地址。
///
/// 前缀判定与 [`normalize_relay_url`] 逐条对齐:`ws://` 与被映射过去的 `http://`
/// 才算明文;`wss://` / `https://` / 无前缀(默认 wss)都不算。走明文时桌面端密钥
/// 在握手里、移动端指令在帧里,链路上谁都看得见 —— 拿到密钥就能向中转申请配对码、
/// 顶掉用户的手机并往 PTY 写命令。
///
/// **只警告不阻断**:本机 / 局域网自测、前面有反代终结 TLS 都是正当用法,所以
/// 回环(`localhost` / 127.0.0.0/8 / `::1`)与私网(10/8、172.16/12、192.168/16、
/// 169.254/16、fc00::/7、fe80::/10,含 IPv4 映射的 IPv6)地址不提示。认不出的主机名
/// 一律提示 —— 宁可多提醒一句。
pub fn relay_url_needs_tls_warning(input: &str) -> bool {
    let trimmed = input.trim();
    let Some(rest) = trimmed
        .strip_prefix("ws://")
        .or_else(|| trimmed.strip_prefix("http://"))
    else {
        return false;
    };
    // authority 到第一个 `/` `?` `#` 为止;userinfo(`user:pass@`)不是主机
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = relay_url_host(host_port);
    // 还没敲出主机名(输入框里只有 `ws://`)时先不吵
    !host.is_empty() && !is_local_relay_host(&host)
}

/// authority 里去掉端口后的主机名(小写、去掉结尾的 `.`)。
/// `[v6]:port` 取括号内(连同 `%zone` 一起去掉);不带括号却有多个 `:` 的
/// 当作裸 IPv6 整体取(这种写法连不上,但判定上别把它截成半截)。
fn relay_url_host(host_port: &str) -> String {
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else if host_port.matches(':').count() > 1 {
        host_port
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    let host = host.split('%').next().unwrap_or_default();
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// 回环或私网主机(见 [`relay_url_needs_tls_warning`] 的清单)。
fn is_local_relay_host(host: &str) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn local_v4(ip: Ipv4Addr) -> bool {
        ip.is_loopback() || ip.is_private() || ip.is_link_local()
    }

    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return local_v4(ip);
    }
    if let Ok(ip) = host.parse::<Ipv6Addr>() {
        return ip.is_loopback()
            || ip.is_unique_local()
            || ip.is_unicast_link_local()
            || ip.to_ipv4_mapped().is_some_and(local_v4);
    }
    false
}

/// 校验一条启动命令能否被识别为 AI 会话(「移动端」面板保存启动器时的非阻塞提示)。
///
/// 这只是把失败从"手机上等 15 秒超时"前移到配置时,**不是安全防线**:
/// 防线是"命令只能来自桌面端配置"(见 ADR 0002)。
pub fn check_launcher_command(command: &str) -> bool {
    mt_ai::is_interactive_ai_command(command.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::NoopRelayHost;

    /// 不接线的 manager:测的都是纯逻辑(退避 / URL / diff / 改标),
    /// 不碰宿主也不建连接。
    fn test_manager() -> MobileRelayManager {
        MobileRelayManager::new(Arc::new(NoopRelayHost), Arc::new(NoopRelayHost))
    }

    #[test]
    fn backoff_is_exponential_with_cap() {
        assert_eq!(backoff_delay(1), Duration::from_secs(1));
        assert_eq!(backoff_delay(2), Duration::from_secs(2));
        assert_eq!(backoff_delay(3), Duration::from_secs(4));
        assert_eq!(backoff_delay(6), Duration::from_secs(32));
        // 封顶 60s,不随 attempt 溢出
        assert_eq!(backoff_delay(7), Duration::from_secs(60));
        assert_eq!(backoff_delay(100), Duration::from_secs(60));
        assert_eq!(backoff_delay(u32::MAX), Duration::from_secs(60));
    }

    #[test]
    fn normalize_relay_url_schemes() {
        assert_eq!(
            normalize_relay_url("wss://relay.example.com").as_deref(),
            Some("wss://relay.example.com/ws/desktop")
        );
        assert_eq!(
            normalize_relay_url("ws://192.168.1.5:8080").as_deref(),
            Some("ws://192.168.1.5:8080/ws/desktop")
        );
        // http(s) 自动映射到 ws(s)
        assert_eq!(
            normalize_relay_url("https://relay.example.com/").as_deref(),
            Some("wss://relay.example.com/ws/desktop")
        );
        assert_eq!(
            normalize_relay_url("http://localhost:8080").as_deref(),
            Some("ws://localhost:8080/ws/desktop")
        );
        // 无前缀默认 wss(公网默认加密)
        assert_eq!(
            normalize_relay_url("relay.example.com").as_deref(),
            Some("wss://relay.example.com/ws/desktop")
        );
        // 空白 = 未配置
        assert_eq!(normalize_relay_url("   "), None);
        assert_eq!(normalize_relay_url(""), None);
    }

    /// 明文警告只看两件事:最终会不会走 `ws://`、主机是不是回环 / 私网。
    #[test]
    fn tls_warning_only_for_plaintext_ws_to_public_hosts() {
        // 公网主机走明文:要警告(含 http:// 被映射成 ws:// 的那条)
        for url in [
            "ws://relay.example.com",
            "ws://relay.example.com:8080/",
            "http://relay.example.com",
            "  ws://Relay.Example.COM  ",
            "ws://8.8.8.8:8080",
            "ws://172.32.0.1",
            "ws://[2001:db8::1]:8080",
            "ws://user:pass@relay.example.com",
            "ws://relay.example.com.",
            // 不是 `.localhost` 结尾,只是长得像
            "ws://localhost.example.com",
        ] {
            assert!(relay_url_needs_tls_warning(url), "{url} 应当警告");
        }

        // TLS(显式或默认)一律不警告
        for url in [
            "wss://relay.example.com",
            "https://relay.example.com",
            "relay.example.com",
            "",
            "   ",
            // 还没敲出主机名
            "ws://",
        ] {
            assert!(!relay_url_needs_tls_warning(url), "{url:?} 不该警告");
        }

        // 回环 / 私网走明文:不警告
        for url in [
            "ws://localhost:8080",
            "ws://LOCALHOST",
            "ws://relay.localhost",
            "http://127.0.0.1:8080",
            "ws://127.8.9.10",
            "ws://10.0.0.5",
            "ws://172.16.3.4:9000",
            "ws://172.31.255.255",
            "ws://192.168.1.5:8080/ws",
            "ws://169.254.10.20",
            "ws://[::1]:8080",
            "ws://[fd12:3456::1]",
            "ws://[fe80::1%25eth0]:8080",
            "ws://[::ffff:192.168.1.5]",
            "ws://admin@192.168.1.5",
        ] {
            assert!(!relay_url_needs_tls_warning(url), "{url} 不该警告");
        }
    }

    #[test]
    fn relay_url_host_strips_port_brackets_and_zone() {
        assert_eq!(
            relay_url_host("relay.example.com:8080"),
            "relay.example.com"
        );
        assert_eq!(relay_url_host("[::1]:8080"), "::1");
        assert_eq!(relay_url_host("[fe80::1%eth0]"), "fe80::1");
        assert_eq!(relay_url_host("::1"), "::1", "裸 IPv6 不能被截成半截");
        assert_eq!(relay_url_host("Example.COM."), "example.com");
        assert_eq!(relay_url_host(""), "");
    }

    fn project(id: &str, name: &str, panes: &[(&str, &str)]) -> MobileProject {
        MobileProject {
            project_id: id.into(),
            name: name.into(),
            panes: panes
                .iter()
                .map(|(pane_id, status)| mt_relay_protocol::MobilePane {
                    pane_id: (*pane_id).into(),
                    title: "claude".into(),
                    status: (*status).into(),
                    needs_attention: false,
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                })
                .collect(),
            can_start_session: true,
            group_path: vec![],
        }
    }

    #[test]
    fn sanitize_pane_title_trims_strips_controls_and_limits_length() {
        assert_eq!(sanitize_pane_title("  重构登录  "), "重构登录");
        // 换行/ESC 之类的控制字符会破坏 tab 栏的单行排版
        assert_eq!(sanitize_pane_title("a\nb\x1b[31mc"), "ab[31mc");
        // 全空白 = 清除自定义名
        assert_eq!(sanitize_pane_title("   "), "");
        // 按字符数限长,不是字节数——中文不该被砍成半个字
        let long = "长".repeat(100);
        assert_eq!(
            sanitize_pane_title(&long).chars().count(),
            MAX_PANE_TITLE_CHARS
        );
    }

    #[test]
    fn can_start_session_rejects_remote_and_wsl_root_projects() {
        // 普通 Windows 本地项目:可发起
        assert!(can_start_session(r"D:\Git\mini-term", None));
        assert!(can_start_session("/home/u/proj", None));

        // SSH 远程项目:镜像一定是空的,置灰
        assert!(!can_start_session("/home/u/proj", Some("conn-1")));

        // WSL 根项目(UNC 路径,含 verbatim 与大小写变体):同样置灰
        assert!(!can_start_session(r"\\wsl$\Ubuntu\home\u\proj", None));
        assert!(!can_start_session(r"\\wsl.localhost\Debian\srv", None));
        assert!(!can_start_session(r"\\?\UNC\wsl$\Ubuntu\home\u", None));
        assert!(!can_start_session(r"\\WSL.LocalHost\Ubuntu\home\u", None));
    }

    #[test]
    fn can_start_session_allows_wsl_associated_project() {
        // WSL「关联」项目的根路径是普通 Windows 路径 —— 它不置灰:
        // 镜像可用与否取决于启动器把 AI 起在哪一侧,不由本判定兜底
        assert!(can_start_session(r"D:\Git\some-wsl-linked-project", None));
    }

    #[test]
    fn diff_detects_can_start_session_change_as_upsert() {
        // 项目从本地改成 SSH 远程(或反之)必须推到移动端,否则弹层置灰状态会陈旧
        let prev = vec![project("p1", "demo", &[])];
        let mut next = prev.clone();
        next[0].can_start_session = false;
        let (upserts, removed) = diff_sessions(&prev, &next).unwrap();
        assert_eq!(upserts.len(), 1);
        assert!(!upserts[0].can_start_session);
        assert!(removed.is_empty());
    }

    #[test]
    fn reject_status_maps_each_reason_to_its_own_state() {
        // 三种拒绝的修法不同(升级 / 改密钥 / 去中转配密钥),状态串不能合并
        assert_eq!(reject_status(DesktopRejectReason::InvalidKey), "authFailed");
        assert_eq!(
            reject_status(DesktopRejectReason::KeyNotConfigured),
            "keyNotConfigured"
        );
        assert_eq!(
            reject_status(DesktopRejectReason::VersionMismatch),
            "versionMismatch"
        );
    }

    #[test]
    fn start_session_payload_serializes_camel_case() {
        // 载荷形状钉住:移动端面板与旧前端按 camelCase 读同一份字段名
        let json = serde_json::to_string(&StartSessionPayload {
            request_id: "req-1".into(),
            project_id: "p1".into(),
            launcher_id: "l1".into(),
            launcher_name: "Claude".into(),
            shell_name: Some("wsl-bash".into()),
            command: "claude".into(),
        })
        .unwrap();
        assert!(
            json.contains(r#""requestId":"req-1""#)
                && json.contains(r#""launcherName":"Claude""#)
                && json.contains(r#""shellName":"wsl-bash""#),
            "{json}"
        );
    }

    #[test]
    fn launcher_id_resolves_to_command_and_shell() {
        let launchers = vec![
            AiLauncher {
                id: "l1".into(),
                name: "Claude (WSL)".into(),
                shell: Some("wsl-bash".into()),
                command: "claude".into(),
            },
            AiLauncher {
                id: "l2".into(),
                name: "Codex".into(),
                shell: None,
                command: "codex".into(),
            },
            AiLauncher {
                id: "l3".into(),
                name: "Blank shell".into(),
                shell: Some("  ".into()),
                command: "claude".into(),
            },
        ];

        let l1 = resolve_launcher(&launchers, "l1").unwrap();
        assert_eq!(l1.command, "claude");
        assert_eq!(l1.shell.as_deref(), Some("wsl-bash"));

        // 未绑定 shell → None(上层据此用默认 shell)
        let l2 = resolve_launcher(&launchers, "l2").unwrap();
        assert_eq!(l2.command, "codex");
        assert!(l2.shell.is_none());

        // 空白 shell 名等同未绑定,不能拿去 availableShells 里找一个空名条目
        assert!(resolve_launcher(&launchers, "l3").unwrap().shell.is_none());

        // 已被删除的启动器 → launcherNotFound
        assert_eq!(
            resolve_launcher(&launchers, "gone").unwrap_err(),
            StartSessionFailReason::LauncherNotFound
        );
    }

    #[test]
    fn launcher_command_check_matches_pty_ai_detection() {
        // 面板保存时的提示口径 = PTY 输入检测口径(两处漂移就会出现
        // "面板说没问题、手机上却永远等不到 AI 会话")
        assert!(check_launcher_command("claude"));
        assert!(check_launcher_command("  codex  "));
        assert!(check_launcher_command("grok"));
        assert!(check_launcher_command("claude --dangerously-skip-permissions"));
        assert!(check_launcher_command("grok --resume"));
        // 非 AI CLI / 非交互标志:提示会被识别不了
        assert!(!check_launcher_command("npm test"));
        assert!(!check_launcher_command("claude -p 'hi'"));
        assert!(!check_launcher_command("codex --version"));
        assert!(!check_launcher_command("grok -p 'hi'"));
        assert!(!check_launcher_command(""));
    }

    #[test]
    fn diff_detects_added_project() {
        let prev = vec![];
        let next = vec![project("p1", "demo", &[("a", "ai-working")])];
        let (upserts, removed) = diff_sessions(&prev, &next).unwrap();
        assert_eq!(upserts.len(), 1);
        assert_eq!(upserts[0].project_id, "p1");
        assert!(removed.is_empty());
    }

    #[test]
    fn diff_detects_pane_status_change_as_project_upsert() {
        let prev = vec![project("p1", "demo", &[("a", "ai-working")])];
        let next = vec![project("p1", "demo", &[("a", "ai-idle")])];
        let (upserts, removed) = diff_sessions(&prev, &next).unwrap();
        assert_eq!(upserts.len(), 1);
        assert_eq!(upserts[0].panes[0].status, "ai-idle");
        assert!(removed.is_empty());
    }

    #[test]
    fn diff_detects_removed_project() {
        let prev = vec![
            project("p1", "demo", &[("a", "ai-idle")]),
            project("p2", "other", &[("b", "ai-working")]),
        ];
        let next = vec![project("p2", "other", &[("b", "ai-working")])];
        let (upserts, removed) = diff_sessions(&prev, &next).unwrap();
        assert!(upserts.is_empty());
        assert_eq!(removed, vec!["p1".to_string()]);
    }

    #[test]
    fn diff_no_change_returns_none() {
        let state = vec![project("p1", "demo", &[("a", "ai-working")])];
        assert!(diff_sessions(&state, &state.clone()).is_none());
    }

    #[test]
    fn diff_mixed_upsert_and_removal() {
        let prev = vec![
            project("p1", "demo", &[("a", "ai-idle")]),
            project("p2", "other", &[("b", "ai-working")]),
        ];
        let next = vec![
            project("p2", "other", &[("b", "error")]),
            project("p3", "new", &[("c", "ai-working")]),
        ];
        let (upserts, removed) = diff_sessions(&prev, &next).unwrap();
        let upsert_ids: Vec<&str> = upserts.iter().map(|p| p.project_id.as_str()).collect();
        assert_eq!(upsert_ids, vec!["p2", "p3"]);
        assert_eq!(removed, vec!["p1".to_string()]);
    }

    #[test]
    fn relabel_marks_matching_user_message_as_mobile_once() {
        let manager = test_manager();
        manager.record_mobile_cmd("pane-1", "  npm test ");

        let mut msgs = vec![
            MirrorMessage {
                seq: 0,
                source: "desktop".into(),
                content: "unrelated input".into(),
                timestamp: String::new(),
                ..Default::default()
            },
            MirrorMessage {
                seq: 1,
                source: "desktop".into(),
                content: "npm test".into(),
                timestamp: String::new(),
                ..Default::default()
            },
            MirrorMessage {
                seq: 2,
                source: "assistant".into(),
                content: "npm test".into(),
                timestamp: String::new(),
                ..Default::default()
            },
        ];
        manager.relabel_mobile_sources("pane-1", &mut msgs, RelabelScope::Appended);
        assert_eq!(msgs[0].source, "desktop");
        assert_eq!(msgs[1].source, "mobile");
        // assistant 消息不受影响
        assert_eq!(msgs[2].source, "assistant");

        // 记录一次性消费:同文本再次回流按桌面输入处理
        let mut again = vec![MirrorMessage {
            seq: 3,
            source: "desktop".into(),
            content: "npm test".into(),
            timestamp: String::new(),
            ..Default::default()
        }];
        manager.relabel_mobile_sources("pane-1", &mut again, RelabelScope::Appended);
        assert_eq!(again[0].source, "desktop");

        // 其他 pane 的记录互不影响
        manager.record_mobile_cmd("pane-2", "ls");
        let mut other = vec![MirrorMessage {
            seq: 0,
            source: "desktop".into(),
            content: "ls".into(),
            timestamp: String::new(),
            ..Default::default()
        }];
        manager.relabel_mobile_sources("pane-1", &mut other, RelabelScope::Appended);
        assert_eq!(other[0].source, "desktop");
    }

    /// 点选作答的回流标记按结构化 labels 对账改标——content 是多题合并文本,
    /// 与逐条登记的单个 label 对不上,不能走普通指令那条逐字匹配。
    #[test]
    fn relabel_marks_answer_markers_by_labels() {
        let manager = test_manager();
        manager.record_mobile_cmd("pane-1", "方案B");

        let marker = |seq: u64, labels: &[&str]| MirrorMessage {
            seq,
            source: "desktop".into(),
            content: labels.join(", "),
            timestamp: String::new(),
            kind: Some("questionAnswered".into()),
            ref_seq: Some(0),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };

        // 有未登记的 label(桌面替答了一题)→ 不改标,登记条目也不消费
        let mut mixed = vec![marker(2, &["方案B", "桌面答的"])];
        manager.relabel_mobile_sources("pane-1", &mut mixed, RelabelScope::Appended);
        assert_eq!(mixed[0].source, "desktop");

        // 全部选中项都出自本端登记 → 改标并消费,再来一遍不再命中
        let mut mine = vec![marker(3, &["方案B"])];
        manager.relabel_mobile_sources("pane-1", &mut mine, RelabelScope::Appended);
        assert_eq!(mine[0].source, "mobile");
        let mut again = vec![marker(4, &["方案B"])];
        manager.relabel_mobile_sources("pane-1", &mut again, RelabelScope::Appended);
        assert_eq!(again[0].source, "desktop");

        // 打断标记(labels 为空)不参与对账
        let mut interrupted = vec![marker(5, &[])];
        manager.record_mobile_cmd("pane-1", "whatever");
        manager.relabel_mobile_sources("pane-1", &mut interrupted, RelabelScope::Appended);
        assert_eq!(interrupted[0].source, "desktop");
    }

    /// RFC 3339 时间戳 → SystemTime(测试里按会话记录的时间戳算登记时刻)。
    fn at(ts: &str) -> SystemTime {
        parse_mirror_timestamp(ts).unwrap()
    }

    fn desktop_msg(seq: u64, content: &str, ts: &str) -> MirrorMessage {
        MirrorMessage {
            seq,
            source: "desktop".into(),
            content: content.into(),
            timestamp: ts.into(),
            ..Default::default()
        }
    }

    fn sources(msgs: &[MirrorMessage]) -> Vec<&str> {
        msgs.iter().map(|m| m.source.as_str()).collect()
    }

    /// 整份历史改标:早于登记时刻的同文旧桌面输入不被认走,时间戳认不得的不认;
    /// 认领后同一份历史再解析(重订阅)仍认回那一条,但增量新行不再命中。
    #[test]
    fn relabel_history_respects_record_time_and_reclaims_on_reparse() {
        let manager = test_manager();
        manager.record_mobile_cmd_at("pane-1", "继续", at("2026-01-01T00:10:00Z"));
        let history = || {
            vec![
                // 移动端发送前一天桌面敲过同样的话
                desktop_msg(0, "继续", "2025-12-31T09:00:00Z"),
                // 发送前几分钟(超出容差)
                desktop_msg(1, "继续", "2026-01-01T00:05:00Z"),
                // 真回显:落盘略早于登记也在容差内(登记在 PTY 投递之后)
                desktop_msg(2, "继续", "2026-01-01T00:09:58.120Z"),
                // 时间戳认不得:历史里一律不认
                desktop_msg(3, "继续", ""),
            ]
        };
        let mut first = history();
        manager.relabel_mobile_sources("pane-1", &mut first, RelabelScope::History);
        assert_eq!(sources(&first), ["desktop", "desktop", "mobile", "desktop"]);

        // 重订阅 = 同一份记录整份重解析:认回同一条,不多不少
        let mut again = history();
        manager.relabel_mobile_sources("pane-1", &mut again, RelabelScope::History);
        assert_eq!(sources(&again), ["desktop", "desktop", "mobile", "desktop"]);

        // 已认领的登记不再认增量新行(哪怕时间戳相同)
        let mut appended = vec![desktop_msg(4, "继续", "2026-01-01T00:09:58.120Z")];
        manager.relabel_mobile_sources("pane-1", &mut appended, RelabelScope::Appended);
        assert_eq!(appended[0].source, "desktop");
    }

    /// 同文的两条移动端指令各认各的回显;重解析时已认领的优先认回原消息,
    /// 不会被历史里更早的那条抢走而把后一条挤成桌面输入。
    #[test]
    fn relabel_history_pairs_repeated_commands_one_to_one() {
        let manager = test_manager();
        manager.record_mobile_cmd_at("pane-1", "继续", at("2026-01-01T00:00:00Z"));
        manager.record_mobile_cmd_at("pane-1", "继续", at("2026-01-01T01:00:00Z"));
        let history = || {
            vec![
                desktop_msg(0, "继续", "2026-01-01T00:00:01Z"),
                desktop_msg(1, "继续", "2026-01-01T01:00:01Z"),
                desktop_msg(2, "继续", "2026-01-01T02:00:00Z"),
            ]
        };
        let mut first = history();
        manager.relabel_mobile_sources("pane-1", &mut first, RelabelScope::History);
        assert_eq!(sources(&first), ["mobile", "mobile", "desktop"]);
        let mut again = history();
        manager.relabel_mobile_sources("pane-1", &mut again, RelabelScope::History);
        assert_eq!(sources(&again), ["mobile", "mobile", "desktop"]);
    }

    /// 作答标记在整份历史里同样按 labels 对账,重解析认回。
    #[test]
    fn relabel_history_marks_answer_markers() {
        let manager = test_manager();
        manager.record_mobile_cmd_at("pane-1", "方案B", at("2026-01-01T00:00:00Z"));
        let marker = || MirrorMessage {
            seq: 2,
            source: "desktop".into(),
            content: "方案B".into(),
            timestamp: "2026-01-01T00:00:03Z".into(),
            kind: Some("questionAnswered".into()),
            ref_seq: Some(1),
            labels: vec!["方案B".into()],
            ..Default::default()
        };
        for _ in 0..2 {
            let mut msgs = vec![marker()];
            manager.relabel_mobile_sources("pane-1", &mut msgs, RelabelScope::History);
            assert_eq!(msgs[0].source, "mobile");
        }
    }

    /// 登记上限按条数滚动,已认领的也占名额(最老的先出)。
    #[test]
    fn mobile_cmd_registry_is_bounded() {
        let manager = test_manager();
        for i in 0..MOBILE_CMD_KEEP + 5 {
            manager.record_mobile_cmd("pane-1", &format!("cmd {i}"));
        }
        let map = manager.recent_mobile_cmds.lock();
        let list = &map["pane-1"];
        assert_eq!(list.len(), MOBILE_CMD_KEEP);
        assert_eq!(list[0].text, "cmd 5");
    }

    // ── 移动端指令写穿:正文与提交回车分两次写 ──

    /// 记下每一次 PTY 写入的宿主。`bracketed` 模拟终端里的 agent 开没开
    /// bracketed paste,`reject` 让写入一律失败(PTY 已没了);`hook_agent` /
    /// `input_agent` 是 hook 与输入检测各自认出的 agent,`win32_input` 模拟输入经过 ConPTY。
    #[derive(Default)]
    struct RecordingHost {
        writes: Mutex<Vec<(u32, String)>>,
        bracketed: bool,
        reject: bool,
        hook_agent: Option<&'static str>,
        input_agent: Option<&'static str>,
        win32_input: bool,
    }

    impl RelayHost for RecordingHost {
        fn launchers(&self) -> Vec<AiLauncher> {
            Vec::new()
        }
        fn project(&self, _project_id: &str) -> Option<RelayProject> {
            None
        }
        fn write_pty(&self, pty_id: u32, data: String) -> Result<(), String> {
            if self.reject {
                return Err("pty gone".into());
            }
            self.writes.lock().push((pty_id, data));
            Ok(())
        }
        fn bracketed_paste(&self, _pty_id: u32) -> bool {
            self.bracketed
        }
        fn win32_input_mode(&self, _pty_id: u32) -> bool {
            self.win32_input
        }
        fn hook_session(&self, _pty_id: u32) -> Option<HookSessionId> {
            self.hook_agent.map(|agent| HookSessionId {
                agent: Some(agent.into()),
                session_id: "sid".into(),
            })
        }
        fn ai_session_agent(&self, _pty_id: u32) -> Option<String> {
            self.input_agent.map(Into::into)
        }
        fn ai_session_started_at(&self, _pty_id: u32) -> Option<SystemTime> {
            None
        }
    }

    /// 接上真运行时的 manager:pane-1 → PTY 7,出站通道接到测试手里收回执。
    struct CommandFixture {
        rt: tokio::runtime::Runtime,
        manager: Arc<MobileRelayManager>,
        host: Arc<RecordingHost>,
        outbound: mpsc::UnboundedReceiver<DesktopToRelay>,
    }

    type Receipt = (String, bool, Option<CommandFailReason>);

    impl CommandFixture {
        fn new(host: RecordingHost, submit_delay: Duration) -> Self {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_time()
                .build()
                .unwrap();
            let host = Arc::new(host);
            let mut manager = MobileRelayManager::with_runtime(
                host.clone(),
                Arc::new(NoopRelayHost),
                rt.handle().clone(),
            );
            manager.submit_delay = submit_delay;
            manager.pane_ptys.lock().insert("pane-1".into(), 7);
            let (tx, outbound) = mpsc::unbounded_channel();
            *manager.outbound.lock() = Some(tx);
            Self {
                rt,
                manager: Arc::new(manager),
                host,
                outbound,
            }
        }

        fn send(&self, pane_id: &str, command_id: &str, text: &str) {
            handle_mobile_command(
                &self.manager,
                pane_id.into(),
                command_id.into(),
                text.into(),
                Vec::new(),
            );
        }

        /// 按到达顺序等齐 n 条指令回执(超时即失败)。
        fn receipts(&mut self, n: usize) -> Vec<Receipt> {
            let outbound = &mut self.outbound;
            self.rt.block_on(async move {
                let mut out = Vec::new();
                while out.len() < n {
                    let msg = tokio::time::timeout(Duration::from_secs(5), outbound.recv())
                        .await
                        .expect("等回执超时")
                        .expect("出站通道已关");
                    if let DesktopToRelay::CommandReceipt {
                        command_id,
                        ok,
                        reason,
                        ..
                    } = msg
                    {
                        out.push((command_id, ok, reason));
                    }
                }
                out
            })
        }

        fn writes(&self) -> Vec<String> {
            self.host
                .writes
                .lock()
                .iter()
                .map(|(_, data)| data.clone())
                .collect()
        }
    }

    fn ok_receipt(command_id: &str) -> Receipt {
        (command_id.into(), true, None)
    }

    /// 正文与回车分两次写、先正文后回车、同一个 PTY;两次都写完才回执成功,
    /// 并登记原文供回流改标。
    #[test]
    fn mobile_command_writes_text_then_enter_separately() {
        let mut fx = CommandFixture::new(RecordingHost::default(), Duration::from_millis(1));
        let text = "解释一下 crates/mt-relay/src/relay.rs 里镜像轮询为什么要丢进阻塞线程池";
        fx.send("pane-1", "c1", text);
        assert_eq!(fx.receipts(1), [ok_receipt("c1")]);
        assert_eq!(fx.writes(), [text, "\r"]);
        assert!(fx.host.writes.lock().iter().all(|(pty, _)| *pty == 7));
        let registry = fx.manager.recent_mobile_cmds.lock();
        assert_eq!(registry["pane-1"][0].text, text);
    }

    /// 终端开着 bracketed paste:正文按桌面粘贴同一编码包裹(多行的换行归一成
    /// `\r`,只是粘贴内容),提交回车照旧单独写在结束标记之后。
    #[test]
    fn mobile_command_wraps_body_when_bracketed_paste_is_on() {
        let host = RecordingHost {
            bracketed: true,
            ..Default::default()
        };
        let mut fx = CommandFixture::new(host, Duration::from_millis(1));
        fx.send("pane-1", "c1", "第一行\n第二行");
        assert_eq!(fx.receipts(1), [ok_receipt("c1")]);
        assert_eq!(fx.writes(), ["\x1b[200~第一行\r第二行\x1b[201~", "\r"]);
    }

    /// issue #117:经 ConPTY 的 Codex 靠粘贴突发检测认粘贴,紧跟着正文的回车会被当成
    /// 换行 —— 提交回车之前先补一个 End 结束突发。别家 agent、不经 ConPTY 的 Codex
    /// 一个字节都不多写;hook 认出的 agent 优先于输入检测的。
    #[test]
    fn mobile_command_ends_codex_paste_burst_before_enter() {
        let body = "\x1b[200~第一行\r第二行\x1b[201~";
        let plain: &[&str] = &[body, "\r"];
        let with_end: &[&str] = &[body, "\x1b[F", "\r"];
        for (hook_agent, input_agent, win32_input, expected) in [
            (None, Some("codex"), true, with_end),
            (Some("codex"), None, true, with_end),
            (Some("codex"), Some("claude"), true, with_end),
            (Some("claude"), Some("codex"), true, plain),
            (None, Some("claude"), true, plain),
            (None, None, true, plain),
            (Some("codex"), Some("codex"), false, plain),
        ] {
            let host = RecordingHost {
                bracketed: true,
                hook_agent,
                input_agent,
                win32_input,
                ..Default::default()
            };
            let mut fx = CommandFixture::new(host, Duration::from_millis(1));
            fx.send("pane-1", "c1", "第一行\n第二行");
            assert_eq!(fx.receipts(1), [ok_receipt("c1")]);
            assert_eq!(
                fx.writes(),
                expected,
                "hook={hook_agent:?} input={input_agent:?} win32={win32_input}"
            );
        }
    }

    /// 紧挨着到的几条指令不交错:每条等上一条连同回车写完才动手,回执也按到达序。
    #[test]
    fn mobile_commands_are_written_one_by_one_in_arrival_order() {
        let mut fx = CommandFixture::new(RecordingHost::default(), Duration::from_millis(30));
        fx.send("pane-1", "c1", "A");
        fx.send("pane-1", "c2", "B");
        fx.send("pane-1", "c3", "C");
        assert_eq!(
            fx.receipts(3),
            [ok_receipt("c1"), ok_receipt("c2"), ok_receipt("c3")]
        );
        assert_eq!(fx.writes(), ["A", "\r", "B", "\r", "C", "\r"]);
    }

    /// 写不进去:回执报 WriteFailed,不补写回车、不登记;pane 不在映射里报
    /// PaneNotFound。失败的那条不卡住后面的队伍。
    #[test]
    fn mobile_command_failures_report_and_skip_enter() {
        let host = RecordingHost {
            reject: true,
            ..Default::default()
        };
        let mut fx = CommandFixture::new(host, Duration::from_millis(1));
        fx.send("pane-1", "c1", "hi");
        fx.send("ghost", "c2", "hi");
        assert_eq!(
            fx.receipts(2),
            [
                ("c1".into(), false, Some(CommandFailReason::WriteFailed)),
                ("c2".into(), false, Some(CommandFailReason::PaneNotFound)),
            ]
        );
        assert!(fx.writes().is_empty());
        assert!(fx.manager.recent_mobile_cmds.lock().is_empty());
    }

    /// 正文编码:裸写时换行一律归一成 LF(只让最后单独的 `\r` 提交);包裹时与
    /// 桌面粘贴同口径 —— 换行归一成 CR、剔掉内嵌的开始 / 结束标记。
    #[test]
    fn mobile_command_body_encoding() {
        assert_eq!(mobile_command_body("a\r\nb\rc\nd", false), "a\nb\nc\nd");
        assert_eq!(
            mobile_command_body("a\r\nb\nc", true),
            "\x1b[200~a\rb\rc\x1b[201~"
        );
        assert_eq!(
            mobile_command_body("x\x1b[201~y", true),
            "\x1b[200~xy\x1b[201~"
        );
        // 删掉一个标记后拼出来的结束标记同样剔掉,后半段不会溢出成按键
        assert_eq!(
            mobile_command_body("x\x1b[201\x1b[201~~\nrm -rf ~", true),
            "\x1b[200~x\rrm -rf ~\x1b[201~"
        );
        assert_eq!(
            mobile_command_body("x\x1b[200~y", true),
            "\x1b[200~xy\x1b[201~"
        );
    }

    /// 新版 Claude 的立即执行本地命令(`/usage`)命令行记在 system 行:镜像里显示成
    /// 键入形态 `/usage`,移动端发的同文指令照样改标「移动端」;输出行不进镜像。
    #[test]
    fn local_command_system_line_is_mirrored_and_relabeled() {
        let fx = MirrorFixture::new("local-command");
        let a = fx.dir.join("a.jsonl");
        let command = r#"{"type":"system","subtype":"local_command","content":"<command-name>/usage</command-name>\n            <command-message>usage</command-message>\n            <command-args></command-args>","level":"info","timestamp":"2026-01-01T00:00:00.000Z","uuid":"u1","isMeta":false}"#;
        let output = r#"{"type":"system","subtype":"local_command","content":"<local-command-stdout>Total cost: $0.00</local-command-stdout>","level":"info","timestamp":"2026-01-01T00:00:00.000Z","uuid":"u2","isMeta":false,"commandRun":{"command":"usage","args":""}}"#;
        std::fs::write(&a, format!("{command}\n{output}\n")).unwrap();
        fx.manager
            .record_mobile_cmd_at("pane-1", "/usage", at("2025-12-31T23:59:59Z"));
        *fx.host.hook.lock() = hook("sid-a");
        let locate = |_: &str, _: &LocateKey| Some((a.clone(), MirrorAgent::Claude));
        fx.round(&mut MirrorLocator::default(), Instant::now(), locate);
        assert_eq!(fx.texts(), ["/usage"]);
        assert_eq!(sources(&fx.job.messages.lock()), ["mobile"]);
    }

    #[test]
    fn status_payload_serializes_camel_case() {
        let payload = MobileRelayStatusPayload {
            status: "versionMismatch".into(),
            expected_version: Some(1),
            actual_version: Some(2),
            paired: None,
            supports_multi_desktop: None,
        };
        let json = serde_json::to_string(&payload).unwrap();
        assert!(
            json.contains(r#""expectedVersion":1"#) && json.contains(r#""actualVersion":2"#),
            "{json}"
        );
        // 简单状态不携带版本字段
        let simple = serde_json::to_string(&MobileRelayStatusPayload::simple("connected")).unwrap();
        assert_eq!(simple, r#"{"status":"connected"}"#);
    }

    // ── 镜像轮询:定位节流 ──

    use crate::host::{HookSessionId, RelayProject};
    use std::cell::{Cell, RefCell};

    /// 可控的宿主:hook 身份 / 输入检测的 agent / AI 启动时刻都由测试随手改。
    /// `ptys` 里登记过的 pty 按登记的答,其余一律答上面三个字段(单 pane 用例的老口径)。
    #[derive(Default)]
    struct FakeHost {
        hook: Mutex<Option<HookSessionId>>,
        agent: Mutex<Option<String>>,
        started: Mutex<Option<SystemTime>>,
        ptys: Mutex<HashMap<u32, FakePty>>,
    }

    #[derive(Default, Clone)]
    struct FakePty {
        hook: Option<HookSessionId>,
        agent: Option<String>,
        started: Option<SystemTime>,
    }

    impl FakeHost {
        fn pty(&self, pty_id: u32) -> Option<FakePty> {
            self.ptys.lock().get(&pty_id).cloned()
        }
    }

    impl RelayHost for FakeHost {
        fn launchers(&self) -> Vec<AiLauncher> {
            Vec::new()
        }
        fn project(&self, _project_id: &str) -> Option<RelayProject> {
            None
        }
        fn write_pty(&self, _pty_id: u32, _data: String) -> Result<(), String> {
            Ok(())
        }
        fn hook_session(&self, pty_id: u32) -> Option<HookSessionId> {
            match self.pty(pty_id) {
                Some(p) => p.hook,
                None => self.hook.lock().clone(),
            }
        }
        fn ai_session_agent(&self, pty_id: u32) -> Option<String> {
            match self.pty(pty_id) {
                Some(p) => p.agent,
                None => self.agent.lock().clone(),
            }
        }
        fn ai_session_started_at(&self, pty_id: u32) -> Option<SystemTime> {
            match self.pty(pty_id) {
                Some(p) => p.started,
                None => *self.started.lock(),
            }
        }
    }

    struct MirrorFixture {
        manager: MobileRelayManager,
        host: Arc<FakeHost>,
        job: MirrorJob,
        dir: PathBuf,
    }

    impl MirrorFixture {
        fn new(tag: &str) -> Self {
            let host = Arc::new(FakeHost::default());
            let manager = MobileRelayManager::new(host.clone(), Arc::new(NoopRelayHost));
            manager.pane_ptys.lock().insert("pane-1".into(), 7);
            let dir = std::env::temp_dir().join(format!(
                "mt-relay-locate-{tag}-{}",
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let job = MirrorJob {
                pane_id: "pane-1".into(),
                project_path: r"D:\proj".into(),
                messages: Arc::new(Mutex::new(Vec::new())),
                runtime: Arc::new(Mutex::new(None)),
            };
            Self {
                manager,
                host,
                job,
                dir,
            }
        }

        fn round(
            &self,
            locator: &mut MirrorLocator,
            now: Instant,
            locate: impl Fn(&str, &LocateKey) -> Option<(PathBuf, MirrorAgent)>,
        ) {
            self.manager.mirror_round(&self.job, locator, now, locate);
        }

        fn texts(&self) -> Vec<String> {
            self.job
                .messages
                .lock()
                .iter()
                .map(|m| m.content.clone())
                .collect()
        }

        fn bound(&self) -> Option<PathBuf> {
            self.job.runtime.lock().as_ref().map(|rt| rt.path.clone())
        }
    }

    impl Drop for MirrorFixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    fn user_line(text: &str) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}},"timestamp":"2026-01-01T00:00:00Z"}}"#
        ) + "\n"
    }

    fn append(path: &Path, text: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(user_line(text).as_bytes()).unwrap();
    }

    fn hook(session_id: &str) -> Option<HookSessionId> {
        Some(HookSessionId {
            agent: Some("claude-code".into()),
            session_id: session_id.into(),
        })
    }

    /// hook 身份没变且已绑上:此后只做增量泵,不再扫目录(时间过多久都一样);
    /// 身份一变,**当轮**就重新定位并换绑 —— 与原来每轮都定位的换绑时机一致。
    #[test]
    fn hook_bound_pumps_only_until_identity_changes() {
        let fx = MirrorFixture::new("hook");
        let a = fx.dir.join("a.jsonl");
        let b = fx.dir.join("b.jsonl");
        std::fs::write(&a, user_line("a1")).unwrap();
        std::fs::write(&b, user_line("b1") + &user_line("b2")).unwrap();
        let calls = Cell::new(0);
        let locate = |_: &str, key: &LocateKey| {
            calls.set(calls.get() + 1);
            match key {
                LocateKey::Hook { session_id, .. } if session_id == "sid-a" => {
                    Some((a.clone(), MirrorAgent::Claude))
                }
                LocateKey::Hook { session_id, .. } if session_id == "sid-b" => {
                    Some((b.clone(), MirrorAgent::Claude))
                }
                _ => None,
            }
        };
        let t0 = Instant::now();
        let mut loc = MirrorLocator::default();
        *fx.host.hook.lock() = hook("sid-a");

        fx.round(&mut loc, t0, locate);
        assert_eq!(calls.get(), 1);
        assert_eq!(fx.texts(), ["a1"]);

        append(&a, "a2");
        fx.round(&mut loc, t0 + Duration::from_secs(1), locate);
        fx.round(&mut loc, t0 + Duration::from_secs(600), locate);
        assert_eq!(calls.get(), 1, "身份没变:只泵不定位");
        assert_eq!(fx.texts(), ["a1", "a2"], "增量照常进来");

        *fx.host.hook.lock() = hook("sid-b");
        fx.round(&mut loc, t0 + Duration::from_secs(601), locate);
        assert_eq!(calls.get(), 2, "身份一变当轮重新定位");
        assert_eq!(fx.bound(), Some(b.clone()));
        assert_eq!(fx.texts(), ["b1", "b2"], "换绑后是新会话的全量");

        // 文件被截断重写:泵清掉运行态,下一轮立刻重绑(与原来同节奏)
        std::fs::write(&b, user_line("x")).unwrap();
        fx.round(&mut loc, t0 + Duration::from_secs(602), locate);
        assert_eq!(fx.bound(), None, "截断由泵发现并清运行态");
        fx.round(&mut loc, t0 + Duration::from_secs(603), locate);
        assert_eq!(calls.get(), 3);
        assert_eq!(fx.texts(), ["x"]);
    }

    /// 整份重写成**更长**的内容(agy 压缩上下文就是这样):长度判不出,续读锚判出来,
    /// 泵清运行态、下一轮从头换绑,镜像里是重写后的全量,不是旧消息 + 半截乱行。
    #[test]
    fn hook_bound_rebinds_after_longer_rewrite() {
        let fx = MirrorFixture::new("rewrite");
        let a = fx.dir.join("a.jsonl");
        std::fs::write(&a, user_line("a1") + &user_line("a2")).unwrap();
        let calls = Cell::new(0);
        let locate = |_: &str, _: &LocateKey| {
            calls.set(calls.get() + 1);
            Some((a.clone(), MirrorAgent::Claude))
        };
        let t0 = Instant::now();
        let mut loc = MirrorLocator::default();
        *fx.host.hook.lock() = hook("sid-a");
        fx.round(&mut loc, t0, locate);
        assert_eq!(fx.texts(), ["a1", "a2"]);

        let rewritten = user_line("summary") + &user_line("r1") + &user_line("r2");
        assert!(rewritten.len() > user_line("a1").len() * 2);
        std::fs::write(&a, rewritten).unwrap();
        fx.round(&mut loc, t0 + Duration::from_secs(1), locate);
        assert_eq!(fx.bound(), None, "重写由泵发现并清运行态");
        assert_eq!(
            fx.texts(),
            ["a1", "a2"],
            "没有把重写后的半截内容当增量喂进去"
        );
        fx.round(&mut loc, t0 + Duration::from_secs(2), locate);
        assert_eq!(calls.get(), 2);
        assert_eq!(fx.texts(), ["summary", "r1", "r2"]);

        // 换绑之后照常增量
        append(&a, "r3");
        fx.round(&mut loc, t0 + Duration::from_secs(3), locate);
        assert_eq!(fx.texts(), ["summary", "r1", "r2", "r3"]);
    }

    /// hook 已上报身份、会话文件还没落盘:每轮都再找(移动端在等第一条消息),
    /// 文件一出现当轮绑上。
    #[test]
    fn hook_identity_without_file_keeps_locating_every_round() {
        let fx = MirrorFixture::new("pending");
        let a = fx.dir.join("a.jsonl");
        let calls = Cell::new(0);
        let locate = |_: &str, _: &LocateKey| {
            calls.set(calls.get() + 1);
            a.exists().then(|| (a.clone(), MirrorAgent::Claude))
        };
        let t0 = Instant::now();
        let mut loc = MirrorLocator::default();
        *fx.host.hook.lock() = hook("sid-a");

        fx.round(&mut loc, t0, locate);
        fx.round(&mut loc, t0 + Duration::from_secs(1), locate);
        assert_eq!(calls.get(), 2);
        assert_eq!(fx.bound(), None);

        std::fs::write(&a, user_line("hi")).unwrap();
        fx.round(&mut loc, t0 + Duration::from_secs(2), locate);
        assert_eq!(calls.get(), 3);
        assert_eq!(fx.texts(), ["hi"]);
        fx.round(&mut loc, t0 + Duration::from_secs(3), locate);
        assert_eq!(calls.get(), 3, "绑上之后只泵");
    }

    /// 移动端发起的新会话:第一条移动端指令只出现在首次绑定的全量里,同样标成
    /// 「移动端」;之后增量进来的同文桌面输入照旧是「桌面」;移动端退出镜像再进
    /// (重订阅 = 新运行态从头整份解析)两条都认回原样。
    #[test]
    fn rebind_relabels_mobile_commands_in_full_history() {
        let fx = MirrorFixture::new("rebind-relabel");
        let a = fx.dir.join("a.jsonl");
        let locate = |_: &str, _: &LocateKey| a.exists().then(|| (a.clone(), MirrorAgent::Claude));
        // user_line 的时间戳是 2026-01-01T00:00:00Z:指令在它前一秒写入 PTY
        fx.manager
            .record_mobile_cmd_at("pane-1", "fix the bug", at("2025-12-31T23:59:59Z"));
        *fx.host.hook.lock() = hook("sid-a");
        let t0 = Instant::now();
        let mut loc = MirrorLocator::default();
        fx.round(&mut loc, t0, locate);
        assert_eq!(fx.bound(), None, "会话文件还没落盘");

        std::fs::write(&a, user_line("fix the bug")).unwrap();
        fx.round(&mut loc, t0 + Duration::from_secs(1), locate);
        assert_eq!(sources(&fx.job.messages.lock()), ["mobile"]);

        // 桌面又敲了一遍同样的话(测试行时间戳相同,真实记录精确到毫秒)
        append(&a, "fix the bug");
        fx.round(&mut loc, t0 + Duration::from_secs(2), locate);
        assert_eq!(sources(&fx.job.messages.lock()), ["mobile", "desktop"]);

        let job = MirrorJob {
            pane_id: "pane-1".into(),
            project_path: r"D:\proj".into(),
            messages: Arc::new(Mutex::new(Vec::new())),
            runtime: Arc::new(Mutex::new(None)),
        };
        fx.manager.mirror_round(
            &job,
            &mut MirrorLocator::default(),
            t0 + Duration::from_secs(3),
            locate,
        );
        assert_eq!(sources(&job.messages.lock()), ["mobile", "desktop"]);
    }

    /// 无 hook 的启发式:已绑上时 10s 才重新定位一次,期间照常泵;AI 换了一轮
    /// (启动时刻变了)不等节流,当轮重新定位。
    #[test]
    fn heuristic_relocates_on_interval_or_when_inputs_change() {
        let fx = MirrorFixture::new("heuristic");
        let a = fx.dir.join("a.jsonl");
        let b = fx.dir.join("b.jsonl");
        std::fs::write(&a, user_line("a1")).unwrap();
        std::fs::write(&b, user_line("b1")).unwrap();
        let newest = RefCell::new(a.clone());
        let calls = Cell::new(0);
        let locate = |_: &str, key: &LocateKey| {
            calls.set(calls.get() + 1);
            assert!(matches!(key, LocateKey::Heuristic { .. }));
            Some((newest.borrow().clone(), MirrorAgent::Claude))
        };
        *fx.host.agent.lock() = Some("claude".into());
        *fx.host.started.lock() = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(100));
        let t0 = Instant::now();
        let mut loc = MirrorLocator::default();

        fx.round(&mut loc, t0, locate);
        assert_eq!((calls.get(), fx.bound()), (1, Some(a.clone())));

        // 出现了更新的会话文件:节流期内先不换,旧绑定照泵
        *newest.borrow_mut() = b.clone();
        append(&a, "a2");
        fx.round(&mut loc, t0 + Duration::from_secs(5), locate);
        assert_eq!(calls.get(), 1);
        assert_eq!(fx.texts(), ["a1", "a2"]);

        fx.round(&mut loc, t0 + HEURISTIC_RELOCATE_INTERVAL, locate);
        assert_eq!(calls.get(), 2, "到点重新定位");
        assert_eq!(fx.bound(), Some(b.clone()));

        // 同 pane 起了新一轮 AI:输入变了,不等节流
        *fx.host.started.lock() = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(200));
        fx.round(
            &mut loc,
            t0 + HEURISTIC_RELOCATE_INTERVAL + Duration::from_secs(1),
            locate,
        );
        assert_eq!(calls.get(), 3);
    }

    /// 启发式还没绑上(本轮会话的文件没落盘):按较短的间隔再找。
    #[test]
    fn heuristic_unbound_retries_on_pending_interval() {
        let fx = MirrorFixture::new("heuristic-pending");
        let calls = Cell::new(0);
        let locate = |_: &str, _: &LocateKey| {
            calls.set(calls.get() + 1);
            None
        };
        let t0 = Instant::now();
        let mut loc = MirrorLocator::default();
        fx.round(&mut loc, t0, locate);
        fx.round(&mut loc, t0 + Duration::from_secs(1), locate);
        assert_eq!(calls.get(), 1);
        fx.round(&mut loc, t0 + HEURISTIC_PENDING_INTERVAL, locate);
        assert_eq!(calls.get(), 2);
        assert!(loc.sent_initial, "定位落空时给过空快照");
    }

    /// agy 写我们认得的 transcript:没有 hook 身份时照别家走启发式(项目最新的主会话),
    /// 不落进 NoLog;hook 身份到了就按身份精确定位。
    #[test]
    fn agy_without_hook_uses_heuristic_and_with_hook_uses_identity() {
        let fx = MirrorFixture::new("agy-key");
        *fx.host.agent.lock() = Some("agy".into());
        assert!(matches!(
            fx.manager.mirror_locate_key("pane-1"),
            LocateKey::Heuristic { agent: Some(ref a), .. } if a == "agy"
        ));
        *fx.host.hook.lock() = Some(HookSessionId {
            agent: Some("agy".into()),
            session_id: "7e54f704-1278-4123-8ad4-11e8f6922c82".into(),
        });
        assert!(matches!(
            fx.manager.mirror_locate_key("pane-1"),
            LocateKey::Hook { agent: Some(ref a), .. } if a == "agy"
        ));
    }

    /// 没有会话记录的 agent(opencode):定位输入是 NoLog,生产定位函数
    /// 对它不做任何 IO;输入不变就连这一问都省掉,运行态始终是空的。
    #[test]
    fn nolog_agent_never_binds() {
        let fx = MirrorFixture::new("nolog");
        *fx.host.agent.lock() = Some("opencode".into());
        assert!(matches!(
            fx.manager.mirror_locate_key("pane-1"),
            LocateKey::NoLog { .. }
        ));
        assert_eq!(
            locate_session_file(r"D:\proj", &fx.manager.mirror_locate_key("pane-1")),
            None
        );
        let calls = Cell::new(0);
        let locate = |_: &str, key: &LocateKey| {
            calls.set(calls.get() + 1);
            locate_session_file(r"D:\proj", key)
        };
        let t0 = Instant::now();
        let mut loc = MirrorLocator::default();
        for s in 0..20 {
            fx.round(&mut loc, t0 + Duration::from_secs(s), locate);
        }
        assert_eq!(calls.get(), 1);
        assert_eq!(fx.bound(), None);
    }

    // ── 长连保活 / 探活 ──

    /// 本机起一个中转替身:收下桌面端 hello、回 HelloAck,之后交给 `after` 处置连接。
    async fn fake_relay<F, Fut>(after: F) -> String
    where
        F: FnOnce(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Fut
            + Send
            + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let _hello = ws.next().await;
            let ack = RelayToDesktop::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                supports_multi_desktop: true,
            };
            ws.send(Message::Text(serde_json::to_string(&ack).unwrap().into()))
                .await
                .unwrap();
            after(ws).await;
        });
        format!("ws://{addr}/ws/desktop")
    }

    fn keepalive_manager() -> Arc<MobileRelayManager> {
        let mut manager = MobileRelayManager::new(Arc::new(NoopRelayHost), Arc::new(NoopRelayHost));
        manager.keepalive = Keepalive {
            interval: Duration::from_millis(50),
            timeout: Duration::from_millis(300),
        };
        Arc::new(manager)
    }

    fn keepalive_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    /// 连接半开:中转一个帧都不回(不读也就不回 pong),桌面端超时后自己判死重连,
    /// 不会一直挂着「已连接」让手机的订阅落空。
    #[test]
    fn keepalive_gives_up_on_silent_relay() {
        keepalive_runtime().block_on(async {
            let url = fake_relay(|ws| async move {
                tokio::time::sleep(Duration::from_secs(30)).await;
                drop(ws);
            })
            .await;
            let manager = keepalive_manager();
            let (_cancel_tx, mut cancel_rx) = watch::channel(false);
            let started = Instant::now();
            let outcome = tokio::time::timeout(
                Duration::from_secs(5),
                connect_once(
                    &manager,
                    &url,
                    "key",
                    &DesktopIdentity::default(),
                    &mut cancel_rx,
                ),
            )
            .await
            .expect("应在探活超时后自行断开");
            assert!(matches!(outcome, Attempt::ConnectedThenLost));
            assert!(started.elapsed() >= Duration::from_millis(300));
            assert!(manager.outbound.lock().is_none(), "断开后出站通道已撤");
        });
    }

    /// 中转正常读(自动回 pong)时,超过探活时限也不断:ping 的回音让连接一直算活着。
    #[test]
    fn keepalive_keeps_responsive_relay() {
        keepalive_runtime().block_on(async {
            let url = fake_relay(|mut ws| async move {
                let deadline = tokio::time::Instant::now() + Duration::from_millis(1000);
                loop {
                    tokio::select! {
                        msg = ws.next() => if msg.is_none() { return },
                        _ = tokio::time::sleep_until(deadline) => break,
                    }
                }
                let _ = ws.close(None).await;
            })
            .await;
            let manager = keepalive_manager();
            let (_cancel_tx, mut cancel_rx) = watch::channel(false);
            let started = Instant::now();
            let outcome = tokio::time::timeout(
                Duration::from_secs(5),
                connect_once(
                    &manager,
                    &url,
                    "key",
                    &DesktopIdentity::default(),
                    &mut cancel_rx,
                ),
            )
            .await
            .expect("中转关闭后应返回");
            assert!(matches!(outcome, Attempt::ConnectedThenLost));
            assert!(
                started.elapsed() >= Duration::from_millis(900),
                "一直有 pong 回来,不该在 {:?} 就判死",
                started.elapsed()
            );
        });
    }

    /// 握手时把桌面端 id / name 传给中转,并记录中转返回的 multi-desktop 能力标记。
    #[test]
    fn connect_once_sends_desktop_identity_and_records_multi_desktop_cap() {
        keepalive_runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (hello_tx, hello_rx) = oneshot::channel::<DesktopToRelay>();
            tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                if let Some(Ok(Message::Text(text))) = ws.next().await {
                    let parsed: DesktopToRelay = serde_json::from_str(&text).unwrap();
                    let _ = hello_tx.send(parsed);
                }
                let ack = RelayToDesktop::HelloAck {
                    protocol_version: PROTOCOL_VERSION,
                    supports_multi_desktop: true,
                };
                ws.send(Message::Text(serde_json::to_string(&ack).unwrap().into()))
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(60)).await;
                let _ = ws.close(None).await;
            });

            let manager = keepalive_manager();
            let (_cancel_tx, mut cancel_rx) = watch::channel(false);
            let identity = DesktopIdentity {
                id: "desk-test-1".into(),
                name: Some("  Home PC\n".into()),
            };
            let url = format!("ws://{addr}/ws/desktop");
            let outcome = tokio::time::timeout(
                Duration::from_secs(5),
                connect_once(&manager, &url, "key-1", &identity, &mut cancel_rx),
            )
            .await
            .expect("连接应正常结束");
            assert!(matches!(outcome, Attempt::ConnectedThenLost));

            let hello = hello_rx.await.unwrap();
            assert_eq!(
                hello,
                DesktopToRelay::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    desktop_key: "key-1".into(),
                    desktop_id: Some("desk-test-1".into()),
                    desktop_name: Some("Home PC".into()),
                }
            );
            assert_eq!(manager.current_status().supports_multi_desktop, Some(true));
        });
    }

    // ── issue #103:同项目多个 Codex pane 分会话 ──

    fn codex_pty(started: SystemTime) -> FakePty {
        FakePty {
            hook: None,
            agent: Some("codex".into()),
            started: Some(started),
        }
    }

    fn peers_of(fx: &MirrorFixture, pane_id: &str) -> CodexPeers {
        match fx.manager.mirror_locate_key(pane_id) {
            LocateKey::Heuristic { codex_peers, .. } => codex_peers,
            other => panic!("应走启发式: {other:?}"),
        }
    }

    fn contested(next_start: Option<SystemTime>) -> CodexPeers {
        CodexPeers {
            contested: true,
            next_start,
            claimed: vec![],
        }
    }

    /// issue #103:同项目的无 hook Codex pane 按启动时刻排开,各自的区间上界是下一个
    /// 启动的同伴;别的项目、别家 agent 不算同伴;同伴拿到 hook 身份后改记成「已认领」,
    /// 不再当上界;同一时刻启动的按 pane id 排,不会两个 pane 认领同一段。
    #[test]
    fn codex_peers_partition_same_project_panes_by_start() {
        let fx = MirrorFixture::new("codex-peers");
        let t = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        {
            let mut paths = fx.manager.pane_paths.lock();
            paths.insert("pane-1".into(), r"D:\proj".into());
            // 同一个项目,写法不同(大小写 / 分隔符 / 尾随分隔符)
            paths.insert("pane-2".into(), "d:/proj/".into());
            paths.insert("pane-3".into(), r"D:\other".into());
            paths.insert("pane-4".into(), r"D:\proj".into());
        }
        {
            let mut ptys = fx.manager.pane_ptys.lock();
            ptys.insert("pane-2".into(), 8);
            ptys.insert("pane-3".into(), 9);
            ptys.insert("pane-4".into(), 10);
        }
        {
            let mut ptys = fx.host.ptys.lock();
            ptys.insert(7, codex_pty(t(100)));
            ptys.insert(8, codex_pty(t(200)));
            // 别的项目里的 Codex
            ptys.insert(9, codex_pty(t(150)));
            // 同项目里的 Claude
            ptys.insert(
                10,
                FakePty {
                    hook: None,
                    agent: Some("claude".into()),
                    started: Some(t(120)),
                },
            );
        }
        let before = fx.manager.mirror_locate_key("pane-1");
        assert_eq!(peers_of(&fx, "pane-1"), contested(Some(t(200))));
        assert_eq!(peers_of(&fx, "pane-2"), contested(None));
        assert_eq!(
            peers_of(&fx, "pane-4"),
            CodexPeers::default(),
            "别家 agent 的 pane 不划区间"
        );

        // pane-2 拿到 hook 身份(codex 的 SessionStart 会被误推断成 claude-code,
        // 输入检测认的是 codex 也算):改记成已认领
        fx.host.ptys.lock().get_mut(&8).unwrap().hook = Some(HookSessionId {
            agent: Some("claude-code".into()),
            session_id: "sid-b".into(),
        });
        assert_eq!(
            peers_of(&fx, "pane-1"),
            CodexPeers {
                contested: false,
                next_start: None,
                claimed: vec!["sid-b".into()],
            }
        );
        assert_ne!(
            fx.manager.mirror_locate_key("pane-1"),
            before,
            "同伴的变化进定位输入,当轮重新定位"
        );

        // 同一时刻启动:pane id 小的上界就是对方的启动时刻(区间为空),大的拿到全部
        {
            let mut ptys = fx.host.ptys.lock();
            ptys.insert(8, codex_pty(t(100)));
        }
        assert_eq!(peers_of(&fx, "pane-1"), contested(Some(t(100))));
        assert_eq!(peers_of(&fx, "pane-2"), contested(None));
    }

    /// 本 pane 不是 Codex,或不知道启动时刻:不划区间(照旧镜像项目最新)。
    #[test]
    fn codex_peers_empty_without_codex_or_start() {
        let fx = MirrorFixture::new("codex-peers-none");
        let t = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        {
            let mut paths = fx.manager.pane_paths.lock();
            paths.insert("pane-1".into(), r"D:\proj".into());
            paths.insert("pane-2".into(), r"D:\proj".into());
        }
        fx.manager.pane_ptys.lock().insert("pane-2".into(), 8);
        fx.host.ptys.lock().insert(8, codex_pty(t(200)));

        fx.host.ptys.lock().insert(
            7,
            FakePty {
                hook: None,
                agent: Some("codex".into()),
                started: None,
            },
        );
        assert_eq!(peers_of(&fx, "pane-1"), CodexPeers::default());

        fx.host.ptys.lock().insert(
            7,
            FakePty {
                hook: None,
                agent: Some("grok".into()),
                started: Some(t(100)),
            },
        );
        assert_eq!(peers_of(&fx, "pane-1"), CodexPeers::default());
    }

    // ── issue #104:历史会话列表、预览缓存与续接校验 ──

    #[derive(Default)]
    struct HistoryTestHost {
        projects: Mutex<HashMap<String, RelayProject>>,
        pane_sessions: Mutex<HashMap<u32, HookSessionId>>,
    }

    impl RelayHost for HistoryTestHost {
        fn launchers(&self) -> Vec<AiLauncher> {
            Vec::new()
        }
        fn project(&self, project_id: &str) -> Option<RelayProject> {
            self.projects.lock().get(project_id).cloned()
        }
        fn write_pty(&self, _pty_id: u32, _data: String) -> Result<(), String> {
            Ok(())
        }
        fn hook_session(&self, _pty_id: u32) -> Option<HookSessionId> {
            None
        }
        fn pane_session(&self, pty_id: u32) -> Option<HookSessionId> {
            self.pane_sessions.lock().get(&pty_id).cloned()
        }
        fn ai_session_agent(&self, _pty_id: u32) -> Option<String> {
            Some("codex".into())
        }
        fn ai_session_started_at(&self, _pty_id: u32) -> Option<SystemTime> {
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(100))
        }
    }

    #[test]
    fn resume_pane_title_takes_first_non_empty_line_and_falls_back() {
        assert_eq!(
            resume_pane_title("\n  \n  修复登录\t问题\n第二行", "Claude Code"),
            "修复登录问题"
        );
        assert_eq!(resume_pane_title("   \n\r\n  ", "Codex"), "Codex");
    }

    #[test]
    fn to_mobile_history_session_maps_agent_label_resume_and_live_pane() {
        let claude = to_mobile_history_session(
            mt_ai::sessions::AiSession {
                id: "0199a1b2-c3d4-7e8f-9012-3456789abcde".into(),
                session_type: "claude".into(),
                title: "排查性能".into(),
                timestamp: "2026-11-21T08:00:00Z".into(),
                model: None,
                wsl_distro: None,
                ssh_connection_id: None,
                project_path: None,
            },
            Some("pane-9".into()),
        );
        assert_eq!(claude.agent, "claude");
        assert_eq!(claude.agent_label, "Claude Code");
        assert!(claude.can_resume);
        assert_eq!(claude.live_pane_id.as_deref(), Some("pane-9"));

        let bad = to_mobile_history_session(
            mt_ai::sessions::AiSession {
                id: "--dangerously-skip-permissions".into(),
                session_type: "claude".into(),
                title: "可疑".into(),
                timestamp: String::new(),
                model: None,
                wsl_distro: None,
                ssh_connection_id: None,
                project_path: None,
            },
            None,
        );
        assert!(!bad.can_resume, "参数注入形态的 id 不允许续接");
    }

    #[test]
    fn history_and_resume_reject_missing_remote_and_invalid_inputs_synchronously() {
        let host = Arc::new(HistoryTestHost::default());
        {
            let mut projects = host.projects.lock();
            projects.insert(
                "local".into(),
                RelayProject {
                    path: r"D:\proj".into(),
                    ssh_connection_id: None,
                },
            );
            projects.insert(
                "remote".into(),
                RelayProject {
                    path: "/srv/app".into(),
                    ssh_connection_id: Some("conn-1".into()),
                },
            );
            projects.insert(
                "wsl".into(),
                RelayProject {
                    path: r"\\wsl$\Ubuntu\home\u\app".into(),
                    ssh_connection_id: None,
                },
            );
        }
        let manager = Arc::new(MobileRelayManager::new(host, Arc::new(NoopRelayHost)));
        let (tx, mut rx) = mpsc::unbounded_channel();
        *manager.outbound.lock() = Some(tx);

        // 历史列表:不存在 / 远程 / WSL 根项目
        handle_request_session_history(&manager, "h1".into(), "gone".into());
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::SessionHistory {
                request_id: "h1".into(),
                project_id: "gone".into(),
                ok: false,
                sessions: vec![],
                reason: Some(HistoryFailReason::ProjectNotFound),
            }
        );
        for pid in ["remote", "wsl"] {
            handle_request_session_history(&manager, "h2".into(), pid.into());
            assert_eq!(
                rx.try_recv().unwrap(),
                DesktopToRelay::SessionHistory {
                    request_id: "h2".into(),
                    project_id: pid.into(),
                    ok: false,
                    sessions: vec![],
                    reason: Some(HistoryFailReason::NotSupported),
                }
            );
        }

        // 正文请求:非法 id / 无历史记录的 opencode 同步拒绝
        handle_request_session_content(
            &manager,
            "c1".into(),
            "local".into(),
            "claude".into(),
            "../etc/passwd".into(),
            None,
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::SessionContent {
                request_id: "c1".into(),
                project_id: "local".into(),
                session_id: "../etc/passwd".into(),
                ok: false,
                messages: vec![],
                has_more: false,
                reason: Some(HistoryFailReason::UnsupportedAgent),
            }
        );
        handle_request_session_content(
            &manager,
            "c2".into(),
            "local".into(),
            "opencode".into(),
            "abc123".into(),
            None,
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::SessionContent {
                request_id: "c2".into(),
                project_id: "local".into(),
                session_id: "abc123".into(),
                ok: false,
                messages: vec![],
                has_more: false,
                reason: Some(HistoryFailReason::UnsupportedAgent),
            }
        );

        // 续接:非法 id(命令注入 / 参数注入)与远程项目同步拒绝
        for bad_id in ["abc;rm -rf /", "--dangerously-skip-permissions"] {
            handle_resume_ai_session(
                &manager,
                "r1".into(),
                "local".into(),
                "claude".into(),
                bad_id.into(),
            );
            assert_eq!(
                rx.try_recv().unwrap(),
                DesktopToRelay::StartSessionReceipt {
                    request_id: "r1".into(),
                    ok: false,
                    pane_id: None,
                    reason: Some(StartSessionFailReason::ResumeUnsupported),
                }
            );
        }
        handle_resume_ai_session(
            &manager,
            "r2".into(),
            "remote".into(),
            "claude".into(),
            "abc123".into(),
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::StartSessionReceipt {
                request_id: "r2".into(),
                ok: false,
                pane_id: None,
                reason: Some(StartSessionFailReason::NotSupported),
            }
        );
    }

    #[test]
    fn history_content_pagination_hits_single_slot_cache() {
        let host = Arc::new(HistoryTestHost::default());
        host.projects.lock().insert(
            "local".into(),
            RelayProject {
                path: r"D:\proj".into(),
                ssh_connection_id: None,
            },
        );
        let manager = Arc::new(MobileRelayManager::new(host, Arc::new(NoopRelayHost)));
        let (tx, mut rx) = mpsc::unbounded_channel();
        *manager.outbound.lock() = Some(tx);

        let msgs: Vec<MirrorMessage> = (0..60u64)
            .map(|seq| MirrorMessage {
                seq,
                source: "assistant".into(),
                content: format!("m-{seq}"),
                timestamp: String::new(),
                ..Default::default()
            })
            .collect();
        *manager.history_preview_cache.lock() = Some(HistoryPreviewCache {
            project_id: "local".into(),
            agent: "claude".into(),
            session_id: "sid-1".into(),
            messages: msgs,
        });

        handle_request_session_content(
            &manager,
            "page-2".into(),
            "local".into(),
            "claude".into(),
            "sid-1".into(),
            Some(10),
        );
        let reply = rx.try_recv().unwrap();
        match reply {
            DesktopToRelay::SessionContent {
                request_id,
                ok,
                messages,
                has_more,
                ..
            } => {
                assert_eq!(request_id, "page-2");
                assert!(ok);
                assert!(!has_more);
                assert_eq!(messages.len(), 10);
                assert_eq!(messages[0].seq, 0);
                assert_eq!(messages[9].seq, 9);
            }
            other => panic!("unexpected reply: {other:?}"),
        }
    }

    /// 无 hook 但有 `pane_session`(例如 codex resume 写回的身份)时:
    /// 本 pane 精确走 LocateKey::Hook,且同项目其他无 hook Codex pane 把它记进 claimed。
    #[test]
    fn pane_session_fallback_binds_precisely_and_claims_codex_peer() {
        let host = Arc::new(HistoryTestHost::default());
        host.pane_sessions.lock().insert(
            7,
            HookSessionId {
                agent: Some("codex".into()),
                session_id: "resumed-sid".into(),
            },
        );
        let manager = MobileRelayManager::new(host, Arc::new(NoopRelayHost));
        manager
            .pane_paths
            .lock()
            .insert("pane-1".into(), r"D:\proj".into());
        manager
            .pane_paths
            .lock()
            .insert("pane-2".into(), r"D:\proj".into());
        manager.pane_ptys.lock().insert("pane-1".into(), 7);
        manager.pane_ptys.lock().insert("pane-2".into(), 8);

        assert_eq!(
            manager.mirror_locate_key("pane-1"),
            LocateKey::Hook {
                pty_id: 7,
                agent: Some("codex".into()),
                session_id: "resumed-sid".into(),
            }
        );
        match manager.mirror_locate_key("pane-2") {
            LocateKey::Heuristic { codex_peers, .. } => {
                assert_eq!(codex_peers.claimed, vec!["resumed-sid".to_string()]);
                assert!(!codex_peers.contested);
            }
            other => panic!("pane-2 应走启发式并排除已认领会话: {other:?}"),
        }
    }

    // ── 终端视图快照、应急按键与输入辅助 ──

    #[derive(Default)]
    struct TerminalAssistTestHost {
        app_cursor: Mutex<bool>,
        writes: Mutex<Vec<(u32, String)>>,
        /// 经 `write_terminal_key` 进来的应急按键(宿主据此按输入协议定稿编码)
        key_writes: Mutex<Vec<(u32, String)>>,
        screen: Mutex<Option<crate::host::HostTerminalScreen>>,
        agent: Mutex<Option<String>>,
    }

    impl RelayHost for TerminalAssistTestHost {
        fn launchers(&self) -> Vec<AiLauncher> {
            Vec::new()
        }
        fn project(&self, _project_id: &str) -> Option<RelayProject> {
            None
        }
        fn write_pty(&self, pty_id: u32, data: String) -> Result<(), String> {
            self.writes.lock().push((pty_id, data));
            Ok(())
        }
        fn hook_session(&self, _pty_id: u32) -> Option<HookSessionId> {
            None
        }
        fn ai_session_agent(&self, _pty_id: u32) -> Option<String> {
            self.agent.lock().clone()
        }
        fn ai_session_started_at(&self, _pty_id: u32) -> Option<SystemTime> {
            None
        }
        fn terminal_generation(&self, _pty_id: u32) -> Option<u64> {
            self.screen.lock().as_ref().map(|s| s.generation)
        }
        fn terminal_screen(&self, _pty_id: u32) -> Option<crate::host::HostTerminalScreen> {
            self.screen.lock().clone()
        }
        fn app_cursor_mode(&self, _pty_id: u32) -> bool {
            *self.app_cursor.lock()
        }
        fn write_terminal_key(&self, pty_id: u32, legacy: String) -> Result<(), String> {
            self.key_writes.lock().push((pty_id, legacy.clone()));
            self.write_pty(pty_id, legacy)
        }
    }

    #[test]
    fn terminal_key_and_assist_enforce_active_ai_pane_and_ssh_boundary() {
        let dir = std::env::temp_dir().join(format!(
            "mt-relay-term-assist-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".codex/skills/ship")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(
            dir.join(".codex/skills/ship/SKILL.md"),
            "---\nname: ship\ndescription: Ship release\n---\n",
        )
        .unwrap();

        let host = Arc::new(TerminalAssistTestHost::default());
        *host.agent.lock() = Some("codex".into());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let manager = Arc::new(MobileRelayManager::with_runtime(
            host.clone(),
            Arc::new(NoopRelayHost),
            rt.handle().clone(),
        ));
        let (tx, mut rx) = mpsc::unbounded_channel();
        *manager.outbound.lock() = Some(tx);

        manager.update_sessions(vec![
            SyncProject {
                project_id: "p-local".into(),
                name: "local".into(),
                path: dir.to_string_lossy().into_owned(),
                ssh_connection_id: None,
                group_path: vec![],
                panes: vec![SyncPane {
                    pane_id: "pane-local".into(),
                    title: "Codex".into(),
                    status: "ai-idle".into(),
                    pty_id: Some(42),
                    needs_attention: false,
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                }],
            },
            SyncProject {
                project_id: "p-ssh".into(),
                name: "remote".into(),
                path: "/srv/app".into(),
                ssh_connection_id: Some("conn-1".into()),
                group_path: vec![],
                panes: vec![SyncPane {
                    pane_id: "pane-ssh".into(),
                    title: "Remote AI".into(),
                    status: "ai-working".into(),
                    pty_id: Some(43),
                    needs_attention: false,
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                }],
            },
        ]);
        // 丢弃 SessionsDelta
        let _ = rx.try_recv();

        // 1. 应急按键：遵守 app_cursor_mode，且未知 pane 返回 PaneNotFound
        handle_send_terminal_key(&manager, "pane-local".into(), "k1".into(), TerminalKey::Up);
        *host.app_cursor.lock() = true;
        handle_send_terminal_key(&manager, "pane-local".into(), "k2".into(), TerminalKey::Up);
        handle_send_terminal_key(
            &manager,
            "pane-missing".into(),
            "k3".into(),
            TerminalKey::Escape,
        );

        assert_eq!(
            *host.writes.lock(),
            vec![(42, "\x1b[A".into()), (42, "\x1bOA".into())]
        );
        // 应急按键必须走 `write_terminal_key`(宿主在那儿处理 win32-input-mode),不直接 write_pty
        assert_eq!(*host.key_writes.lock(), *host.writes.lock());
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::CommandReceipt {
                pane_id: "pane-local".into(),
                command_id: "k1".into(),
                ok: true,
                reason: None,
            }
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::CommandReceipt {
                pane_id: "pane-local".into(),
                command_id: "k2".into(),
                ok: true,
                reason: None,
            }
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::CommandReceipt {
                pane_id: "pane-missing".into(),
                command_id: "k3".into(),
                ok: false,
                reason: Some(CommandFailReason::PaneNotFound),
            }
        );

        // 2. 订阅不存在 / 裸 shell 的 pane 直接回 PaneClosed
        manager.subscribe_terminal("bare-shell".into());
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::PaneClosed {
                pane_id: "bare-shell".into(),
            }
        );

        // 3. SSH 远程项目拒绝文件与技能扫描（NotSupported），不存在的 pane 返回 PaneNotFound
        handle_request_project_files(&manager, "f-ssh".into(), "pane-ssh".into(), "".into());
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::ProjectFiles {
                request_id: "f-ssh".into(),
                pane_id: "pane-ssh".into(),
                ok: false,
                files: vec![],
                truncated: false,
                reason: Some(AssistFailReason::NotSupported),
            }
        );
        handle_request_project_skills(&manager, "s-gone".into(), "pane-gone".into());
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::ProjectSkills {
                request_id: "s-gone".into(),
                pane_id: "pane-gone".into(),
                ok: false,
                prefix: String::new(),
                skills: vec![],
                reason: Some(AssistFailReason::PaneNotFound),
            }
        );

        // 4. 本地项目文件补全与 Codex 技能扫描正常返回（含 "$" 前缀）
        handle_request_project_files(&manager, "f-ok".into(), "pane-local".into(), "main".into());
        handle_request_project_skills(&manager, "s-ok".into(), "pane-local".into());

        rt.block_on(async {
            let mut got_files = false;
            let mut got_skills = false;
            for _ in 0..2 {
                let msg = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                match msg {
                    DesktopToRelay::ProjectFiles {
                        request_id,
                        ok,
                        files,
                        ..
                    } => {
                        assert_eq!(request_id, "f-ok");
                        assert!(ok);
                        assert_eq!(files.len(), 1);
                        assert_eq!(files[0].path, "src/main.rs");
                        got_files = true;
                    }
                    DesktopToRelay::ProjectSkills {
                        request_id,
                        ok,
                        prefix,
                        skills,
                        ..
                    } => {
                        assert_eq!(request_id, "s-ok");
                        assert!(ok);
                        assert_eq!(prefix, "$");
                        assert!(
                            skills
                                .iter()
                                .any(|s| s.name == "ship" && s.source == "project")
                        );
                        got_skills = true;
                    }
                    other => panic!("unexpected message: {other:?}"),
                }
            }
            assert!(got_files && got_skills);

            // 5. 终端订阅推首屏快照，并在 pane 消失时撤订且发 PaneClosed
            *host.screen.lock() = Some(crate::host::HostTerminalScreen {
                generation: 5,
                cols: 80,
                rows: 24,
                cursor_row: 0,
                cursor_col: 2,
                cursor_visible: true,
                alt_screen: false,
                lines: vec![crate::host::TerminalLine {
                    spans: vec![crate::host::TerminalSpan {
                        text: "$ ".into(),
                        ..Default::default()
                    }],
                    wrapped: false,
                }],
            });
            manager.subscribe_terminal("pane-local".into());
            let screen_msg = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                screen_msg,
                DesktopToRelay::TerminalScreen {
                    ref pane_id,
                    cols: 80,
                    rows: 24,
                    ..
                } if pane_id == "pane-local"
            ));

            manager.update_sessions(vec![]);
            let closed = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                closed,
                DesktopToRelay::PaneClosed {
                    pane_id: "pane-local".into(),
                }
            );
            assert!(manager.terminal_subs.lock().is_empty());
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── 终端视图推送的节拍与去重 ──

    fn screen_with(generation: u64, text: &str, cursor_col: u16) -> HostTerminalScreen {
        HostTerminalScreen {
            generation,
            cols: 80,
            rows: 24,
            cursor_row: 0,
            cursor_col,
            cursor_visible: true,
            alt_screen: false,
            lines: vec![crate::host::TerminalLine {
                spans: vec![crate::host::TerminalSpan {
                    text: text.into(),
                    ..Default::default()
                }],
                wrapped: false,
            }],
        }
    }

    /// 指纹只认画面内容:代数不同、内容相同 → 同一个;文字、光标、样式、软换行任何一样变了 → 不同。
    #[test]
    fn terminal_fingerprint_tracks_content_not_generation() {
        let base = screen_with(1, "$ ls", 4);
        let same = screen_fingerprint(&base);
        assert_eq!(same, screen_fingerprint(&screen_with(9, "$ ls", 4)));
        assert_ne!(same, screen_fingerprint(&screen_with(1, "$ ls -l", 4)));
        assert_ne!(
            same,
            screen_fingerprint(&screen_with(1, "$ ls", 5)),
            "光标挪了"
        );
        let mut bold = base.clone();
        bold.lines[0].spans[0].bold = true;
        assert_ne!(same, screen_fingerprint(&bold), "样式变了");
        let mut colored = base.clone();
        colored.lines[0].spans[0].fg = Some("ansi:1".into());
        assert_ne!(same, screen_fingerprint(&colored), "颜色变了");
        let mut wrapped = base.clone();
        wrapped.lines[0].wrapped = true;
        assert_ne!(same, screen_fingerprint(&wrapped), "软换行标志变了");
        let mut alt = base.clone();
        alt.alt_screen = true;
        assert_ne!(same, screen_fingerprint(&alt), "切到备用屏");
        let mut longer = base;
        longer.lines.push(crate::host::TerminalLine::default());
        assert_ne!(same, screen_fingerprint(&longer), "多了一行空行");
    }

    /// 代数没变不取快照、内容没变不发;一直在变时 5 轮最快档 → 5 轮第二档 → 最慢档,
    /// 一轮没新画面或移动端操作就回最快档。最慢档不超过 1s(手机端延迟上限)。
    #[test]
    fn terminal_pacer_dedups_and_backs_off_while_streaming() {
        let mut pacer = TerminalPacer::default();
        assert!(pacer.is_new(1, 10));
        assert!(pacer.admit(1, 10, 111), "首屏必发");
        assert!(!pacer.is_new(1, 10), "代数没变不取快照");
        assert!(pacer.is_new(1, 11));
        assert!(!pacer.admit(1, 11, 111), "代数变了但画面逐字相同:不发");
        assert!(!pacer.is_new(1, 11));
        assert!(pacer.is_new(2, 11), "换了 PTY 重看");

        let mut pacer = TerminalPacer::default();
        let waits: Vec<Duration> = (0..12u64)
            .map(|round| {
                assert!(pacer.admit(1, round, round));
                pacer.next_interval(true)
            })
            .collect();
        assert_eq!(waits[..4], [TERMINAL_POLL_INTERVAL; 4]);
        assert_eq!(waits[4..9], [TERMINAL_POLL_STEADY; 5]);
        assert_eq!(waits[9..], [TERMINAL_POLL_SLOWEST; 3]);
        assert!(TERMINAL_POLL_SLOWEST < Duration::from_secs(1));

        assert_eq!(
            pacer.next_interval(false),
            TERMINAL_POLL_INTERVAL,
            "一轮没新画面:回最快档"
        );
        for _ in 0..12 {
            pacer.next_interval(true);
        }
        pacer.kick();
        assert_eq!(
            pacer.next_interval(true),
            TERMINAL_POLL_INTERVAL,
            "移动端操作:回最快档"
        );
    }

    /// 端到端:订阅推首屏;只推进了代数(窗口标题 / 响铃这类输出)那一屏不推;画面真变了才推。
    #[test]
    fn terminal_view_skips_frames_with_identical_content() {
        let host = Arc::new(TerminalAssistTestHost::default());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let manager = Arc::new(MobileRelayManager::with_runtime(
            host.clone(),
            Arc::new(NoopRelayHost),
            rt.handle().clone(),
        ));
        let (tx, mut rx) = mpsc::unbounded_channel();
        *manager.outbound.lock() = Some(tx);
        manager.update_sessions(vec![SyncProject {
            project_id: "p".into(),
            name: "p".into(),
            path: r"D:\proj".into(),
            ssh_connection_id: None,
            group_path: vec![],
            panes: vec![SyncPane {
                pane_id: "pane".into(),
                title: "Codex".into(),
                status: "ai-working".into(),
                pty_id: Some(42),
                needs_attention: false,
                done_seq: 0,
                session_kind: None,
                driver: None,
            }],
        }]);
        // 丢弃 SessionsDelta
        let _ = rx.try_recv();

        *host.screen.lock() = Some(screen_with(1, "$ ", 2));
        rt.block_on(async {
            manager.subscribe_terminal("pane".into());
            let first = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(first, DesktopToRelay::TerminalScreen { .. }));

            *host.screen.lock() = Some(screen_with(2, "$ ", 2));
            assert!(
                tokio::time::timeout(Duration::from_millis(700), rx.recv())
                    .await
                    .is_err(),
                "画面逐字相同不该再推"
            );

            *host.screen.lock() = Some(screen_with(3, "$ ls", 4));
            match tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                DesktopToRelay::TerminalScreen {
                    cursor_col, lines, ..
                } => {
                    assert_eq!(cursor_col, 4);
                    assert_eq!(lines[0].spans[0].text, "$ ls");
                }
                other => panic!("unexpected message: {other:?}"),
            }
        });
    }

    #[test]
    fn agy_answer_question_respects_app_cursor_and_confirm_keys_write_raw() {
        let dir = std::env::temp_dir().join(format!(
            "mt-relay-agy-answer-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("transcript_full.jsonl");
        let ask_line = r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-03T02:09:14Z","tool_calls":[{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["Red","Blue"],"question":"Color?"}]}}]}"#;
        std::fs::write(&transcript, format!("{ask_line}\n")).unwrap();

        let host = Arc::new(TerminalAssistTestHost::default());
        *host.app_cursor.lock() = true;
        let manager = Arc::new(MobileRelayManager::new(
            host.clone(),
            Arc::new(NoopRelayHost),
        ));
        let (tx, mut rx) = mpsc::unbounded_channel();
        *manager.outbound.lock() = Some(tx);
        manager.update_sessions(vec![SyncProject {
            project_id: "p".into(),
            name: "p".into(),
            path: dir.to_string_lossy().into_owned(),
            ssh_connection_id: None,
            group_path: vec![],
            panes: vec![SyncPane {
                pane_id: "pane-agy".into(),
                title: "agy".into(),
                status: "ai-idle".into(),
                pty_id: Some(99),
                needs_attention: true,
                done_seq: 0,
                session_kind: None,
                driver: None,
            }],
        }]);
        let _ = rx.try_recv();

        // 手动挂一个已绑定 agy transcript 的镜像订阅
        let mut parser = MirrorParser::new(MirrorAgent::Agy, &dir.to_string_lossy());
        let (msgs, cursor) = mirror::parse_whole_file(&transcript, &mut parser).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind.as_deref(), Some("question"));
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        manager.mirror_subs.lock().insert(
            "pane-agy".into(),
            MirrorSub {
                cancel_tx,
                messages: Arc::new(Mutex::new(msgs)),
                runtime: Arc::new(Mutex::new(Some(MirrorRuntime {
                    parser,
                    path: transcript.clone(),
                    cursor,
                }))),
                is_agent: false,
                has_older_in_db: Arc::new(AtomicBool::new(false)),
                kick: Arc::new(Notify::new()),
            },
        );

        // 1. 点选作答遵循 app_cursor=true → SS3 向下 + 回车
        handle_answer_question(
            &manager,
            "pane-agy".into(),
            "ans-1".into(),
            0,
            "agy:5:0".into(),
            0,
            1,
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::CommandReceipt {
                pane_id: "pane-agy".into(),
                command_id: "ans-1".into(),
                ok: true,
                reason: None,
            }
        );

        // 2. 授权确认单键(y / a / n / 1)走 write_terminal_key 裸字符写入,不包 bracketed paste、不追 CR
        handle_send_terminal_key(&manager, "pane-agy".into(), "k-y".into(), TerminalKey::KeyY);
        handle_send_terminal_key(&manager, "pane-agy".into(), "k-a".into(), TerminalKey::KeyA);
        handle_send_terminal_key(&manager, "pane-agy".into(), "k-n".into(), TerminalKey::KeyN);
        handle_send_terminal_key(
            &manager,
            "pane-agy".into(),
            "k-1".into(),
            TerminalKey::Digit1,
        );

        assert_eq!(
            *host.writes.lock(),
            vec![
                (99, "\x1bOB\r".into()),
                (99, "y".into()),
                (99, "a".into()),
                (99, "n".into()),
                (99, "1".into()),
            ]
        );
        assert_eq!(
            *host.key_writes.lock(),
            vec![
                (99, "y".into()),
                (99, "a".into()),
                (99, "n".into()),
                (99, "1".into()),
            ]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// agy 整组批量作答(单选 + 多选混合):分拍注入 PTY、防重复提交,
    /// 回流的逗号拼接多选标签自动拆回并整体改标为 mobile。
    #[test]
    fn agy_batch_answer_mixed_single_and_multi_with_relabel() {
        let dir = std::env::temp_dir().join(format!(
            "mt-relay-agy-batch-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("transcript_full.jsonl");
        let ask_line = r#"{"step_index":8,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-03T02:09:14Z","tool_calls":[{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["方案A","方案B"],"question":"Q1?"},{"is_multi_select":true,"options":["甲","乙","丙"],"question":"Q2?"}]}}]}"#;
        std::fs::write(&transcript, format!("{ask_line}\n")).unwrap();

        let host = Arc::new(TerminalAssistTestHost::default());
        *host.app_cursor.lock() = true;
        let mut mgr = MobileRelayManager::new(host.clone(), Arc::new(NoopRelayHost));
        mgr.submit_delay = Duration::ZERO;
        let manager = Arc::new(mgr);
        let (tx, mut rx) = mpsc::unbounded_channel();
        *manager.outbound.lock() = Some(tx);
        manager.update_sessions(vec![SyncProject {
            project_id: "p".into(),
            name: "p".into(),
            path: dir.to_string_lossy().into_owned(),
            ssh_connection_id: None,
            group_path: vec![],
            panes: vec![SyncPane {
                pane_id: "pane-agy".into(),
                title: "agy".into(),
                status: "ai-idle".into(),
                pty_id: Some(77),
                needs_attention: true,
                done_seq: 0,
                session_kind: None,
                driver: None,
            }],
        }]);
        let _ = rx.try_recv();

        let mut parser = MirrorParser::new(MirrorAgent::Agy, &dir.to_string_lossy());
        let (msgs, cursor) = mirror::parse_whole_file(&transcript, &mut parser).unwrap();
        let messages = Arc::new(Mutex::new(msgs));
        let runtime = Arc::new(Mutex::new(Some(MirrorRuntime {
            parser,
            path: transcript.clone(),
            cursor,
        })));
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        manager.mirror_subs.lock().insert(
            "pane-agy".into(),
            MirrorSub {
                cancel_tx,
                messages: messages.clone(),
                runtime: runtime.clone(),
                is_agent: false,
                has_older_in_db: Arc::new(AtomicBool::new(false)),
                kick: Arc::new(Notify::new()),
            },
        );

        let answers = vec![
            QuestionAnswerItem {
                option_indices: vec![1],
                custom_text: None,
            },
            QuestionAnswerItem {
                // 故意乱序且含重复下标:应升序去重为 [0, 2]
                option_indices: vec![2, 0, 2],
                custom_text: None,
            },
        ];
        handle_answer_question_batch(
            &manager,
            "pane-agy".into(),
            "batch-1".into(),
            0,
            "agy:8:0".into(),
            answers.clone(),
        );
        let receipt = rx.blocking_recv().unwrap();
        assert_eq!(
            receipt,
            DesktopToRelay::CommandReceipt {
                pane_id: "pane-agy".into(),
                command_id: "batch-1".into(),
                ok: true,
                reason: None,
            }
        );
        assert_eq!(
            *host.writes.lock(),
            vec![
                (77, "\x1bOB\r".into()),
                (77, " ".into()),
                (77, "\x1bOB\x1bOB ".into()),
                (77, "\r".into()),
            ]
        );

        // 重复提交同一提问必须被拒
        handle_answer_question_batch(
            &manager,
            "pane-agy".into(),
            "batch-dup".into(),
            0,
            "agy:8:0".into(),
            answers,
        );
        let dup_receipt = rx.blocking_recv().unwrap();
        assert_eq!(
            dup_receipt,
            DesktopToRelay::CommandReceipt {
                pane_id: "pane-agy".into(),
                command_id: "batch-dup".into(),
                ok: false,
                reason: Some(CommandFailReason::QuestionNotPending),
            }
        );

        // 模拟 agy 回流作答 GENERIC 行(多选逗号拼接)→ 自动拆开并整体改标 mobile
        let generic = r#"{"step_index":9,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2099-01-01T00:00:00Z","content":"Created At: t\nCompleted At: t\nA1: 方案B\nA2: 甲, 丙"}"#;
        std::fs::write(&transcript, format!("{ask_line}\n{generic}\n")).unwrap();
        manager.pump_mirror("pane-agy", &messages, &runtime);
        let guard = messages.lock();
        let mark = guard.last().unwrap();
        assert_eq!(mark.kind.as_deref(), Some("questionAnswered"));
        assert_eq!(mark.labels, vec!["方案B", "甲", "丙"]);
        assert_eq!(mark.source, "mobile");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 把一份 agy 提问镜像挂到 [`CommandFixture`] 的 pane-1 上(整组作答测试用),返回临时目录。
    fn attach_agy_question(manager: &Arc<MobileRelayManager>, ask_line: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-relay-agy-batch-text-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("transcript_full.jsonl");
        std::fs::write(&transcript, format!("{ask_line}\n")).unwrap();
        let mut parser = MirrorParser::new(MirrorAgent::Agy, &dir.to_string_lossy());
        let (msgs, cursor) = mirror::parse_whole_file(&transcript, &mut parser).unwrap();
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        manager.mirror_subs.lock().insert(
            "pane-1".into(),
            MirrorSub {
                cancel_tx,
                messages: Arc::new(Mutex::new(msgs)),
                runtime: Arc::new(Mutex::new(Some(MirrorRuntime {
                    parser,
                    path: transcript,
                    cursor,
                }))),
                is_agent: false,
                has_older_in_db: Arc::new(AtomicBool::new(false)),
                kick: Arc::new(Notify::new()),
            },
        );
        dir
    }

    /// 整组作答的自定义文本与提交回车分两次写,与移动端指令正文同口径:bracketed paste
    /// 关着时裸写清洗后的文本,开着时按桌面粘贴同一编码包裹;回车都单独写在后面。
    /// 选了 Other 却没填文本的整组提交被拒、一个字节不写,也不锁死该提问(随后可重提)。
    #[test]
    fn batch_answer_writes_custom_text_apart_from_enter() {
        let ask = r#"{"step_index":8,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-03T02:09:14Z","tool_calls":[{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["方案A","方案B"],"question":"Q1?"},{"is_multi_select":false,"options":["甲","乙"],"question":"Q2?"}]}}]}"#;
        for (bracketed, expected_text) in [
            (false, "换个思路 先做 A"),
            (true, "\x1b[200~换个思路 先做 A\x1b[201~"),
        ] {
            let host = RecordingHost {
                bracketed,
                ..Default::default()
            };
            let mut fx = CommandFixture::new(host, Duration::from_millis(1));
            let dir = attach_agy_question(&fx.manager, ask);

            // 非末题选 Other 没填文本:拒收,不写 PTY
            handle_answer_question_batch(
                &fx.manager,
                "pane-1".into(),
                "b0".into(),
                0,
                "agy:8:0".into(),
                vec![
                    QuestionAnswerItem {
                        option_indices: vec![2],
                        custom_text: Some("  ".into()),
                    },
                    QuestionAnswerItem {
                        option_indices: vec![1],
                        custom_text: None,
                    },
                ],
            );
            assert_eq!(
                fx.receipts(1),
                [(
                    "b0".to_string(),
                    false,
                    Some(CommandFailReason::QuestionNotPending)
                )]
            );
            assert!(fx.writes().is_empty());

            handle_answer_question_batch(
                &fx.manager,
                "pane-1".into(),
                "b1".into(),
                0,
                "agy:8:0".into(),
                vec![
                    QuestionAnswerItem {
                        option_indices: vec![2],
                        custom_text: Some(" 换个思路\n先做 A ".into()),
                    },
                    QuestionAnswerItem {
                        option_indices: vec![1],
                        custom_text: None,
                    },
                ],
            );
            assert_eq!(fx.receipts(1), [ok_receipt("b1")], "bracketed={bracketed}");
            assert_eq!(
                fx.writes(),
                ["\x1b[B\x1b[B\r", expected_text, "\r", "\x1b[B\r"],
                "bracketed={bracketed}"
            );
            assert!(fx.host.writes.lock().iter().all(|(pty, _)| *pty == 7));
            // 登记的是清洗后的原文(不带粘贴标记),回流改标按它对账
            let registry = fx.manager.recent_mobile_cmds.lock();
            assert!(
                registry["pane-1"]
                    .iter()
                    .any(|cmd| cmd.text == "换个思路 先做 A"),
                "bracketed={bracketed}"
            );
            drop(registry);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn make_text_msg(seq: u64, content: &str) -> MirrorMessage {
        MirrorMessage {
            seq,
            content: content.into(),
            timestamp: "2026-12-11T00:00:00Z".into(),
            source: "assistant".into(),
            kind: None,
            question_id: None,
            questions: Vec::new(),
            ref_seq: None,
            labels: Vec::new(),
            tool_name: None,
            tool_target: None,
            tool_status: None,
            approval: None,
            approval_outcome: None,
        }
    }

    #[test]
    fn diff_agent_mirror_classifies_no_change_append_upsert_and_snapshot() {
        let m1 = make_text_msg(10_000, "hello");
        let m2 = make_text_msg(10_001, "world");
        assert_eq!(diff_agent_mirror(&[], &[]), AgentMirrorDiff::NoChange);
        assert_eq!(
            diff_agent_mirror(&[], std::slice::from_ref(&m1)),
            AgentMirrorDiff::Snapshot
        );
        assert_eq!(
            diff_agent_mirror(std::slice::from_ref(&m1), std::slice::from_ref(&m1)),
            AgentMirrorDiff::NoChange
        );
        assert_eq!(
            diff_agent_mirror(std::slice::from_ref(&m1), &[m1.clone(), m2.clone()]),
            AgentMirrorDiff::Append(vec![m2.clone()])
        );
        // 流式原地变长 → Upsert
        let mut m2_grow = m2.clone();
        m2_grow.content = "world!".into();
        assert_eq!(
            diff_agent_mirror(&[m1.clone(), m2.clone()], &[m1.clone(), m2_grow.clone()]),
            AgentMirrorDiff::Upsert(vec![m2_grow.clone()])
        );
        // 头部前插更早回合（seq < prev[0].seq）时，不影响已有区间的增量判定
        let m0 = make_text_msg(1, "older");
        assert_eq!(
            diff_agent_mirror(&[m1.clone(), m2.clone()], &[m0, m1.clone(), m2.clone()]),
            AgentMirrorDiff::NoChange
        );
        // 挂起审批卡被移除 → Snapshot 精确收敛
        assert_eq!(
            diff_agent_mirror(&[m1.clone(), m2], &[m1]),
            AgentMirrorDiff::Snapshot
        );
    }

    #[test]
    fn agent_pane_rejects_terminal_and_routes_commands_approval_and_interrupt() {
        /// 记录一次审批回调：(pane_id, request_id, 动作, 拒绝理由)。
        type ApprovalCall = (String, String, ApprovalAction, Option<String>);

        #[derive(Default)]
        struct AgentHost {
            sent: Mutex<Vec<(String, String, usize)>>,
            approvals: Mutex<Vec<ApprovalCall>>,
            interrupts: Mutex<Vec<String>>,
            started_gui: Mutex<Vec<StartGuiSessionPayload>>,
        }
        impl RelayHost for AgentHost {
            fn launchers(&self) -> Vec<crate::host::AiLauncher> {
                Vec::new()
            }
            fn project(&self, project_id: &str) -> Option<crate::host::RelayProject> {
                if project_id == "proj-1" {
                    Some(crate::host::RelayProject {
                        path: r"D:\demo".into(),
                        ssh_connection_id: None,
                    })
                } else {
                    None
                }
            }
            fn write_pty(&self, _pty_id: u32, _data: String) -> Result<(), String> {
                Err("agent pane has no pty".into())
            }
            fn hook_session(&self, _pty_id: u32) -> Option<crate::host::HookSessionId> {
                None
            }
            fn ai_session_agent(&self, _pty_id: u32) -> Option<String> {
                None
            }
            fn ai_session_started_at(&self, _pty_id: u32) -> Option<SystemTime> {
                None
            }
            fn gui_drivers(&self) -> Vec<mt_relay_protocol::MobileGuiDriver> {
                vec![mt_relay_protocol::MobileGuiDriver {
                    id: "claude".into(),
                    name: "Claude Code".into(),
                }]
            }
            fn agent_send_command(
                &self,
                pane_id: &str,
                text: String,
                attachments: Vec<crate::host::AgentAttachment>,
            ) -> Result<(), CommandFailReason> {
                self.sent
                    .lock()
                    .push((pane_id.into(), text, attachments.len()));
                Ok(())
            }
            fn agent_reply_approval(
                &self,
                pane_id: &str,
                request_id: String,
                action: ApprovalAction,
                reason: Option<String>,
                _suggestion_payload: Option<String>,
            ) -> Result<
                tokio::sync::oneshot::Receiver<Result<(), CommandFailReason>>,
                CommandFailReason,
            > {
                self.approvals
                    .lock()
                    .push((pane_id.into(), request_id, action, reason));
                let (tx, rx) = tokio::sync::oneshot::channel();
                let _ = tx.send(Ok(()));
                Ok(rx)
            }
            fn agent_interrupt(&self, pane_id: &str) -> Result<(), CommandFailReason> {
                self.interrupts.lock().push(pane_id.into());
                Ok(())
            }
        }
        impl RelayEvents for AgentHost {
            fn status_changed(&self, _: MobileRelayStatusPayload) {}
            fn pairing_code(&self, _: String) {}
            fn rename_pane(&self, _: RenamePanePayload) {}
            fn start_session(&self, _: StartSessionPayload) {}
            fn start_gui_session(&self, payload: StartGuiSessionPayload) {
                self.started_gui.lock().push(payload);
            }
            fn resume_session(&self, _: ResumeSessionPayload) {}
        }

        let host = Arc::new(AgentHost::default());
        let manager = Arc::new(MobileRelayManager::new(
            host.clone() as Arc<dyn RelayHost>,
            host.clone() as Arc<dyn RelayEvents>,
        ));
        let (tx, mut rx) = mpsc::unbounded_channel::<DesktopToRelay>();
        *manager.outbound.lock() = Some(tx);

        // 注入一个 GUI pane（无 PTY）
        manager.update_sessions(vec![SyncProject {
            project_id: "proj-1".into(),
            name: "Demo".into(),
            path: r"D:\demo".into(),
            ssh_connection_id: None,
            group_path: Vec::new(),
            panes: vec![SyncPane {
                pane_id: "agent-pane-1".into(),
                title: "GUI Claude".into(),
                status: "ai-idle".into(),
                pty_id: None,
                needs_attention: false,
                done_seq: 0,
                session_kind: Some("agent".into()),
                driver: Some("claude".into()),
            }],
        }]);
        let _ = rx.try_recv();

        // 1. 终端订阅直接忽略，终端按键返回 NotSupported
        manager.subscribe_terminal("agent-pane-1".into());
        assert!(manager.terminal_subs.lock().is_empty());
        handle_send_terminal_key(
            &manager,
            "agent-pane-1".into(),
            "k1".into(),
            TerminalKey::Enter,
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::CommandReceipt {
                pane_id: "agent-pane-1".into(),
                command_id: "k1".into(),
                ok: false,
                reason: Some(CommandFailReason::NotSupported),
            }
        );

        // 2. MobileCommand 直接交给 agent_send_command
        handle_mobile_command(
            &manager,
            "agent-pane-1".into(),
            "c1".into(),
            "hello gui".into(),
            Vec::new(),
        );
        assert_eq!(
            rx.blocking_recv().unwrap(),
            DesktopToRelay::CommandReceipt {
                pane_id: "agent-pane-1".into(),
                command_id: "c1".into(),
                ok: true,
                reason: None,
            }
        );
        assert_eq!(
            host.sent.lock().as_slice(),
            &[("agent-pane-1".to_string(), "hello gui".to_string(), 0)]
        );

        // 3. ReplyApproval 路由到 agent_reply_approval
        handle_reply_approval(
            &manager,
            "agent-pane-1".into(),
            "a1".into(),
            "req-42".into(),
            ApprovalAction::AllowOnce,
            None,
            None,
        );
        assert_eq!(
            rx.blocking_recv().unwrap(),
            DesktopToRelay::CommandReceipt {
                pane_id: "agent-pane-1".into(),
                command_id: "a1".into(),
                ok: true,
                reason: None,
            }
        );
        assert_eq!(host.approvals.lock().len(), 1);
        assert_eq!(host.approvals.lock()[0].1, "req-42");

        // 4. InterruptSession 路由到 agent_interrupt
        handle_interrupt_session(&manager, "agent-pane-1".into(), "i1".into());
        assert_eq!(
            rx.blocking_recv().unwrap(),
            DesktopToRelay::CommandReceipt {
                pane_id: "agent-pane-1".into(),
                command_id: "i1".into(),
                ok: true,
                reason: None,
            }
        );
        assert_eq!(
            host.interrupts.lock().as_slice(),
            &["agent-pane-1".to_string()]
        );

        // 5. StartGuiSession 校验驱动后触发事件
        handle_start_gui_session(&manager, "g1".into(), "proj-1".into(), "claude".into());
        assert_eq!(host.started_gui.lock().len(), 1);
        assert_eq!(host.started_gui.lock()[0].driver, "claude");
        // 未声明的驱动拒绝
        handle_start_gui_session(&manager, "g2".into(), "proj-1".into(), "unknown".into());
        assert_eq!(
            rx.try_recv().unwrap(),
            DesktopToRelay::StartSessionReceipt {
                request_id: "g2".into(),
                ok: false,
                pane_id: None,
                reason: Some(StartSessionFailReason::LauncherNotFound),
            }
        );
    }
}
