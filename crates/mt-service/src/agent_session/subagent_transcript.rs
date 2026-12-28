//! 终端里 Claude 会话派出去的子代理：把它自己的记录文件边长边读成一份 [`AgentThreadState`]，
//! 交给原生会话视图**只读**地画（与 GUI 会话同一套时间线）。
//!
//! 记录是 Claude 写在盘上的 `{主会话记录}/subagents/agent-<id>.jsonl`，一行一条、只往后追加。
//! 内容块与 stream-json 同形，解析走 [`ClaudeStreamParser`]、归约走 `reduce_event`，这里只管
//! 「一行该怎么算」：
//!
//! - 第一条普通用户消息是派它时写的说明，开一个回合；主会话中途发来的话是一条消息，插在回合
//!   中间。它答完之后再收到话（主会话把它续了起来）就另开一个回合；
//! - `[Request interrupted by user…]` 收成「中断」、API 错误那条收成「失败」，都不当消息画；
//! - 它自己又在后台派出去的子代理，回答随任务通知到，并回派它的那一行；
//! - 系统提醒、压缩摘要、别的任务通知这些写给模型看的不画；
//! - 回合什么时候结束以名册的阶段为准（[`TranscriptGoal::phase`]，hook 报的），记录里没有。
//!
//! **不进 [`AgentSessionManager`](super::AgentSessionManager)**：那边的会话会落库、进移动端快照、
//! 参与完成提醒，而这份东西随时能从盘上重读、主会话结束就没用了。
//!
//! 句柄一丢就停止读取。每次只读新增的部分；一行几十 KB 的附件与 API 请求存档占了文件的大半，
//! 按行首就跳过，不解析。

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mt_ai::SubagentPhase;
use mt_app_core::agent_session::{
    AgentDriverKind, AgentErrorInfo, AgentSessionId, AgentThreadState, ComposerSubmission,
    DriverEvent, TimelineItem, TurnOutcome, reduce_event,
};
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use tokio::sync::{Notify, watch};

use super::claude::{ClaudeStreamParser, claude_compaction_notice};

/// 在跑时多久看一次文件长没长。
const LIVE_POLL: Duration = Duration::from_millis(400);
/// 结束之后再照常看这么多轮（最后几行可能晚于 `SubagentStop` 落盘），之后只在被叫醒时才看。
const TAIL_ROUNDS: u32 = 10;
/// 文件不在时，每隔几轮去别的会话桶里找一遍。
const SEARCH_ROUNDS: u32 = 5;
const READ_CHUNK: usize = 256 * 1024;
/// 超过这么长的一行不要了（正常最长 1 MB 出头，图片会更长）。
const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;

/// 主会话中途发话时 Claude 给原文套的壳（写给模型看的），显示时剥掉。
const COORDINATOR_PREFIX: &str = "The coordinator sent a message while you were working:";
const COORDINATOR_SUFFIX: &str = "Address this before completing your current task.";

/// 名册里说的：记录在哪、它走到哪一步了。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptGoal {
    pub path: Option<PathBuf>,
    pub phase: SubagentPhase,
}

struct Shared {
    state: RwLock<AgentThreadState>,
    revision: watch::Sender<u64>,
    goal: Mutex<TranscriptGoal>,
    /// 找过了，没有这份记录（`--no-session-persistence`、被清理掉了）。
    missing: AtomicBool,
}

/// 一份子代理记录的实况句柄。
pub struct SubagentTranscript {
    shared: Arc<Shared>,
    wake: Arc<Notify>,
    task: tokio::task::AbortHandle,
}

impl Drop for SubagentTranscript {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 等内容变化用的凭据；不持有 [`SubagentTranscript`]，视图没了读取照样会停。
pub struct TranscriptWatch(watch::Receiver<u64>);

impl TranscriptWatch {
    /// 等到内容又变了；读的那头没了返回 `false`。
    pub async fn changed(&mut self) -> bool {
        self.0.changed().await.is_ok()
    }
}

impl SubagentTranscript {
    /// 开始读。`id` 是视图用的会话标识，`title` 是页签上的名字。
    pub fn open(
        id: AgentSessionId,
        project_id: String,
        cwd: PathBuf,
        title: String,
        goal: TranscriptGoal,
    ) -> Arc<Self> {
        let shared = Arc::new(Shared::new(id, project_id, cwd, title, goal));
        let wake = Arc::new(Notify::new());
        let task = crate::terminal_session::runtime_handle()
            .spawn(follow(Arc::downgrade(&shared), Arc::clone(&wake)))
            .abort_handle();
        Arc::new(Self { shared, wake, task })
    }

    pub fn snapshot(&self) -> AgentThreadState {
        self.shared.state.read().clone()
    }

    /// 内容版本号，变了才需要重画。
    pub fn revision(&self) -> u64 {
        *self.shared.revision.borrow()
    }

    pub fn watch(&self) -> TranscriptWatch {
        TranscriptWatch(self.shared.revision.subscribe())
    }

    /// 盘上没有这份记录。
    pub fn is_missing(&self) -> bool {
        self.shared.missing.load(Ordering::Acquire)
    }

    pub fn phase(&self) -> SubagentPhase {
        self.shared.goal.lock().phase
    }

    /// 名册变了：换阶段 / 记录搬家 / 名字补上了。
    pub fn update(&self, goal: TranscriptGoal, title: &str) {
        let goal_changed = {
            let mut current = self.shared.goal.lock();
            let changed = *current != goal;
            *current = goal;
            changed
        };
        let renamed = {
            let mut st = self.shared.state.write();
            let renamed = st.title != title;
            if renamed {
                st.title = title.to_string();
            }
            renamed
        };
        if goal_changed || renamed {
            // 阶段本身就要画出来（等批准那句提示），不等读完下一轮
            self.shared.bump();
            self.wake.notify_one();
        }
    }
}

impl Shared {
    fn new(
        id: AgentSessionId,
        project_id: String,
        cwd: PathBuf,
        title: String,
        goal: TranscriptGoal,
    ) -> Self {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut state = AgentThreadState::new(
            id,
            project_id,
            AgentDriverKind::ClaudeStream,
            cwd,
            None,
            now_ms,
        );
        state.title = title;
        // 名字由名册定，不按第一条消息起
        state.custom_title = true;
        Self {
            state: RwLock::new(state),
            revision: watch::Sender::new(1),
            goal: Mutex::new(goal),
            missing: AtomicBool::new(false),
        }
    }

    fn bump(&self) {
        self.revision.send_modify(|rev| *rev += 1);
    }
}

/// 读取循环。只拿弱引用：句柄丢掉之后哪怕没来得及 abort，下一轮也自己退。
async fn follow(shared: std::sync::Weak<Shared>, wake: Arc<Notify>) {
    let mut ingest = Ingest::default();
    let mut rounds_after_end = 0u32;
    loop {
        let live = {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let goal = shared.goal.lock().clone();
            let live = goal.phase.is_live();
            let Ok(next) = tokio::task::spawn_blocking(move || {
                ingest.pull(&shared, &goal);
                ingest
            })
            .await
            else {
                return;
            };
            ingest = next;
            live
        };
        rounds_after_end = if live { 0 } else { rounds_after_end + 1 };
        if rounds_after_end > TAIL_ROUNDS {
            wake.notified().await;
            continue;
        }
        tokio::select! {
            () = tokio::time::sleep(LIVE_POLL) => {}
            () = wake.notified() => {}
        }
    }
}

/// 一行记录算出来的一步。
enum Step {
    Event(Box<DriverEvent>),
    /// 回合中间插进来的一条消息。
    Message {
        id: String,
        text: String,
    },
    Model(String),
}

impl From<DriverEvent> for Step {
    fn from(event: DriverEvent) -> Self {
        Self::Event(Box::new(event))
    }
}

/// 读到哪了、当前回合的样子。
#[derive(Default)]
struct Ingest {
    path: Option<PathBuf>,
    offset: u64,
    /// 还没读到换行的半行。
    partial: Vec<u8>,
    /// 正丢弃一条超长的行，直到它的换行为止。
    skipping_line: bool,
    missing_rounds: u32,
    parser: ClaudeStreamParser,
    turn_open: bool,
    /// 上一条助手消息说「答完了」：之后再来的话算续跑，另开一个回合。
    answered: bool,
    last_ms: i64,
}

impl Ingest {
    /// 读一轮：把新增的行归约进状态，读到头之后按阶段收尾。有变化就推进版本号。
    fn pull(&mut self, shared: &Shared, goal: &TranscriptGoal) {
        let mut changed = false;
        let mut steps = Vec::new();
        match self.open_file(goal.path.as_deref()) {
            Some((mut file, len)) => {
                changed |= shared.missing.swap(false, Ordering::AcqRel);
                self.missing_rounds = 0;
                if len < self.offset {
                    // 变短 = 被整份重写过：从头来
                    self.restart(shared);
                    changed = true;
                }
                if len > self.offset && file.seek(SeekFrom::Start(self.offset)).is_ok() {
                    let mut buf = vec![0u8; READ_CHUNK];
                    while let Ok(n) = file.read(&mut buf)
                        && n > 0
                    {
                        self.offset += n as u64;
                        self.feed(&buf[..n], &mut steps);
                        changed |= apply(shared, &mut steps);
                    }
                }
            }
            None => {
                self.missing_rounds = self.missing_rounds.saturating_add(1);
                // 刚开跑那一下文件还没建出来，不算没有
                if !goal.phase.is_live() || self.missing_rounds > SEARCH_ROUNDS * 4 {
                    changed |= !shared.missing.swap(true, Ordering::AcqRel);
                }
            }
        }
        if !goal.phase.is_live() && self.turn_open {
            let outcome = match goal.phase {
                SubagentPhase::Stopped => TurnOutcome::Interrupted,
                SubagentPhase::Failed => TurnOutcome::Failed,
                _ => TurnOutcome::Completed,
            };
            self.close_turn(outcome, None, &mut steps);
            changed |= apply(shared, &mut steps);
        }
        if changed {
            shared.bump();
        }
    }

    /// 打开记录。名册给的位置上没有，就去别的会话桶里找（主会话进出 worktree 时 Claude 会把
    /// 会话记录整个搬到另一个桶）。
    fn open_file(&mut self, wanted: Option<&Path>) -> Option<(std::fs::File, u64)> {
        let wanted = wanted?;
        let open = |path: &Path| {
            let file = std::fs::File::open(path).ok()?;
            let len = file.metadata().ok()?.len();
            Some((file, len))
        };
        if let Some(found) = open(wanted) {
            self.path = Some(wanted.to_path_buf());
            return Some(found);
        }
        if let Some(found) = self.path.as_deref().filter(|p| *p != wanted).and_then(open) {
            return Some(found);
        }
        if !self.missing_rounds.is_multiple_of(SEARCH_ROUNDS) {
            return None;
        }
        let moved = find_in_other_buckets(wanted)?;
        let found = open(&moved)?;
        self.path = Some(moved);
        Some(found)
    }

    fn restart(&mut self, shared: &Shared) {
        *self = Self {
            path: self.path.take(),
            ..Self::default()
        };
        let mut st = shared.state.write();
        let mut fresh = AgentThreadState::new(
            st.id.clone(),
            st.project_id.clone(),
            st.driver,
            st.cwd.clone(),
            None,
            st.created_at_ms,
        );
        fresh.title = std::mem::take(&mut st.title);
        fresh.custom_title = true;
        *st = fresh;
    }

    /// 切行。半行留到下一次；超长的行整条丢掉。
    fn feed(&mut self, mut chunk: &[u8], steps: &mut Vec<Step>) {
        while let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
            let (head, rest) = chunk.split_at(nl);
            chunk = &rest[1..];
            if std::mem::take(&mut self.skipping_line) {
                continue;
            }
            if self.partial.is_empty() {
                self.line(head, steps);
            } else {
                self.partial.extend_from_slice(head);
                let line = std::mem::take(&mut self.partial);
                self.line(&line, steps);
            }
        }
        if self.skipping_line {
            return;
        }
        self.partial.extend_from_slice(chunk);
        if self.partial.len() > MAX_LINE_BYTES {
            self.partial = Vec::new();
            self.skipping_line = true;
        }
    }

    fn line(&mut self, line: &[u8], steps: &mut Vec<Step>) {
        if !worth_parsing(line) {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if let Some(ms) = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        {
            // 行与行之间的时间戳偶有倒挂，耗时不能算成负的
            self.last_ms = self.last_ms.max(ms.timestamp_millis());
        }
        self.parser.clock_ms = Some(self.last_ms);
        match v.get("type").and_then(Value::as_str) {
            Some("user") => self.user_line(&v, steps),
            Some("assistant") => self.assistant_line(&v, steps),
            Some("attachment") => {
                let att = &v["attachment"];
                if let Some(text) = att.get("prompt").and_then(Value::as_str) {
                    match origin_kind(att) {
                        Some(COORDINATOR) => self.message(line_id(&v), text, steps),
                        Some(TASK_NOTIFICATION) => self.task_notification(text, steps),
                        _ => {}
                    }
                }
            }
            Some("system")
                if v.get("subtype").and_then(Value::as_str) == Some("compact_boundary") =>
            {
                steps.push(claude_compaction_notice(&v).into());
            }
            _ => {}
        }
    }

    fn user_line(&mut self, v: &Value, steps: &mut Vec<Step>) {
        let truthy = |key: &str| v.get(key).and_then(Value::as_bool) == Some(true);
        let origin = origin_kind(v);
        let content = v.get("message").and_then(|m| m.get("content"));
        if origin == Some(TASK_NOTIFICATION) {
            if let Some(text) = content.and_then(Value::as_str) {
                self.task_notification(text, steps);
            }
            return;
        }
        // 写给模型看的：压缩后的摘要、系统提醒。主会话发来的话也标着 isMeta，要留下
        if truthy("isCompactSummary")
            || truthy("isVisibleInTranscriptOnly")
            || (truthy("isMeta") && origin != Some(COORDINATOR))
        {
            return;
        }
        match content {
            Some(Value::String(text)) => self.message(line_id(v), text, steps),
            Some(Value::Array(blocks)) => {
                let stopped =
                    v.get("toolCallEnded").and_then(Value::as_str) == Some("stopped_during_run");
                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("tool_result") => {
                            let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
                                continue;
                            };
                            let events = self.parser.on_tool_result(
                                id,
                                block,
                                v.get("toolUseResult"),
                                stopped,
                                self.last_ms,
                            );
                            steps.extend(events.into_iter().map(Step::from));
                            self.answered = false;
                        }
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                self.message(line_id(v), text, steps);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// 任务通知：跑完的若是它自己在后台派出去的子代理，把回答与耗时并回那一行（发起时那行只有
    /// 一句回执，不并就一直显示在跑）。后台命令等别的任务 parser 认得出不是，什么都不发。
    fn task_notification(&mut self, text: &str, steps: &mut Vec<Step>) {
        let Some(tool_use_id) = tag_body(text, "tool-use-id") else {
            return;
        };
        let duration_ms = tag_body(text, "duration_ms").and_then(|v| v.parse::<u64>().ok());
        let frame = serde_json::json!({
            "tool_use_id": tool_use_id,
            "status": tag_body(text, "status"),
            "summary": tag_body(text, "result").or_else(|| tag_body(text, "summary")),
            "usage": {"duration_ms": duration_ms},
        });
        steps.extend(self.parser.on_task_notification(&frame).map(Step::from));
    }

    /// 一段发给子代理的话。
    fn message(&mut self, id: String, text: &str, steps: &mut Vec<Step>) {
        if mt_ai::subagents::is_interrupt_marker(text) {
            self.close_turn(TurnOutcome::Interrupted, None, steps);
            return;
        }
        let text = unwrap_coordinator_message(text);
        if text.is_empty() {
            return;
        }
        if self.turn_open && !self.answered {
            steps.push(Step::Message {
                id: format!("user-{id}"),
                text: text.to_string(),
            });
            return;
        }
        self.close_turn(TurnOutcome::Completed, None, steps);
        self.parser.reset_for_next_turn();
        self.turn_open = true;
        self.answered = false;
        steps.push(Step::from(DriverEvent::TurnStarted {
            turn_id: id,
            user_submission: Some(ComposerSubmission {
                text: text.to_string(),
                ..Default::default()
            }),
            now_ms: self.last_ms,
        }));
    }

    fn assistant_line(&mut self, v: &Value, steps: &mut Vec<Step>) {
        let message = &v["message"];
        let blocks = message
            .get("content")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true) {
            let text = blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            let error = AgentErrorInfo {
                code: v
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("api_error")
                    .to_string(),
                message: text,
                // 登录是主会话的事，只读页签里不出登录卡
                auth_required: false,
            };
            self.close_turn(TurnOutcome::Failed, Some(error), steps);
            return;
        }
        if let Some(model) = message.get("model").and_then(Value::as_str)
            && !model.is_empty()
            && model != "<synthetic>"
        {
            steps.push(Step::Model(model.to_string()));
        }
        // 记录是一块一行，思考时长写在行上（stream-json 里靠流式计时，这里没有）
        let thinking_ms = v.get("thinkingDurationMs").and_then(Value::as_u64);
        for event in self.parser.on_assistant_blocks(blocks, None) {
            steps.push(Step::from(match event {
                DriverEvent::ThinkingFinished {
                    item_id,
                    duration_ms: None,
                } => DriverEvent::ThinkingFinished {
                    item_id,
                    duration_ms: thinking_ms,
                },
                other => other,
            }));
        }
        self.answered = message.get("stop_reason").and_then(Value::as_str) == Some("end_turn");
    }

    fn close_turn(
        &mut self,
        outcome: TurnOutcome,
        error: Option<AgentErrorInfo>,
        steps: &mut Vec<Step>,
    ) {
        if !std::mem::take(&mut self.turn_open) {
            return;
        }
        self.answered = false;
        steps.push(Step::from(DriverEvent::TurnCompleted {
            outcome,
            error,
            cost_usd: None,
            now_ms: self.last_ms,
        }));
    }
}

fn apply(shared: &Shared, steps: &mut Vec<Step>) -> bool {
    if steps.is_empty() {
        return false;
    }
    let mut st = shared.state.write();
    for step in steps.drain(..) {
        match step {
            Step::Event(event) => {
                let turn_ended = matches!(*event, DriverEvent::TurnCompleted { .. });
                reduce_event(&mut st, *event);
                if turn_ended {
                    // 出错的通知上会带「重试 / 继续」：这里只能看，点了没处可去
                    let items = st.turns.last_mut().map(|t| t.items.as_mut_slice());
                    for item in items.unwrap_or_default() {
                        if let TimelineItem::SystemNotice { action, .. } = item {
                            *action = None;
                        }
                    }
                }
            }
            Step::Message { id, text } => {
                if let Some(turn) = st.turns.last_mut() {
                    turn.items.push(TimelineItem::UserMessage {
                        id,
                        text,
                        attachments: Vec::new(),
                        reply_to: None,
                    });
                }
            }
            Step::Model(model) => st.model = Some(model),
        }
    }
    true
}

/// 按行首判断这一行要不要解析：API 请求存档与绝大多数附件行又长又用不上。
fn worth_parsing(line: &[u8]) -> bool {
    if line.starts_with(br#"{"type":"api-request"#) {
        return false;
    }
    let head = &line[..line.len().min(512)];
    let marker = br#""attachment":{"type":""#;
    match head.windows(marker.len()).position(|w| w == marker) {
        Some(at) => head[at + marker.len()..].starts_with(b"queued_command"),
        None => !line.is_empty(),
    }
}

/// 主会话发给子代理的话。
const COORDINATOR: &str = "coordinator";
/// 它自己起的后台任务（命令、子代理……）有了结果。
const TASK_NOTIFICATION: &str = "task-notification";

/// 一段插进来的话是谁发的。除了上面两种还有用户原话的抄送等，都是写给模型看的。
fn origin_kind(v: &Value) -> Option<&str> {
    v.get("origin")?.get("kind")?.as_str()
}

/// 任务通知里某个标签的内容。回答正文里可能也写着同名标签，所以收尾标签取最后一个。
fn tag_body<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = text.find(&open)? + open.len();
    let body = &text[start..];
    let body = &body[..body.rfind(&format!("</{tag}>"))?];
    Some(body.trim()).filter(|b| !b.is_empty())
}

fn line_id(v: &Value) -> String {
    v.get("uuid")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
}

fn unwrap_coordinator_message(text: &str) -> &str {
    let text = text.trim();
    match text.strip_prefix(COORDINATOR_PREFIX) {
        Some(body) => body
            .trim_end()
            .strip_suffix(COORDINATOR_SUFFIX)
            .unwrap_or(body)
            .trim(),
        None => text,
    }
}

/// `{projects}/{桶}/{会话}/subagents/agent-x.jsonl` 不在了：同一个会话在别的桶里有没有。
fn find_in_other_buckets(wanted: &Path) -> Option<PathBuf> {
    let file = wanted.file_name()?;
    let subagents = wanted.parent()?;
    let session = subagents.parent()?;
    let projects = session.parent()?.parent()?;
    let tail = Path::new(session.file_name()?)
        .join(subagents.file_name()?)
        .join(file);
    std::fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|bucket| bucket.path().join(&tail))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::agent_session::{AgentRunStatus, NoticeKind, ToolStatus, TurnStatus};
    use std::io::Write as _;

    /// `{projects}/{桶}/{会话}/subagents/agent-a1.jsonl` 的假目录。
    struct Fixture {
        projects: PathBuf,
        shared: Arc<Shared>,
        ingest: Ingest,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.projects);
        }
    }

    fn projects_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mt-subagent-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn transcript_in(projects: &Path, bucket: &str) -> PathBuf {
        let dir = projects.join(bucket).join("sess/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("agent-a1.jsonl")
    }

    fn append(path: &Path, raw: &str) {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap()
            .write_all(raw.as_bytes())
            .unwrap();
    }

    fn session_id() -> AgentSessionId {
        AgentSessionId("subagent:7:a1".into())
    }

    fn goal(path: &Path, phase: SubagentPhase) -> TranscriptGoal {
        TranscriptGoal {
            path: Some(path.to_path_buf()),
            phase,
        }
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let projects = projects_dir(tag);
            let path = transcript_in(&projects, "bucket");
            Self {
                shared: Arc::new(Shared::new(
                    session_id(),
                    "w".into(),
                    "/work".into(),
                    "实现登录页".into(),
                    goal(&path, SubagentPhase::Running),
                )),
                projects,
                ingest: Ingest::default(),
            }
        }

        fn path(&self) -> PathBuf {
            transcript_in(&self.projects, "bucket")
        }

        fn append(&self, lines: &[String]) {
            append(&self.path(), &(lines.join("\n") + "\n"));
        }

        fn pull(&mut self, phase: SubagentPhase) -> AgentThreadState {
            let goal = goal(&self.path(), phase);
            self.ingest.pull(&self.shared, &goal);
            self.shared.state.read().clone()
        }
    }

    fn line(kind: &str, sec: u32, extra: Value) -> String {
        let mut v = serde_json::json!({
            "parentUuid": null, "isSidechain": true, "agentId": "a1",
            "type": kind, "uuid": format!("u-{kind}-{sec}"),
            "timestamp": format!("2026-12-28T06:00:{sec:02}.000Z"),
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v.to_string()
    }

    fn prompt(sec: u32, text: &str) -> String {
        line(
            "user",
            sec,
            serde_json::json!({"message": {"role": "user", "content": text}}),
        )
    }

    fn says(sec: u32, text: &str, stop: &str) -> String {
        line(
            "assistant",
            sec,
            serde_json::json!({"message": {"model": "claude-opus-5-6", "stop_reason": stop,
                "content": [{"type": "text", "text": text}]}}),
        )
    }

    fn runs(sec: u32, id: &str, command: &str) -> String {
        line(
            "assistant",
            sec,
            serde_json::json!({"message": {"model": "claude-opus-5-6", "stop_reason": "tool_use",
                "content": [{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": command}}]}}),
        )
    }

    fn result(sec: u32, id: &str, text: &str, extra: Value) -> String {
        let mut v = serde_json::json!({"message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": id, "content": text}]}});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        line("user", sec, v)
    }

    fn texts(st: &AgentThreadState) -> Vec<String> {
        st.turns
            .iter()
            .flat_map(|t| &t.items)
            .map(|item| match item {
                TimelineItem::UserMessage { text, .. } => format!("user:{text}"),
                TimelineItem::AssistantText { markdown, .. } => format!("say:{markdown}"),
                TimelineItem::ToolCall {
                    summary, status, ..
                } => format!("tool:{summary}:{status:?}"),
                TimelineItem::Thinking { text, .. } => format!("think:{text}"),
                TimelineItem::SystemNotice { notice_kind, .. } => format!("notice:{notice_kind:?}"),
                TimelineItem::Plan { steps, .. } => format!("plan:{}", steps.len()),
            })
            .collect()
    }

    #[test]
    fn transcript_grows_into_a_turn_and_settles_with_the_roster() {
        let mut fx = Fixture::new("grow");
        fx.append(&[
            prompt(0, "把登录页做出来"),
            // 又长又用不上的两类：不解析
            r#"{"type":"api-request-blob","sessionId":"s","message":{}}"#.into(),
            line("attachment", 1, serde_json::json!({})).replace(
                r#""agentId":"a1""#,
                r#""agentId":"a1","attachment":{"type":"skill_listing","content":"x"}"#,
            ),
            line(
                "assistant",
                2,
                serde_json::json!({"thinkingDurationMs": 1500, "message": {"stop_reason": "tool_use",
                    "content": [{"type": "thinking", "thinking": "先看看目录"}]}}),
            ),
            runs(3, "t1", "ls src"),
        ]);
        let st = fx.pull(SubagentPhase::Running);
        assert_eq!(
            texts(&st),
            [
                "user:把登录页做出来",
                "think:先看看目录",
                "tool:ls src:Running"
            ]
        );
        assert_eq!(st.status, AgentRunStatus::Working);
        assert_eq!(st.title, "实现登录页", "名字由名册定，不按第一条消息起");
        assert_eq!(st.model.as_deref(), Some("claude-opus-5-6"));
        assert!(matches!(
            st.turns[0].items[1],
            TimelineItem::Thinking {
                duration_ms: Some(1500),
                ..
            }
        ));

        // 没有新内容就不推进版本号
        let rev = *fx.shared.revision.borrow();
        fx.pull(SubagentPhase::Running);
        assert_eq!(*fx.shared.revision.borrow(), rev);

        // 写到一半的行留到写完
        let answer = says(9, "做完了", "end_turn");
        let (head, tail) = answer.split_at(40);
        fx.append(&[result(7, "t1", "main.rs", serde_json::json!({}))]);
        append(&fx.path(), head);
        let st = fx.pull(SubagentPhase::Running);
        assert_eq!(texts(&st)[2], "tool:ls src:Completed");
        assert_eq!(st.turns[0].items.len(), 3);
        append(&fx.path(), &format!("{tail}\n"));
        let st = fx.pull(SubagentPhase::Running);
        assert_eq!(texts(&st)[3], "say:做完了");
        assert_eq!(st.turns[0].status, TurnStatus::InProgress, "结束以名册为准");
        let st = fx.pull(SubagentPhase::Done);
        assert_eq!(st.turns[0].status, TurnStatus::Completed);
        assert_eq!(st.status, AgentRunStatus::Idle);
        let turn = &st.turns[0];
        assert_eq!(turn.completed_at_ms.unwrap() - turn.started_at_ms, 9_000);
        assert!(matches!(
            turn.items[2],
            TimelineItem::ToolCall {
                duration_ms: Some(4_000),
                ..
            }
        ));
    }

    #[test]
    fn coordinator_messages_join_the_turn_or_open_the_next_one() {
        let mut fx = Fixture::new("coordinator");
        let queued = |sec: u32, kind: &str, text: &str| {
            line("attachment", sec, serde_json::json!({})).replace(
                r#""agentId":"a1""#,
                &format!(
                    r#""agentId":"a1","attachment":{{"type":"queued_command","prompt":"{text}","origin":{{"kind":"{kind}"}}}}"#
                ),
            )
        };
        let coordinator = |sec: u32, text: &str| {
            line(
                "user",
                sec,
                serde_json::json!({"isMeta": true, "origin": {"kind": "coordinator"},
                    "message": {"role": "user", "content": format!(
                        "{COORDINATOR_PREFIX}\n{text}\n\n{COORDINATOR_SUFFIX}")}}),
            )
        };
        fx.append(&[
            prompt(0, "修测试"),
            runs(1, "t1", "cargo test"),
            queued(2, "coordinator", "先别动 CI"),
            queued(2, "task-notification", "后台任务完成"),
            queued(2, "unclassified", "用户原话抄送"),
            result(3, "t1", "ok", serde_json::json!({})),
            line(
                "user",
                4,
                serde_json::json!({"isMeta": true, "message": {"content": "系统提醒"}}),
            ),
            line(
                "user",
                4,
                serde_json::json!({"isCompactSummary": true, "message": {"content": "压缩摘要"}}),
            ),
            says(5, "修好了", "end_turn"),
        ]);
        let st = fx.pull(SubagentPhase::Done);
        assert_eq!(
            texts(&st),
            [
                "user:修测试",
                "tool:cargo test:Completed",
                "user:先别动 CI",
                "say:修好了"
            ]
        );
        // 答完之后再来的话 = 主会话把它续了起来：另开一个回合，外面那层壳剥掉
        fx.append(&[coordinator(20, "再跑一遍"), says(25, "也过了", "end_turn")]);
        let st = fx.pull(SubagentPhase::Running);
        assert_eq!(st.turns.len(), 2);
        assert_eq!(st.turns[0].status, TurnStatus::Completed);
        assert_eq!(st.turns[1].status, TurnStatus::InProgress);
        assert_eq!(texts(&st)[4..], ["user:再跑一遍", "say:也过了"]);
        assert_eq!(
            st.turns[1].started_at_ms - st.turns[0].started_at_ms,
            20_000
        );
    }

    #[test]
    fn interruption_and_api_errors_end_the_turn_without_a_bubble() {
        let mut fx = Fixture::new("interrupt");
        fx.append(&[
            prompt(0, "睡一会"),
            runs(1, "t1", "sleep 25"),
            result(
                4,
                "t1",
                "The user doesn't want to proceed with this tool use.",
                serde_json::json!({"toolCallEnded": "stopped_during_run",
                    "toolUseResult": "User rejected tool use"}),
            )
            .replace(
                r#""type":"tool_result""#,
                r#""type":"tool_result","is_error":true"#,
            ),
            line(
                "user",
                4,
                serde_json::json!({"message": {"content": [{"type": "text",
                    "text": "[Request interrupted by user for tool use]"}]}}),
            ),
        ]);
        // 名册还没来得及换阶段，记录里已经写明了
        let st = fx.pull(SubagentPhase::Running);
        assert_eq!(st.turns[0].status, TurnStatus::Interrupted);
        assert_eq!(
            texts(&st),
            [
                "user:睡一会".to_string(),
                format!("tool:sleep 25:{:?}", ToolStatus::Interrupted)
            ]
        );

        let mut fx = Fixture::new("api-error");
        fx.append(&[
            prompt(0, "干活"),
            line(
                "assistant",
                3,
                serde_json::json!({"isApiErrorMessage": true, "error": "authentication_failed",
                    "message": {"stop_reason": "stop_sequence",
                        "content": [{"type": "text", "text": "API Error: 401"}]}}),
            ),
        ]);
        let st = fx.pull(SubagentPhase::Failed);
        assert_eq!(st.turns[0].status, TurnStatus::Failed);
        let Some(TimelineItem::SystemNotice {
            text,
            notice_kind,
            action,
            ..
        }) = st.turns[0].items.last()
        else {
            panic!("错误应画成一条通知: {:?}", texts(&st));
        };
        assert_eq!(text, "API Error: 401");
        assert_ne!(*notice_kind, NoticeKind::AuthRequired);
        assert_eq!(*action, None, "只读页签里没有可重试的");
    }

    /// 它自己在后台派出去的子代理：派它的那一行等任务通知才收尾，回合结束也不跟着结算；后台命令
    /// 的通知不归这里管。
    #[test]
    fn nested_background_subagent_settles_on_its_notification() {
        let mut fx = Fixture::new("nested");
        let notify = |sec: u32, id: &str, body: &str| {
            line(
                "attachment",
                sec,
                serde_json::json!({"attachment": {"type": "queued_command",
                    "origin": {"kind": "task-notification"},
                    "prompt": format!("<task-notification>\n<task-id>x</task-id>\n<tool-use-id>{id}</tool-use-id>\n{body}\n</task-notification>")}}),
            )
        };
        fx.append(&[
            prompt(0, "改完找人复查"),
            line(
                "assistant",
                1,
                serde_json::json!({"message": {"stop_reason": "tool_use", "content": [
                    {"type": "tool_use", "id": "n1", "name": "Agent",
                     "input": {"description": "复查", "prompt": "看一遍"}}]}}),
            ),
            result(
                2,
                "n1",
                "Async agent launched successfully.",
                serde_json::json!({"toolUseResult": {"isAsync": true, "status": "async_launched"}}),
            ),
            notify(
                3,
                "bash-1",
                "<status>completed</status>\n<summary>后台命令</summary>",
            ),
        ]);
        let st = fx.pull(SubagentPhase::Running);
        let call = |st: &AgentThreadState| match &st.turns[0].items[1] {
            TimelineItem::ToolCall {
                status,
                output_text,
                duration_ms,
                ..
            } => (*status, output_text.clone(), *duration_ms),
            other => panic!("{other:?}"),
        };
        assert_eq!(call(&st).0, ToolStatus::Running);
        assert_eq!(st.turns[0].items.len(), 2, "通知本身不画");

        fx.append(&[notify(
            30,
            "n1",
            "<status>completed</status>\n<summary>Agent completed</summary>\n<result>没问题，`</result>` 也没漏</result>\n<usage><duration_ms>27000</duration_ms></usage>",
        )]);
        let (status, output, duration_ms) = call(&fx.pull(SubagentPhase::Running));
        assert_eq!(status, ToolStatus::Completed);
        assert_eq!(output, "没问题，`</result>` 也没漏");
        assert_eq!(duration_ms, Some(27_000));
    }

    #[test]
    fn stopping_without_a_marker_follows_the_roster() {
        let mut fx = Fixture::new("stopped");
        fx.append(&[prompt(0, "干活"), runs(1, "t1", "make")]);
        fx.pull(SubagentPhase::Running);
        let st = fx.pull(SubagentPhase::Stopped);
        assert_eq!(st.turns[0].status, TurnStatus::Interrupted);
        assert_eq!(texts(&st)[1], "tool:make:Interrupted");
    }

    #[test]
    fn compaction_shows_as_a_divider_with_sizes() {
        let mut fx = Fixture::new("compact");
        fx.append(&[
            prompt(0, "长活"),
            line(
                "system",
                2,
                serde_json::json!({"subtype": "compact_boundary",
                    "compactMetadata": {"trigger": "auto", "preTokens": 180000, "postTokens": 20000}}),
            ),
        ]);
        let st = fx.pull(SubagentPhase::Running);
        let Some(TimelineItem::SystemNotice {
            notice_kind,
            details,
            ..
        }) = st.turns[0].items.last()
        else {
            panic!("{:?}", texts(&st));
        };
        assert_eq!(*notice_kind, NoticeKind::ContextCompacted);
        let sizes = mt_app_core::agent_session::parse_compaction_sizes(details.as_deref());
        assert_eq!((sizes.before, sizes.after), (Some(180_000), Some(20_000)));
    }

    #[test]
    fn moved_rewritten_and_missing_transcripts() {
        let mut fx = Fixture::new("move");
        fx.append(&[prompt(0, "一"), says(1, "好", "end_turn")]);
        assert_eq!(fx.pull(SubagentPhase::Running).turns.len(), 1);
        // 主会话进了 worktree：整个会话目录搬到另一个桶，名册还没跟上
        let moved = transcript_in(&fx.projects, "other-bucket");
        std::fs::rename(fx.path(), &moved).unwrap();
        append(&moved, &(says(2, "还在写", "tool_use") + "\n"));
        let st = fx.pull(SubagentPhase::Running);
        assert_eq!(texts(&st), ["user:一", "say:好", "say:还在写"]);
        // 被整份重写（变短）：从头来，不和旧内容拼在一起
        std::fs::write(&moved, prompt(0, "二") + "\n").unwrap();
        let st = fx.pull(SubagentPhase::Running);
        assert_eq!(texts(&st), ["user:二"]);
        assert_eq!(st.title, "实现登录页");

        let mut gone = Fixture::new("gone");
        gone.pull(SubagentPhase::Running);
        assert!(
            !gone.shared.missing.load(Ordering::Acquire),
            "刚开跑，还没写出来"
        );
        gone.pull(SubagentPhase::Done);
        assert!(gone.shared.missing.load(Ordering::Acquire));
        gone.append(&[prompt(0, "来了")]);
        gone.pull(SubagentPhase::Done);
        assert!(!gone.shared.missing.load(Ordering::Acquire));
    }

    /// 真起读取循环：文件长了能等到变化，句柄一丢读取就停。
    #[test]
    fn handle_follows_the_file_until_dropped() {
        let projects = projects_dir("live");
        let path = transcript_in(&projects, "bucket");
        append(&path, &(prompt(0, "开工") + "\n"));
        let transcript = SubagentTranscript::open(
            session_id(),
            "w".into(),
            "/work".into(),
            "名字".into(),
            goal(&path, SubagentPhase::Running),
        );
        let wait = |cond: &dyn Fn(&AgentThreadState) -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !cond(&transcript.snapshot()) {
                assert!(std::time::Instant::now() < deadline, "等不到");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait(&|st| st.turns.len() == 1);
        append(&path, &(says(3, "好了", "end_turn") + "\n"));
        wait(&|st| texts(st).len() == 2);
        transcript.update(goal(&path, SubagentPhase::Done), "新名字");
        wait(&|st| st.turns[0].status == TurnStatus::Completed && st.title == "新名字");
        assert_eq!(transcript.phase(), SubagentPhase::Done);

        let mut watch = transcript.watch();
        drop(transcript);
        let closed = crate::terminal_session::runtime_handle().block_on(async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while watch.changed().await {}
            })
            .await
        });
        assert!(closed.is_ok(), "句柄丢掉之后读取应当停下");
        let _ = std::fs::remove_dir_all(&projects);
    }
}
