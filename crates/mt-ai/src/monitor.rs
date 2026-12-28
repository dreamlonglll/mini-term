//! 状态判定与 500ms 轮询(原 `src-tauri/src/process_monitor.rs`)。
//!
//! 与原实现唯一的结构差异:`pty-status-change` 不再走 Tauri `emit`,改由注入的
//! [`StatusSink`] 承接。**去重表原样保留**——它防的是迟到 hook 事件推错状态后
//! monitor 的纠正被吞掉,与传输层无关(见 [`StatusEmitter`] 的文档)。

use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

// 去重表被 hook HTTP 线程、500ms 轮询线程与 GPUI 主线程共同发射,
// 与 tracker/hook_server 那批表同一条命脉:用 parking_lot 免掉锁中毒。
use parking_lot::Mutex;

use crate::hook_server::HookState;
use crate::subagents::{self, PaneSubagents};
use crate::tracker::SessionTracker;

/// 一次状态变化。字段与原 `PtyStatusChangePayload` 完全一致
/// (serde camelCase 保留:移动端中转会把它原样转发给 PWA)。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusChange {
    pub pty_id: u32,
    pub status: String,
    /// 状态成因：hook 直推时是（归一化后的）hook 事件名（`Stop` /
    /// `PermissionRequest` / `SessionEnd` …，见 hook_server::event_cause），
    /// monitor 轮询算出的变化为 None。多个事件都落到 ai-idle，但只有 `Stop`
    /// 是「任务做完了」，UI 据此决定播报完成与托盘绿灯；黄灯认
    /// `PermissionRequest`/`Elicitation`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// 会话内 AI 命令名("claude"/"codex"/…),品牌图标兜底用
    /// (hook 未启用时 aiSession 不会上报,这是 agent 的唯一来源);
    /// None = 非 AI 状态或来源未知。不参与去重(同一会话内恒定)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// hook 上报的会话身份变化(原 `pty-ai-session` 事件)。
///
/// 上层据此持久化「退出时该 pane 正跑着哪个 AI 会话」,重启后可 `--resume` 续接。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionIdentity {
    pub pty_id: u32,
    pub agent: Option<String>,
    pub session_id: String,
    /// 会话启动目录:claude --resume 只认该目录的会话桶,随身份一起持久化,
    /// 重启续接时 PTY 直接以它为 cwd。None = hook 给的 cwd 已不存在,
    /// 或头一条事件就来自子代理(带的是子代理的目录,不是会话自己的)。
    pub cwd: Option<String>,
}

/// hook 上报的「AI 会话此刻所在目录」变化(同一会话中途 `EnterWorktree` / `ExitWorktree`、
/// `CwdChanged` 等)。
///
/// 与 [`SessionIdentity::cwd`] 是两回事:那个是续接用的**启动桶**、只在会话身份变化时报;
/// 这个是**当前目录**,会话里每变一次报一次,上层拿它判断 pane 关联到哪个 worktree 项目。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneCwd {
    pub pty_id: u32,
    /// `None` = 会话结束,当前目录作废(上层撤掉关联)。
    pub cwd: Option<String>,
}

/// 状态变化的去处。上层(GPUI 壳 / 移动端中转)实现它把变化落到自己的模型上。
///
/// 只关心状态的调用方可以直接塞一个闭包:`Arc::new(|c: StatusChange| …)`,
/// 见下方对 `Fn(StatusChange)` 的 blanket impl。
pub trait StatusSink: Send + Sync {
    fn status_changed(&self, change: StatusChange);

    /// hook 上报的会话身份变化(新 pane / 换会话 / agent 修正)。
    /// 默认 no-op —— 只有需要做会话续接持久化的上层才实现。
    fn session_identified(&self, _identity: SessionIdentity) {}

    /// hook 上报的 AI 会话当前目录变化(见 [`PaneCwd`])。默认 no-op。
    fn cwd_changed(&self, _change: PaneCwd) {}

    /// 某个 pane 的子代理名册变了(整份,见 [`crate::subagents`])。默认 no-op。
    fn subagents_changed(&self, _change: PaneSubagents) {}
}

impl<F> StatusSink for F
where
    F: Fn(StatusChange) + Send + Sync,
{
    fn status_changed(&self, change: StatusChange) {
        self(change)
    }
}

/// AI 输出活跃超时阈值。**仅**用于无 hook 的降级路径（`resolve_status` 的
/// `else if` 分支）；hook 已启用的 pane 不在 `resolve_status` 里看输出活跃度
/// （hook 启用后的输出静默走另一套「一次性落盘」的停摆兜底，见
/// `stall_settle_target`）。
const AI_ACTIVE_TIMEOUT: Duration = Duration::from_secs(3);

/// hook 已启用的 pane 上「AI 停摆」的判定窗口：hook 状态停在 ai-working、
/// 且状态与 PTY 输出双双静默这么久，就认为这一轮实际已经结束。
const AI_STALL_TIMEOUT: Duration = Duration::from_secs(10);

/// 停摆兜底改写状态时带的成因。两者都**不是** `Stop`，UI 的 `isAiCompletion`
/// 认不出，不会播报完成；也都不在 `hook_server::is_attention_cause` 里，
/// 不点托盘黄灯。纯粹用来把徽章从卡死的 ai-working 上摘下来。
/// (`pub(crate)`:agy 延后的完成补记时要认出「只是被停摆兜底收了」,见
/// `hook_server::deferred_stop_applies`)
pub(crate) const STALL_CAUSE: &str = "Stall";
/// 停摆 + 此前已触发过退出 → 判定 AI 已经退出，回落 idle（见 `stall_settle_target`）
const STALL_EXIT_CAUSE: &str = "StallExit";
/// 降级路径上**不是完成**的下降沿带的成因:这一回合没人提交过(TUI 空闲期的零星
/// 重绘把状态抬起又落下)。不是 `Stop`,UI 的完成判据认不出;也不在 attention 名单里。
/// 见 [`fallback_edge_cause`]。
const QUIET_CAUSE: &str = "Quiet";

/// 状态变化的统一发射器：monitor 轮询与 hook server 直推
/// 共用同一份"上次发出的状态"去重表。
///
/// 此前两个发射源各自为政（hook 直推不更新 monitor 的 prev_statuses）：
/// AI 退出后迟到的 Stop hook 把 UI 直推回 ai-idle，而 monitor 自己算出的
/// 纠正值 "idle" 与它的 prev 相同被去重吞掉，UI 就永久停在 ai-idle。
/// 比较、记录、发射收在同一把锁内，保证两个发射源的事件顺序一致。
#[derive(Clone)]
pub struct StatusEmitter {
    /// pty → 上次发出的 (status, cause)
    prev: Arc<Mutex<HashMap<u32, (String, Option<String>)>>>,
    sink: Arc<dyn StatusSink>,
}

impl StatusEmitter {
    pub fn new(sink: Arc<dyn StatusSink>) -> Self {
        Self {
            prev: Arc::new(Mutex::new(HashMap::new())),
            sink,
        }
    }

    /// 与上次发出的状态不同才发射。
    /// cause 规则:
    /// - 状态变化 → 总是发射(cause 取本次值,None/非 attention 类事件会清掉
    ///   UI 的 attention 标注,这正是「用户批准后下一个事件自然熄灭黄灯」的路径);
    /// - 状态相同 + cause=None → **跳过**:monitor 每 500ms 以无成因方式重发
    ///   hook 状态,若放行会在黄灯点亮后 500ms 内把 attention 抹掉
    ///   (黄灯闪一下就被蓝色顶掉的根因);
    /// - 状态相同 + cause 为 attention 类事件(见 `hook_server::is_attention_cause`)
    ///   → **总是发射**:黄灯的清除发生在 UI 侧(用户键入即批准),这里的去重表
    ///   感知不到;若按相同 cause 去重,同一轮内第二次授权请求会被吞掉;
    /// - 状态相同 + 其他 cause 与上次相同 → 跳过;变化 → 发射(如
    ///   PermissionRequest → Stop)。
    pub fn emit_if_changed(
        &self,
        pty_id: u32,
        status: &str,
        cause: Option<&str>,
        agent: Option<String>,
    ) {
        let mut prev = self.prev.lock();
        if let Some((prev_status, prev_cause)) = prev.get(&pty_id) {
            if prev_status == status {
                match cause {
                    None => return,
                    Some(c) if crate::hook_server::is_attention_cause(c) => {}
                    Some(c) if prev_cause.as_deref() == Some(c) => return,
                    _ => {}
                }
            }
        }
        prev.insert(pty_id, (status.to_string(), cause.map(|s| s.to_string())));
        self.sink.status_changed(StatusChange {
            pty_id,
            status: status.to_string(),
            cause: cause.map(|s| s.to_string()),
            agent,
        });
    }

    /// 会话身份变化的直通口(不参与状态去重):hook server 记录到新会话身份时调。
    pub fn notify_session_identity(&self, identity: SessionIdentity) {
        self.sink.session_identified(identity);
    }

    /// 当前目录变化的直通口(去重在 hook server 的表里做,这里不再比)。
    pub fn notify_cwd(&self, change: PaneCwd) {
        self.sink.cwd_changed(change);
    }

    /// 子代理名册变化的直通口(变没变由名册自己判)。
    pub fn notify_subagents(&self, change: PaneSubagents) {
        self.sink.subagents_changed(change);
    }

    /// 上次发给 UI 的成因。停摆兜底用它避让「正等用户批准」的 pane：
    /// 那类 pane 的黄灯要一直亮到用户处理，兜底若插一脚会把 attention 抹掉。
    pub(crate) fn last_cause(&self, pty_id: u32) -> Option<String> {
        self.prev
            .lock()
            .get(&pty_id)
            .and_then(|(_, cause)| cause.clone())
    }

    /// 上次发给 UI 的状态。降级路径据此认出「这一次是下降沿」(见 [`fallback_edge_cause`])。
    pub(crate) fn last_status(&self, pty_id: u32) -> Option<String> {
        self.prev
            .lock()
            .get(&pty_id)
            .map(|(status, _)| status.clone())
    }

    /// 清掉已不存在的 pty 的去重记录
    pub fn retain(&self, alive: &[u32]) {
        self.prev.lock().retain(|id, _| alive.contains(id));
    }
}

/// 单个 pty 的状态判定（monitor 每轮对每个 pty 调一次）。
///
/// **本函数**里 hook 一旦启用即为绝对权威：状态完全由 `last_hook_status` 决定，
/// PTY 输出活跃度不参与判定，因此同一份 hook 状态连续多轮必然算出同一个值。
///
/// 这里曾有一条兜底——"hook 停在 ai-working 但连续 AI_ACTIVE_TIMEOUT 无输出即
/// 视为 ai-idle"（后又给 API 重试加了 retry_hold 豁免）。它是**无记忆**的：每轮
/// 500ms 重算，降级结果不落盘，hook_status 本身仍是 ai-working。于是只要
/// hook_status 卡住（Stop 丢失，或 Stop 之后又收到同会话迟到的 PostToolUse），
/// AI 空闲期每一次零星伪输出（TUI 定时重绘等）都会把状态抬回 ai-working、
/// 3 秒后再落回 ai-idle，形成以伪输出间隔为周期的脉冲（实测 20~50s 一轮），
/// 每个下降沿被 UI 当成一次"任务完成"反复播报。v0.9.3 起整条兜底从本函数删除
/// （retry_hold 机制随之失去消费者一并移除）。
///
/// 输出静默的兜底在 v0.10.3 以另一种形态回来了，但**不在这里**：见
/// `stall_settle_target` / `settle_stalled_ai`——它一次性地把结论**写进**
/// `last_hook_status`，于是本函数后续每轮读到的都是同一个收敛值，不存在摆动，
/// 也就没有可供误判成"完成"的下降沿。判据（hook 状态是否停在 ai-working）
/// 本身也随之改变，触发一次就不再满足，这正是与旧兜底的分水岭。
///
/// 退出的唯一权威信号是 SessionEnd hook（hook_server 处理：清状态 + 直推 idle）；
/// 不发 SessionEnd 的 agent（agy）另有一条落盘的退出兜底（`exit_settle_due`），同样
/// 不在本函数里。
/// 这里**不能**根据输入检测（is_ai_session）把 hook 状态拆掉降级 idle：
/// 输入检测会漏判启动（别名/包装脚本）、误判退出（任务运行中双击 Ctrl+C 只是
/// 打断并不退出），曾经的 "ai-idle && !is_ai_session → idle" 兜底会把这类
/// 误差放大成 pane 整个会话期永久显示 idle。
///
/// 判定**不看 hook server 是否在运行**：`hook_enabled` 默认关闭，且 WSL / SSH /
/// 没注册 hook 的 agent 这些 pane 即便 server 开着也从来没有 hook 上报，它们的徽章全
/// 依赖这里的降级轮询（AGENTS.md 「只靠输入检测识别的 agent 拿得到状态徽章」）。
/// 曾短暂加过一条 `if !server_running { return "idle" }` 的「AI 感知总开关」，
/// 在默认配置下等于把全部 AI 徽章、完成通知、托盘灯静默关掉，且没解决它声称
/// 要解决的「降级轮询把等待授权谎报成完成」——那条 else-if 分支原样还在。
pub fn resolve_status(hook_state: &HookState, tracker: &SessionTracker, pty_id: u32) -> String {
    if hook_state.is_hook_enabled(pty_id) {
        hook_state
            .get_status(pty_id)
            .unwrap_or_else(|| "idle".to_string())
    } else if tracker.is_ai_session(pty_id) {
        // 未启用 hook 时降级到进程轮询逻辑
        if tracker.has_recent_output(pty_id, AI_ACTIVE_TIMEOUT) {
            "ai-working".to_string()
        } else {
            "ai-idle".to_string()
        }
    } else {
        "idle".to_string()
    }
}

/// 「AI 停摆」兜底的纯判定部分（发射一侧要动 sink，单测里不便构造，
/// 因此把判据抽出来；`timeout` 也做成参数，测试可用 `Duration::ZERO` 表示
/// "窗口已经走完"、用一个极大值表示"还没走完"）。
///
/// 背景：hook 状态卡在 ai-working 有确定性的来源——`Stop` 在若干情形下压根不
/// 触发（用户打断已由 `note_user_interrupt` 覆盖；API 错误已由 `StopFailure`
/// 覆盖），但仍有覆盖不到的：AI 进程被 kill / PTY 里的 shell 被换掉 / sidecar
/// 上报失败 / 新版本又加了没注册的事件。这类 pane 会一直顶着 ai-working 徽章。
///
/// 五道闸，缺一不可：
/// 1. hook 已启用——没启用的 pane 走 `resolve_status` 的轮询降级路径，那条路本就
///    按输出活跃度给 ai-idle，插手只会互相打架；
/// 2. 当前 hook 状态正是 ai-working——其余状态没什么可收敛的；
/// 3. 上次发出的成因不是 attention 类——Codex 的 `PermissionRequest` 映射为
///    ai-working 并点着黄灯，它是**明知故犯**地在等用户，且审批框弹出后本就没有
///    输出。此时插手会连黄灯一起抹掉（UI 按 cause 重算 attention），
///    把"等你批准"变成"没在跑"；
/// 4. 状态本身静置满 `timeout`——刚进 ai-working 就判停摆是误伤；
/// 5. PTY 输出也静默满 `timeout`——真在干活的 Claude/Codex TUI 一直在重绘
///    计时器与 spinner，10 秒完全无输出基本只有"已经不在跑了"一种解释。
///
/// 目标状态区分两种情形：
/// - `ai-idle`：AI 进程还在（输入检测的会话标记仍在，且 hook 事件也一直在把它
///   扶正），只是这一轮结束了/卡住了——降徽章即可；
/// - `idle`：此前已经**触发过退出**（双击 Ctrl+C / Ctrl+D / `/exit` 等，
///   `track_input` 据此清掉会话标记），且此后没有任何 hook 事件把标记扶回来。
///   单看输入检测不可信（双击 Ctrl+C 常常只是打断），但"触发过退出"叠加
///   "10 秒完全无输出"就足以确认它真的退出了：还活着的 AI 不会这么安静。
pub(crate) fn stall_settle_target(
    hook_state: &HookState,
    tracker: &SessionTracker,
    last_cause: Option<&str>,
    pty_id: u32,
    timeout: Duration,
) -> Option<&'static str> {
    if !hook_state.is_hook_enabled(pty_id) {
        return None;
    }
    if hook_state.get_status(pty_id).as_deref() != Some("ai-working") {
        return None;
    }
    if last_cause.is_some_and(crate::hook_server::is_attention_cause) {
        return None;
    }
    if !hook_state
        .status_age(pty_id)
        .is_some_and(|age| age >= timeout)
    {
        return None;
    }
    if tracker.has_recent_output(pty_id, timeout) {
        return None;
    }
    Some(if tracker.is_ai_session(pty_id) {
        "ai-idle"
    } else {
        "idle"
    })
}

/// pane 当前绑定的 agent(hook 上报的会话身份，或 OSC 7501 上报的 agent)退出时**不发**
/// SessionEnd(agy)。没有身份按「发」算,不插手。
fn pane_agent_lacks_session_end(hook_state: &HookState, pty_id: u32) -> bool {
    let agent = hook_state
        .session_of(pty_id)
        .and_then(|s| s.agent)
        .or_else(|| hook_state.agent_of(pty_id));
    agent.is_some_and(|a| !crate::hook_server::agent_sends_session_end(Some(&a)))
}

/// 「没有 SessionEnd 的 agent 已经退出」兜底的纯判定部分(`timeout` 同
/// [`stall_settle_target`] 的口径,做成参数便于单测)。
///
/// 背景:agy 退出(Ctrl+D 两次 / `/exit`)不发任何 hook,而 hook 一旦启用就是状态的
/// 绝对权威([`resolve_status`])—— 没有 SessionEnd,pane 会永远顶着最后一次 Stop 落下的
/// ai-idle。这条兜底与 [`stall_settle_target`] 同一哲学:单看输入检测不可信,「输入检测
/// 判了退出」叠加「状态与 PTY 输出双双静默满窗口」才算数,且结论**落盘**、触发一次即
/// 不再满足。
///
/// 六道闸,缺一不可:
/// 1. hook 已启用(没启用的 pane 走轮询降级,那条路本就按输入检测给 idle);
/// 2. 当前 hook 状态正是 ai-idle(ai-working 时归 [`stall_settle_target`] 管);
/// 3. pane 绑定的 agent 没有 SessionEnd 能力(有的那几家等它们自己的 SessionEnd);
/// 4. 输入检测已判定退出(`!is_ai_session`),且此后没有 hook 事件把会话标记扶正;
/// 5. 状态本身静置满 `timeout`;
/// 6. PTY 输出静默满 `timeout`。
///
/// 误判(agy 其实没退:比如在它的输入框里敲了 `exit` 当提示词)由下一个 hook 事件扶正
/// —— 那条路径会重新启用 hook、`mark_ai_session` 把会话标记扶回来。
pub(crate) fn exit_settle_due(
    hook_state: &HookState,
    tracker: &SessionTracker,
    pty_id: u32,
    timeout: Duration,
) -> bool {
    hook_state.is_hook_enabled(pty_id)
        && hook_state.get_status(pty_id).as_deref() == Some("ai-idle")
        && pane_agent_lacks_session_end(hook_state, pty_id)
        && !tracker.is_ai_session(pty_id)
        && hook_state
            .status_age(pty_id)
            .is_some_and(|age| age >= timeout)
        && !tracker.has_recent_output(pty_id, timeout)
}

/// 退出兜底的发射侧:视同 SessionEnd —— 清掉该 pane 的 hook 状态(回落轮询,输入检测
/// 已不在会话里 → idle)并通知上层。清掉之后闸 1 不再成立,不会重复触发。
/// `timeout` 生产路径恒为 [`AI_STALL_TIMEOUT`],做成参数只为单测能走一遍发射侧。
fn settle_exited_ai(
    hook_state: &HookState,
    tracker: &SessionTracker,
    emitter: &StatusEmitter,
    pty_id: u32,
    timeout: Duration,
) {
    if !exit_settle_due(hook_state, tracker, pty_id, timeout) {
        return;
    }
    let agent = hook_state
        .session_of(pty_id)
        .and_then(|s| s.agent)
        .or_else(|| hook_state.agent_of(pty_id));
    hook_state.remove(pty_id);
    emitter.emit_if_changed(pty_id, "idle", Some(STALL_EXIT_CAUSE), None);
    tracing::info!(
        "[monitor] pty_id={} agent={:?} 已判退出且 ai-idle 静默 {}s -> idle (cause={})",
        pty_id,
        agent,
        timeout.as_secs(),
        STALL_EXIT_CAUSE
    );
}

/// 停摆兜底的发射侧：判定命中就把结论**落盘**到 hook 状态并通知上层。
///
/// 落盘是关键（与 `note_user_interrupt` 同一手法）：`last_hook_status` 被改写后，
/// 判据 2 不再成立，本轮之后不会重复触发；`resolve_status` 每轮读到的也都是这个
/// 收敛值，不会随空闲期的零星伪输出摆回 ai-working。没有摆动 → 没有下降沿 →
/// 不会重演 v0.9.3 修掉的"每 20~50s 播报一次假完成"。
///
/// 误判（AI 其实还在跑，只是安静）由下一个 hook 事件立刻纠正回 ai-working，
/// 那条路径还会顺带 `mark_ai_session` 把会话标记扶正。
///
/// `timeout` 生产路径恒为 [`AI_STALL_TIMEOUT`],做成参数只为单测能走一遍发射侧。
fn settle_stalled_ai(
    hook_state: &HookState,
    tracker: &SessionTracker,
    emitter: &StatusEmitter,
    pty_id: u32,
    timeout: Duration,
) {
    let last_cause = emitter.last_cause(pty_id);
    let Some(target) =
        stall_settle_target(hook_state, tracker, last_cause.as_deref(), pty_id, timeout)
    else {
        return;
    };
    if target == "idle" && pane_agent_lacks_session_end(hook_state, pty_id) {
        // 判定为已退出,而这家(agy)永远等不来 SessionEnd:直接按 SessionEnd 收尾,
        // 清掉 hook 状态回落轮询(同 `settle_exited_ai`)。只落一个 "idle" 的话这条
        // hook 记录会一直留着,同 pane 之后跑没有 hook 上报的 agent 时
        // `resolve_status` 仍认它为权威,徽章卡在 idle
        hook_state.remove(pty_id);
    } else {
        hook_state.update(pty_id, target.to_string());
    }
    let (cause, agent) = if target == "idle" {
        (STALL_EXIT_CAUSE, None)
    } else {
        (STALL_CAUSE, tracker.ai_session_agent(pty_id))
    };
    emitter.emit_if_changed(pty_id, target, Some(cause), agent);
    tracing::info!(
        "[monitor] pty_id={} ai-working 静默 {}s -> {} (cause={})",
        pty_id,
        timeout.as_secs(),
        target,
        cause
    );
}

/// 降级路径(pane 没有 hook)这一轮发射要带的成因。`None` 以外只有一种:[`QUIET_CAUSE`]。
///
/// 降级路径没有回合概念,下降沿(ai-working → ai-idle)是它唯一的完成信号 —— 可 TUI
/// 空闲期的零星重绘同样会抬起一次 ai-working、3s 后落下,每一个下降沿都被当成完成
/// 播报(v0.9.3 在 hook 路径上根治过的同一个现象:以伪输出间隔为周期的假完成)。
/// 降级路径用同一条铁律补上 —— **结论落盘**:用户在 AI 会话里提交一行才给这个 pane
/// 上回合闩([`SessionTracker::take_turn`]),这一回合第一个下降沿按老口径不带成因
/// (UI 认作完成)并摘闩;之后的下降沿、没人提交过的下降沿一律带 `Quiet`。一回合
/// 至多播报一次,伪输出再怎么脉冲也不会重复。
///
/// 只动下降沿那一拍;其余情形(hook 已启用、不是 ai-idle、上一拍不是 ai-working)照旧
/// 不带成因,与 [`StatusEmitter::emit_if_changed`] 的「同状态无成因不重发」配合不变。
fn fallback_edge_cause(
    hook_state: &HookState,
    tracker: &SessionTracker,
    emitter: &StatusEmitter,
    pty_id: u32,
    status: &str,
) -> Option<&'static str> {
    if hook_state.is_hook_enabled(pty_id) || status != "ai-idle" {
        return None;
    }
    if emitter.last_status(pty_id).as_deref() != Some("ai-working") {
        return None;
    }
    if tracker.take_turn(pty_id) {
        None
    } else {
        Some(QUIET_CAUSE)
    }
}

/// monitor 每一轮对单个 pane 做的全部事:停摆收敛 → 判定 → 发射。
fn poll_pane(
    hook_state: &HookState,
    tracker: &SessionTracker,
    emitter: &StatusEmitter,
    pty_id: u32,
) {
    // 停摆收敛会改写 hook 状态，与 server 启停串行化；状态判定本身在
    // 锁外。server 没起来**不是**跳过收敛的理由：判据是 pane 自己的
    // hook 记录，AI 跑着时把 hook 开关关掉的 pane 照样得能被拉回来。
    // 顺序不能颠倒：收敛命中时下面这次 emit 值已相同，会被去重吞掉，
    // 上层只收到 settle 发出的那条带成因的。
    // 两条兜底互斥(一条要 ai-working、一条要 ai-idle),同一把锁里先后判即可
    hook_state.with_server_lock(|| {
        settle_stalled_ai(hook_state, tracker, emitter, pty_id, AI_STALL_TIMEOUT);
        settle_exited_ai(hook_state, tracker, emitter, pty_id, AI_STALL_TIMEOUT);
    });
    let status = resolve_status(hook_state, tracker, pty_id);
    let agent = if status.starts_with("ai-") {
        tracker.ai_session_agent(pty_id)
    } else {
        None
    };
    let cause = fallback_edge_cause(hook_state, tracker, emitter, pty_id, &status);
    emitter.emit_if_changed(pty_id, &status, cause, agent);
}

/// 每隔几轮看一次子代理的记录(500ms 一轮):被打断的子代理不发任何 hook,只能从记录里看出来,
/// 灯晚两秒灭看不出来,不必每轮都去 stat。
const SUBAGENT_POLL_ROUNDS: u32 = 4;

/// 活着的 pane id 列表。原实现直接问 `PtyManager::get_pty_ids()`;本 crate 不认识
/// PTY,由上层注入(mt-ai 不依赖 mt-pty 是迁移契约里的硬约束)。
pub type PaneListFn = Box<dyn Fn() -> Vec<u32> + Send>;

pub fn start_monitor(
    tracker: SessionTracker,
    hook_state: HookState,
    emitter: StatusEmitter,
    live_panes: PaneListFn,
) {
    thread::spawn(move || {
        let mut round = 0u32;
        loop {
            let pty_ids = live_panes();

            for pty_id in &pty_ids {
                poll_pane(&hook_state, &tracker, &emitter, *pty_id);
            }

            emitter.retain(&pty_ids);

            round = round.wrapping_add(1);
            if round.is_multiple_of(SUBAGENT_POLL_ROUNDS) {
                subagents::poll(&hook_state, &emitter, |id| {
                    resolve_status(&hook_state, &tracker, id)
                });
            }

            let sleep_ms = if pty_ids.is_empty() { 2000 } else { 500 };
            thread::sleep(Duration::from_millis(sleep_ms));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归测试（2026-07-31 tab 显示 idle 而非 ai-* 的 bug）：claude 任务
    /// 运行中快速连按两次 Ctrl+C 打断（claude 只是中断当前任务回到提示符，
    /// 并未退出），输入检测按"双击 Ctrl+C 退出"误清 AI 会话标记；随后 hook
    /// 上报 ai-idle。修复前 monitor 因 !is_ai_session 把 hook 状态整体拆除
    /// 并降级为 idle——hook 状态必须保持权威。
    #[test]
    fn double_ctrlc_interrupt_keeps_hook_ai_idle() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r"); // 用户启动 claude
        hooks.update(1, "ai-working".to_string()); // UserPromptSubmit：任务运行中
        mgr.track_input(1, "\x03"); // 双击 Ctrl+C 打断任务
        mgr.track_input(1, "\x03"); // （claude 未退出，仅回到提示符）
        hooks.update(1, "ai-idle".to_string()); // 打断后 claude 上报 ai-idle

        assert_eq!(resolve_status(&hooks, &mgr, 1), "ai-idle");
    }

    /// 回归测试（AI 完成通知每 20~50s 重复播报的 bug）：hook 卡在 ai-working
    /// 且无 PTY 输出时，**不再**按输出超时降级为 ai-idle。
    ///
    /// 旧行为在这里返回 ai-idle，而 hook_status 仍是 ai-working、降级结果不落盘；
    /// 于是 AI 空闲期的零星伪输出会把状态抬回 ai-working，3 秒后再落回 ai-idle，
    /// 每个下降沿被 UI 当成一次"任务完成"。现在 hook 是绝对权威，代价是 Stop
    /// 丢失时徽章残留 ai-working（详见 `resolve_status` 文档）。
    #[test]
    fn stuck_ai_working_is_not_degraded_by_output_timeout() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string());
        mgr.track_input(1, "\x03");
        mgr.track_input(1, "\x03");
        // 无后续 hook 事件、无 PTY 输出（has_recent_output 为 false）

        assert_eq!(resolve_status(&hooks, &mgr, 1), "ai-working");
    }

    /// 同一 bug 的另一面：monitor 每 500ms 重算一次，只要没有新 hook 事件，
    /// 连续多轮必须给出同一个值——状态不再随输出活跃度上下摆动，也就没有
    /// 供 UI 误判为"完成"的下降沿。
    #[test]
    fn hook_status_is_stable_across_polls() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string());

        let polls: Vec<String> = (0..5).map(|_| resolve_status(&hooks, &mgr, 1)).collect();
        assert!(
            polls.iter().all(|s| s == "ai-working"),
            "hook 未更新时状态应恒定，实测 {:?}",
            polls
        );
    }

    /// 启动方式漏检（别名/包装脚本，输入检测从未标记 is_ai_session）时，
    /// hook 状态照常生效，不因 !is_ai_session 被降级。
    #[test]
    fn alias_start_without_input_detection_keeps_hook_status() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        hooks.update(1, "ai-idle".to_string()); // hook 正常上报，但输入检测漏了启动

        assert_eq!(resolve_status(&hooks, &mgr, 1), "ai-idle");
    }

    /// 对照组：输入检测与 hook 一致（未误判退出）时，ai-idle 正常保持。
    #[test]
    fn hook_ai_idle_stays_when_input_detection_agrees() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-idle".to_string());

        assert_eq!(resolve_status(&hooks, &mgr, 1), "ai-idle");
    }

    /// 无 hook 的 pane（WSL/SSH/hook 关闭）维持轮询逻辑：
    /// 输入检测在会话中 + 无近期输出 → ai-idle；不在会话中 → idle。
    #[test]
    fn fallback_path_without_hook_unchanged() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        assert_eq!(resolve_status(&hooks, &mgr, 1), "idle");
        mgr.track_input(1, "claude\r");
        assert_eq!(resolve_status(&hooks, &mgr, 1), "ai-idle");
    }

    /// 回归测试（PR #43 评审）：hook server 未运行**不得**让 AI 感知整体归零。
    /// `hook_enabled` 默认是 false，曾经的 `if !server_running { return "idle" }`
    /// 让全新安装与从没进过设置页的存量用户一次性失去全部 AI 徽章、完成通知与
    /// 托盘灯；WSL/SSH 与没注册 hook 的 agent 这些拿不到 hook 上报的 pane 更是彻底没
    /// 出路。判定只看 pane 自己有没有 hook（is_hook_enabled），与 server 无关。
    #[test]
    fn no_hook_server_still_falls_back_to_polling() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        // server 从未启动 → hook_state 里没有该 pty 的任何记录
        mgr.track_input(1, "claude\r"); // 只有输入检测标记了 AI 会话
        assert!(!hooks.is_hook_enabled(1));

        assert_eq!(resolve_status(&hooks, &mgr, 1), "ai-idle");
    }

    // ---- 停摆兜底（stall_settle_target）----
    //
    // 窗口用参数模拟：ZERO = 窗口已走完（`status_age >= 0` 恒真，
    // `has_recent_output(_, 0)` 恒假），大值 = 窗口远未走完。

    const ELAPSED: Duration = Duration::ZERO;
    const NOT_ELAPSED: Duration = Duration::from_secs(3600);

    /// 主场景：hook 卡在 ai-working、AI 进程还在（会话标记未被清），
    /// 输出静默满窗口 → 收敛到 ai-idle（只降徽章，不当作退出）。
    #[test]
    fn stalled_ai_working_settles_to_ai_idle() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string());

        assert_eq!(
            stall_settle_target(&hooks, &mgr, None, 1, ELAPSED),
            Some("ai-idle")
        );
    }

    /// 另一半：此前已触发过退出（双击 Ctrl+C，输入检测清掉会话标记），
    /// 此后再无 hook 事件把标记扶正 + 静默满窗口 → 确认已退出，回落 idle。
    #[test]
    fn stalled_after_exit_trigger_settles_to_idle() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string()); // 任务运行中
        mgr.track_input(1, "\x03"); // 双击 Ctrl+C
        mgr.track_input(1, "\x03"); // → clear_ai_session
        assert!(!mgr.is_ai_session(1));

        assert_eq!(
            stall_settle_target(&hooks, &mgr, None, 1, ELAPSED),
            Some("idle")
        );
    }

    /// Ctrl+D 与显式退出命令同样构成「触发过退出」。
    #[test]
    fn explicit_exit_paths_settle_to_idle() {
        for input in ["\x04", "/exit\r"] {
            let hooks = HookState::new();
            let mgr = SessionTracker::new();

            mgr.track_input(1, "claude\r");
            hooks.update(1, "ai-working".to_string());
            mgr.track_input(1, input);

            assert_eq!(
                stall_settle_target(&hooks, &mgr, None, 1, ELAPSED),
                Some("idle"),
                "退出方式 {:?} 未被确认",
                input
            );
        }
    }

    /// hook 事件会把误清的会话标记扶正（`mark_ai_session`）：
    /// 打断后 AI 其实没退，标记回来了 → 只降 ai-idle，不再判定为退出。
    #[test]
    fn hook_event_after_exit_trigger_downgrades_target_to_ai_idle() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string());
        mgr.track_input(1, "\x03");
        mgr.track_input(1, "\x03"); // 误判退出
        mgr.mark_ai_session(1, "claude"); // 后续 hook 事件证明它还活着
        hooks.update(1, "ai-working".to_string());

        assert_eq!(
            stall_settle_target(&hooks, &mgr, None, 1, ELAPSED),
            Some("ai-idle")
        );
    }

    /// 窗口未走完不动手：刚进 ai-working 的 pane 不算停摆。
    #[test]
    fn fresh_ai_working_is_not_settled() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string());

        assert_eq!(stall_settle_target(&hooks, &mgr, None, 1, NOT_ELAPSED), None);
    }

    /// 有近期输出不动手：真在干活的 TUI 一直在重绘，这是最主要的活体证据。
    #[test]
    fn recent_output_keeps_ai_working() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string());
        mgr.note_output_for_test(1);

        // 状态静置窗口已过，但输出窗口没过 → 不收敛
        assert_eq!(stall_settle_target(&hooks, &mgr, None, 1, NOT_ELAPSED), None);
    }

    /// Codex 的 PermissionRequest 映射为 ai-working 且点着黄灯：审批框弹出后
    /// 本就没有输出，兜底若插手会把 attention 一并抹掉（UI 按 cause 重算），
    /// 把"等你批准"变成"没在跑"。attention 类成因一律避让。
    #[test]
    fn attention_pane_is_exempt_from_stall() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "codex\r");
        hooks.update(1, "ai-working".to_string());

        for cause in ["PermissionRequest", "Elicitation", "StopFailure"] {
            assert_eq!(
                stall_settle_target(&hooks, &mgr, Some(cause), 1, ELAPSED),
                None,
                "cause={} 的 pane 不该被兜底改写",
                cause
            );
        }
        // 非 attention 成因（如工作中事件）不豁免
        assert_eq!(
            stall_settle_target(&hooks, &mgr, Some("PreToolUse"), 1, ELAPSED),
            Some("ai-idle")
        );
    }

    /// 只作用于 hook 已启用且正处于 ai-working 的 pane。
    #[test]
    fn stall_leaves_other_panes_alone() {
        let mgr = SessionTracker::new();
        mgr.track_input(1, "claude\r");

        // hook 从未启用（WSL/SSH/hook 关闭）：走轮询降级路径，不插手
        let bare = HookState::new();
        assert_eq!(stall_settle_target(&bare, &mgr, None, 1, ELAPSED), None);

        // 已在等用户 / 已退出：没什么可收敛的
        for status in ["ai-idle", "idle"] {
            let hooks = HookState::new();
            hooks.update(1, status.to_string());
            assert_eq!(stall_settle_target(&hooks, &mgr, None, 1, ELAPSED), None);
        }
    }

    /// 与 v0.9.3 删掉的旧兜底的分水岭：结论必须**落盘**。
    /// 落盘后判据不再成立，不会每轮重复触发；`resolve_status` 每轮读到同一个
    /// 收敛值，不随零星伪输出摆回 ai-working —— 没有摆动就没有假完成沿。
    #[test]
    fn stall_settle_is_latched_and_not_repeated() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string());
        let target = stall_settle_target(&hooks, &mgr, None, 1, ELAPSED).unwrap();

        hooks.update(1, target.to_string()); // settle_stalled_ai 的落盘动作
        assert_eq!(
            stall_settle_target(&hooks, &mgr, None, 1, ELAPSED),
            None,
            "已收敛的 pane 不该被反复改写"
        );

        // 落盘后即便伪输出继续零星抵达，多轮 resolve_status 也恒定
        mgr.note_output_for_test(1);
        let polls: Vec<String> = (0..5).map(|_| resolve_status(&hooks, &mgr, 1)).collect();
        assert!(
            polls.iter().all(|s| s == "ai-idle"),
            "收敛后状态应恒定，实测 {:?}",
            polls
        );
    }

    /// 收敛结果经 `resolve_status` 原样透出（hook 状态仍是唯一读取源）。
    #[test]
    fn settled_status_flows_through_resolve_status() {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        hooks.update(1, "ai-working".to_string());
        mgr.track_input(1, "\x04"); // Ctrl+D 触发退出
        let target = stall_settle_target(&hooks, &mgr, None, 1, ELAPSED).unwrap();
        hooks.update(1, target.to_string());

        assert_eq!(resolve_status(&hooks, &mgr, 1), "idle");
    }

    /// 兜底成因不得被 UI 当成「完成」或「待办」——与
    /// `utils/aiCompletion.ts` 的同名断言互为镜像。
    #[test]
    fn stall_causes_are_neither_completion_nor_attention() {
        for cause in [STALL_CAUSE, STALL_EXIT_CAUSE, QUIET_CAUSE] {
            assert_ne!(cause, "Stop", "兜底不得伪装成完成事件");
            assert!(
                !crate::hook_server::is_attention_cause(cause),
                "{} 不该点黄灯",
                cause
            );
        }
    }

    // ---- 没有 SessionEnd 的 agent 的退出兜底(exit_settle_due)----

    /// agy 跑完一轮停在 ai-idle 的 pane:hook 已启用、会话身份是 agy。
    fn agy_pane_at_idle() -> (HookState, SessionTracker) {
        let hooks = HookState::new();
        let mgr = SessionTracker::new();
        mgr.track_input(1, "agy\r");
        hooks.record_session(1, Some("agy".into()), "conv-1".into());
        hooks.update(1, "ai-idle".to_string()); // Stop(NO_TOOL_CALL)
        (hooks, mgr)
    }

    /// 主场景:agy 退出(Ctrl+D 两次)不发任何 hook,输入检测判了退出 + 双静默满窗口
    /// → 视同 SessionEnd,hook 状态清掉回落 idle。
    #[test]
    fn agy_exit_settles_to_idle_after_silence() {
        for exit in [&["\x04", "\x04"][..], &["/exit\r"], &["/quit\r"]] {
            let (hooks, mgr) = agy_pane_at_idle();
            for input in exit {
                mgr.track_input(1, input);
            }
            assert!(!mgr.is_ai_session(1), "{exit:?}");
            assert!(exit_settle_due(&hooks, &mgr, 1, ELAPSED), "{exit:?}");
        }
    }

    /// 单次 Ctrl+D 只是 agy 的提示,不是退出:不动。
    #[test]
    fn agy_single_ctrl_d_is_not_an_exit() {
        let (hooks, mgr) = agy_pane_at_idle();
        mgr.track_input(1, "\x04");
        assert!(!exit_settle_due(&hooks, &mgr, 1, ELAPSED));
    }

    /// 没触发过退出(agy 在等用户):不动 —— 哪怕 agy 空闲时完全不重绘、输出早就静默了。
    #[test]
    fn agy_idle_without_exit_trigger_is_left_alone() {
        let (hooks, mgr) = agy_pane_at_idle();
        assert!(!exit_settle_due(&hooks, &mgr, 1, ELAPSED));
    }

    /// 窗口内有输出(或状态刚变过):不动。
    #[test]
    fn agy_exit_waits_for_silence() {
        let (hooks, mgr) = agy_pane_at_idle();
        mgr.track_input(1, "/exit\r");
        mgr.note_output_for_test(1);
        assert!(
            !exit_settle_due(&hooks, &mgr, 1, NOT_ELAPSED),
            "输出窗口没过"
        );
        mgr.expire_output_for_test(1);
        assert!(
            !exit_settle_due(&hooks, &mgr, 1, NOT_ELAPSED),
            "状态静置窗口没过"
        );
    }

    /// 有 SessionEnd 的几家不走这条(等它们自己的 SessionEnd);没有会话身份的也不插手。
    #[test]
    fn agents_with_session_end_are_not_settled_by_exit_fallback() {
        for agent in ["claude-code", "codex", "grok", "omp", "pi"] {
            let hooks = HookState::new();
            let mgr = SessionTracker::new();
            hooks.record_session(1, Some(agent.into()), "sid".into());
            hooks.update(1, "ai-idle".to_string());
            assert!(!exit_settle_due(&hooks, &mgr, 1, ELAPSED), "{agent}");
        }
        let hooks = HookState::new();
        let mgr = SessionTracker::new();
        hooks.update(1, "ai-idle".to_string());
        assert!(!exit_settle_due(&hooks, &mgr, 1, ELAPSED), "无会话身份");
    }

    /// ai-working 时归原有的停摆兜底管(这条只认 ai-idle);停摆判出「已退出」时,
    /// 不发 SessionEnd 的 agent 同样按 SessionEnd 收尾:hook 状态整个清掉。
    #[test]
    fn agy_working_exit_goes_through_stall_fallback() {
        let (emitter, seen) = collecting_emitter();
        let (hooks, mgr) = agy_pane_at_idle();
        hooks.update(1, "ai-working".to_string());
        mgr.track_input(1, "\x04");
        mgr.track_input(1, "\x04");
        assert!(
            !exit_settle_due(&hooks, &mgr, 1, ELAPSED),
            "ai-working 不归这条管"
        );
        settle_stalled_ai(&hooks, &mgr, &emitter, 1, ELAPSED);
        assert!(
            !hooks.is_hook_enabled(1),
            "按 SessionEnd 收尾:hook 记录整个清掉"
        );
        assert_eq!(resolve_status(&hooks, &mgr, 1), "idle");
        assert_eq!(
            seen.lock().clone(),
            vec![change("idle", Some(STALL_EXIT_CAUSE))]
        );
        // 同一轮紧接着的退出兜底不会再发一次
        settle_exited_ai(&hooks, &mgr, &emitter, 1, ELAPSED);
        assert_eq!(seen.lock().len(), 1);
    }

    /// 对照组:有 SessionEnd 的 agent 停摆判出「已退出」时照旧只落一个 idle(等 SessionEnd)。
    #[test]
    fn claude_stall_exit_still_only_latches_idle() {
        let (emitter, _) = collecting_emitter();
        let hooks = HookState::new();
        let mgr = SessionTracker::new();
        mgr.track_input(1, "claude\r");
        hooks.record_session(1, Some("claude-code".into()), "sid".into());
        hooks.update(1, "ai-working".to_string());
        mgr.track_input(1, "\x04");
        settle_stalled_ai(&hooks, &mgr, &emitter, 1, ELAPSED);
        assert!(hooks.is_hook_enabled(1));
        assert_eq!(hooks.get_status(1).as_deref(), Some("idle"));
    }

    /// 落盘:发射侧清掉 hook 状态后闸 1 不再成立,不会重复触发;误判(agy 其实还活着)
    /// 由下一个 hook 事件扶正。
    #[test]
    fn agy_exit_settle_is_latched_and_correctable() {
        let (emitter, seen) = collecting_emitter();
        let (hooks, mgr) = agy_pane_at_idle();
        mgr.track_input(1, "/exit\r");

        settle_exited_ai(&hooks, &mgr, &emitter, 1, ELAPSED);
        settle_exited_ai(&hooks, &mgr, &emitter, 1, ELAPSED);
        assert!(!hooks.is_hook_enabled(1));
        assert!(
            hooks.session_of(1).is_none(),
            "会话身份随之清掉(同 SessionEnd)"
        );
        assert!(!exit_settle_due(&hooks, &mgr, 1, ELAPSED), "不该反复触发");
        let polls: Vec<String> = (0..5).map(|_| resolve_status(&hooks, &mgr, 1)).collect();
        assert!(polls.iter().all(|s| s == "idle"), "{polls:?}");
        assert_eq!(
            seen.lock().clone(),
            vec![change("idle", Some(STALL_EXIT_CAUSE))],
            "只发一次,且不是完成也不是黄灯"
        );

        // 误判:agy 其实没退,下一个 PreInvocation 把它扶回来
        mgr.mark_ai_session(1, "agy");
        hooks.update(1, "ai-working".to_string());
        assert_eq!(resolve_status(&hooks, &mgr, 1), "ai-working");
    }

    /// 生产窗口(10s)没走完时发射侧什么都不做。
    #[test]
    fn settle_exited_ai_is_noop_when_not_due() {
        let (emitter, seen) = collecting_emitter();
        let (hooks, mgr) = agy_pane_at_idle();
        mgr.track_input(1, "/exit\r");
        settle_exited_ai(&hooks, &mgr, &emitter, 1, AI_STALL_TIMEOUT); // 状态刚落
        assert!(hooks.is_hook_enabled(1));
        assert!(seen.lock().is_empty());
    }

    // ---- StatusSink 注入(替代原 Tauri emit) ----

    /// 去重表的语义必须原样保留:状态相同 + 无成因的重发被吞、attention 成因
    /// 每次都放行、状态一变就放行。这条与传输层无关——它防的是迟到 hook 事件
    /// 推错状态后 monitor 的纠正被吞掉。
    #[test]
    fn sink_receives_deduplicated_changes() {
        let seen: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        let emitter = StatusEmitter::new(Arc::new(move |c: StatusChange| {
            sink_seen.lock().push((c.status, c.cause));
        }));

        emitter.emit_if_changed(1, "ai-working", None, None);
        emitter.emit_if_changed(1, "ai-working", None, None); // 同状态无成因 → 吞
        emitter.emit_if_changed(1, "ai-working", Some("PermissionRequest"), None);
        emitter.emit_if_changed(1, "ai-working", Some("PermissionRequest"), None); // attention → 放行
        emitter.emit_if_changed(1, "ai-working", Some("PreToolUse"), None);
        emitter.emit_if_changed(1, "ai-working", Some("PreToolUse"), None); // 同成因 → 吞
        emitter.emit_if_changed(1, "ai-idle", Some("Stop"), None);

        let got = seen.lock().clone();
        assert_eq!(
            got,
            vec![
                ("ai-working".to_string(), None),
                ("ai-working".to_string(), Some("PermissionRequest".into())),
                ("ai-working".to_string(), Some("PermissionRequest".into())),
                ("ai-working".to_string(), Some("PreToolUse".into())),
                ("ai-idle".to_string(), Some("Stop".into())),
            ]
        );
    }

    /// pane 关闭后去重记录要清掉,否则同 id 复用时新状态会被旧记录吞掉。
    #[test]
    fn retain_drops_dead_panes() {
        let emitter = StatusEmitter::new(Arc::new(|_: StatusChange| {}));
        emitter.emit_if_changed(1, "ai-idle", Some("Stop"), None);
        assert_eq!(emitter.last_cause(1).as_deref(), Some("Stop"));
        assert_eq!(emitter.last_status(1).as_deref(), Some("ai-idle"));
        emitter.retain(&[2]);
        assert_eq!(emitter.last_cause(1), None);
        assert_eq!(emitter.last_status(1), None);
    }

    // ---- 降级路径的回合闩(fallback_edge_cause)----

    type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

    fn collecting_emitter() -> (StatusEmitter, Seen) {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        let emitter = StatusEmitter::new(Arc::new(move |c: StatusChange| {
            sink_seen.lock().push((c.status, c.cause));
        }));
        (emitter, seen)
    }

    fn change(status: &str, cause: Option<&str>) -> (String, Option<String>) {
        (status.to_string(), cause.map(str::to_string))
    }

    /// 无 hook 的 pane:只有用户提交过的那一回合,下降沿才按完成(不带成因)发;
    /// 没人提交过的下降沿(启动 banner、空闲期零星重绘)一律带 `Quiet` ——
    /// 回合闩取走即清,同一回合的第二个下降沿也是 `Quiet`。
    #[test]
    fn fallback_only_reports_completion_once_per_submitted_turn() {
        let (emitter, seen) = collecting_emitter();
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        poll_pane(&hooks, &mgr, &emitter, 1); // 进会话:ai-idle
        mgr.note_output_for_test(1); // 启动 banner
        poll_pane(&hooks, &mgr, &emitter, 1);
        mgr.expire_output_for_test(1);
        poll_pane(&hooks, &mgr, &emitter, 1); // 没人提交过 → Quiet

        mgr.track_input(1, "fix the bug\r"); // 开一个回合
        mgr.note_output_for_test(1);
        poll_pane(&hooks, &mgr, &emitter, 1);
        mgr.expire_output_for_test(1);
        poll_pane(&hooks, &mgr, &emitter, 1); // 这一回合的收尾 → 完成
        poll_pane(&hooks, &mgr, &emitter, 1); // 静置:同状态无成因,不重发

        mgr.note_output_for_test(1); // 空闲期的零星重绘
        poll_pane(&hooks, &mgr, &emitter, 1);
        mgr.expire_output_for_test(1);
        poll_pane(&hooks, &mgr, &emitter, 1); // 闩已取走 → Quiet,不再播报

        assert_eq!(
            seen.lock().clone(),
            vec![
                change("ai-idle", None),
                change("ai-working", None),
                change("ai-idle", Some(QUIET_CAUSE)),
                change("ai-working", None),
                change("ai-idle", None),
                change("ai-working", None),
                change("ai-idle", Some(QUIET_CAUSE)),
            ]
        );
    }

    /// 回合中途被打断(裸 Esc / Ctrl+C):这一回合不算做完,收尾的下降沿带 `Quiet`。
    #[test]
    fn fallback_interrupted_turn_is_not_a_completion() {
        let (emitter, seen) = collecting_emitter();
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "codex\r");
        mgr.track_input(1, "run the tests\r");
        mgr.note_output_for_test(1);
        poll_pane(&hooks, &mgr, &emitter, 1);
        mgr.track_input(1, "\x1b"); // 打断
        mgr.expire_output_for_test(1);
        poll_pane(&hooks, &mgr, &emitter, 1);

        assert_eq!(
            seen.lock().last().cloned(),
            Some(change("ai-idle", Some(QUIET_CAUSE)))
        );
    }

    /// hook 已启用的 pane 不走回合闩:下降沿由 hook 事件(Stop)说了算,
    /// monitor 这一路照旧不带成因、也不去动闩。
    #[test]
    fn hook_panes_are_untouched_by_the_turn_latch() {
        let (emitter, seen) = collecting_emitter();
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "claude\r");
        mgr.track_input(1, "fix the bug\r");
        hooks.update(1, "ai-working".to_string());
        poll_pane(&hooks, &mgr, &emitter, 1);
        hooks.update(1, "ai-idle".to_string());
        poll_pane(&hooks, &mgr, &emitter, 1);

        assert_eq!(
            seen.lock().clone(),
            vec![change("ai-working", None), change("ai-idle", None)]
        );
        assert!(mgr.is_turn_armed(1), "hook pane 的闩原样留着,monitor 不取");
    }

    /// 仅靠 OSC 7501（未开 hook / WSL / SSH，没有 hook `session_id`）的 agy pane，
    /// 退出后同样受 10s 退出兜底覆盖，不会永久卡在 ai-idle。
    #[test]
    fn osc_only_agy_pane_settles_to_idle_after_exit() {
        let (emitter, seen) = collecting_emitter();
        let hooks = HookState::new();
        let mgr = SessionTracker::new();

        mgr.track_input(1, "agy\r");
        crate::hook_server::observe_osc_status(
            &hooks,
            &emitter,
            &mgr,
            1,
            crate::hook_server::OscStatus {
                state: crate::hook_server::OscProgramState::Done,
                kind: None,
                app: Some("antigravity".into()),
                id: None,
                msg: None,
            },
        );
        assert!(hooks.session_of(1).is_none(), "OSC 不伪造 session_id");
        assert_eq!(hooks.agent_of(1).as_deref(), Some("agy"));

        mgr.track_input(1, "/exit\r");
        assert!(exit_settle_due(&hooks, &mgr, 1, ELAPSED));
        settle_exited_ai(&hooks, &mgr, &emitter, 1, ELAPSED);

        assert!(!hooks.is_hook_enabled(1));
        assert!(hooks.agent_of(1).is_none());
        assert_eq!(
            seen.lock().last().cloned(),
            Some(change("idle", Some(STALL_EXIT_CAUSE)))
        );
    }
}
