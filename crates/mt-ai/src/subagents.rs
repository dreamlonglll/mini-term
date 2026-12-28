//! 终端里的 Claude 会话派出去的子代理(`Agent` / `Task` 工具):哪几个在跑、各在哪个目录、
//! 记录写在哪个文件。
//!
//! 上层拿它做两件事:子代理各有各的 worktree 时把对应的项目行点亮;点进那一行能看到这个子代理
//! 自己的记录。名册的权威在这里([`SubagentTable`],住在 `HookTables` 里、每个 PTY 一份),每变
//! 一次就把该 PTY 的**整份**名册交给上层([`PaneSubagents`]),上层整份替换,不用逐条对账。
//!
//! # 什么算「在跑」(Claude Code 2.1.354 实测)
//!
//! - `SubagentStart` = 开跑。做完之后主会话再发消息把它续起来,会用**同一个** `agent_id` 再发一次;
//! - 它自己触发的事件都带 `agent_id`(`session_id` 是主会话的)。`PermissionRequest` = 停下来等
//!   用户批准;批准之后要到 `PostToolUse` 才有下一个事件,所以用户一键入就先当成处理过了
//!   ([`SubagentTable::acknowledge`],与 pane 自己的黄灯同一口径)。没轮到的那几个约 6 秒后还会补一条
//!   `Notification(permission_prompt)`,它**不带** `agent_id`、目录却是子代理的,按目录认回来;
//! - `SubagentStop` = 做完。上下文压缩会另起一个从没开过头的 id 来发 `SubagentStop`,不认识的不理;
//! - **被打断(Esc)或被单独停掉时一个 hook 都不发**,只在它自己的记录末尾写一行
//!   `[Request interrupted by user…]`。只信 hook 的话那一行的灯会一直亮着,所以轮询线程顺带看一眼
//!   在跑的那几份记录([`poll`])。
//!
//! 只有 Claude:Codex 没注册子代理的起止事件(只会亮、不会灭),别家没有可对上的 id。

use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::hook_server::HookState;
use crate::monitor::StatusEmitter;

/// 每个 PTY 最多记多少个子代理。满了先丢最早做完的;全都在跑就不再收新的(正常远到不了,
/// 防无鉴权端口被灌假 id)。
const SUBAGENTS_CAP: usize = 64;
/// 读 `meta.json` 最多试几次(每次间隔一轮 [`poll`]):开跑那一刻文件可能还没写出来。
const META_TRIES: u8 = 15;
/// `meta.json` 的大小上限。真实的不到 1 KB。
const META_MAX_BYTES: u64 = 256 * 1024;
/// 看记录末尾时先读这么多,没碰到消息行再读 [`TAIL_WIDE_BYTES`](消息行之间会夹着几十 KB 的
/// 附件行)。
const TAIL_BYTES: u64 = 16 * 1024;
const TAIL_WIDE_BYTES: u64 = 1024 * 1024;

/// 子代理走到哪一步了。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentPhase {
    /// 在跑。
    Running,
    /// 停下来等用户批准。
    NeedsYou,
    /// 做完了。
    Done,
    /// 被打断 / 被停掉。
    Stopped,
    /// 因 API 错误结束。
    Failed,
}

impl SubagentPhase {
    /// 还没结束(在跑,或停着等批准)。
    pub fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::NeedsYou)
    }
}

/// 一个子代理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentInfo {
    pub agent_id: String,
    /// 派出它的主会话。
    pub session_id: String,
    /// 子代理类型(`general-purpose` / 自定义 agent 名)。
    pub agent_type: Option<String>,
    /// 派它时写的一句话说明(来自记录旁边的 `meta.json`,开跑后稍晚才有)。
    pub description: Option<String>,
    /// 它此刻所在目录。
    pub cwd: String,
    /// 不在主会话那个目录里:自己有一个 worktree(或跟着上一级子代理待在那里面),开跑时就在或
    /// 中途才进去都算。与主会话同一个目录的不单独显示 —— 那个目录里看到的就是主会话的终端。
    pub isolated: bool,
    /// 它自己的记录文件;主会话没报记录位置时 `None`。
    pub transcript: Option<PathBuf>,
    pub phase: SubagentPhase,
}

/// 某个 PTY 此刻的整份子代理名册,按开跑先后排(空 = 一个都没有了)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSubagents {
    pub pty_id: u32,
    pub subagents: Vec<SubagentInfo>,
}

/// 子代理自己触发的一条 hook 事件。要碰盘的(目录在不在、记录多长)由 [`Self::new`] 先看好,
/// 落表时只比数据、不在锁里读盘。
pub(crate) struct SubagentEvent<'a> {
    event: &'a str,
    agent_id: &'a str,
    session_id: &'a str,
    agent_type: Option<&'a str>,
    /// 确实存在的目录;payload 没带或目录已不在 = `None`。
    cwd: Option<&'a str>,
    transcript: Option<PathBuf>,
    /// 开跑事件:那份记录此刻有多长(续跑时之前的「被打断」不能再算,见 [`Entry::marker_floor`])。
    transcript_len: u64,
}

impl<'a> SubagentEvent<'a> {
    /// `known_cwd` 是名册里记着的它的目录:没变就不再 stat(绝大多数事件都是这样)。
    pub fn new(
        event: &'a str,
        agent_id: &'a str,
        session_id: &'a str,
        agent_type: Option<&'a str>,
        cwd: Option<&'a str>,
        known_cwd: Option<&str>,
        main_transcript: Option<&str>,
    ) -> Self {
        let transcript = main_transcript.and_then(|main| subagent_transcript(main, agent_id));
        let transcript_len = transcript
            .as_deref()
            .filter(|_| event == "SubagentStart")
            .and_then(|path| std::fs::metadata(path).ok())
            .map_or(0, |md| md.len());
        Self {
            event,
            agent_id,
            session_id,
            agent_type,
            cwd: cwd
                .filter(|c| !c.trim().is_empty())
                .filter(|c| known_cwd == Some(*c) || Path::new(c).is_dir()),
            transcript,
            transcript_len,
        }
    }
}

struct Entry {
    info: SubagentInfo,
    /// 第几次开跑。轮询在锁外读盘,回来发现它又被续起来过,那次读到的就作废。
    starts: u32,
    /// 续跑那一刻记录有多长:这之前的「被打断」是上一次的,不算。
    marker_floor: u64,
    /// 上次看记录时有多长。没变长就不重读。
    seen_len: u64,
    meta_tries: u8,
}

/// 各 PTY 的子代理名册。
#[derive(Default)]
pub(crate) struct SubagentTable {
    by_pty: HashMap<u32, Vec<Entry>>,
}

/// 轮询要去盘上看的一个子代理。
struct Watch {
    pty_id: u32,
    agent_id: String,
    starts: u32,
    transcript: PathBuf,
    marker_floor: u64,
    seen_len: u64,
    wants_meta: bool,
}

/// 去盘上看了一眼的结果。
#[derive(Default)]
struct Sighting {
    len: Option<u64>,
    ended: Option<SubagentPhase>,
    /// `Some` = 读到了 meta(其中的字段仍可能没有)。
    meta: Option<SubagentMeta>,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct SubagentMeta {
    description: Option<String>,
    agent_type: Option<String>,
}

fn non_blank(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 两条目录是不是同一个。Windows 上不分大小写与斜杠方向。
fn same_dir(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        mt_core::path_key::windows_eq_key(a) == mt_core::path_key::windows_eq_key(b)
    } else {
        a.trim_end_matches('/') == b.trim_end_matches('/')
    }
}

/// 子代理的记录文件:`{主会话记录去掉扩展名}/subagents/agent-{id}.jsonl`。
///
/// hook 端点没有鉴权,两截都不可信:id 只收能当文件名的字符(拼不出别处的路径),网络路径
/// 不收 —— Windows 上光是 stat 一下就会去连那台主机、交出当前账户的凭据。
fn subagent_transcript(main_transcript: &str, agent_id: &str) -> Option<PathBuf> {
    let id_ok = !agent_id.is_empty()
        && agent_id.len() <= 128
        && agent_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let main = Path::new(main_transcript);
    let main_ok = main.is_absolute() && main.extension().is_some_and(|ext| ext == "jsonl");
    if !id_ok || !main_ok {
        return None;
    }
    let home = dirs::home_dir().unwrap_or_default();
    if mt_core::path_key::is_foreign_share(main_transcript, &home.to_string_lossy()) {
        return None;
    }
    Some(
        main.with_extension("")
            .join("subagents")
            .join(format!("agent-{agent_id}.jsonl")),
    )
}

impl SubagentTable {
    pub fn tracks(&self, pty_id: u32) -> bool {
        self.by_pty.contains_key(&pty_id)
    }

    pub fn tracked(&self) -> usize {
        self.by_pty.len()
    }

    pub fn list(&self, pty_id: u32) -> Vec<SubagentInfo> {
        self.by_pty
            .get(&pty_id)
            .map(|entries| entries.iter().map(|e| e.info.clone()).collect())
            .unwrap_or_default()
    }

    /// 名册里记着的某个子代理的目录。
    pub fn cwd_of(&self, pty_id: u32, agent_id: &str) -> Option<String> {
        self.by_pty
            .get(&pty_id)?
            .iter()
            .find(|e| e.info.agent_id == agent_id)
            .map(|e| e.info.cwd.clone())
    }

    /// 子代理自己触发的一条事件。返回名册变了没有。它是不是另有一个 worktree 只在开跑和自己换目录
    /// 时判:主会话之后挪了地方,不改对它的判断。
    /// `main_cwd` 是主会话此刻的目录(判它是不是另有一个 worktree)。
    pub fn note(&mut self, pty_id: u32, ev: SubagentEvent<'_>, main_cwd: Option<&str>) -> bool {
        let started = ev.event == "SubagentStart";
        let ended = match ev.event {
            "SubagentStop" => Some(SubagentPhase::Done),
            "StopFailure" => Some(SubagentPhase::Failed),
            _ => None,
        };
        let live_phase = if ev.event == "PermissionRequest" {
            SubagentPhase::NeedsYou
        } else {
            SubagentPhase::Running
        };

        let known = self
            .by_pty
            .get_mut(&pty_id)
            .and_then(|entries| entries.iter_mut().find(|e| e.info.agent_id == ev.agent_id));
        let Some(entry) = known else {
            // 没见过它开跑就收到结束的,是压缩上下文时内部起的那种,不是派出去的子代理
            let (None, Some(cwd)) = (ended, ev.cwd) else {
                return false;
            };
            return self.insert(
                pty_id,
                SubagentInfo {
                    agent_id: ev.agent_id.to_string(),
                    session_id: ev.session_id.to_string(),
                    agent_type: non_blank(ev.agent_type),
                    description: None,
                    cwd: cwd.to_string(),
                    isolated: main_cwd.is_none_or(|main| !same_dir(main, cwd)),
                    transcript: ev.transcript,
                    phase: live_phase,
                },
            );
        };

        let before = entry.info.clone();
        if let Some(phase) = ended {
            if entry.info.phase.is_live() {
                entry.info.phase = phase;
            }
        } else if started {
            entry.starts += 1;
            entry.info.phase = SubagentPhase::Running;
            entry.info.session_id = ev.session_id.to_string();
            entry.marker_floor = ev.transcript_len.max(entry.seen_len);
        } else if entry.info.phase.is_live() {
            entry.info.phase = live_phase;
        } else {
            // 结束之后才到的工具事件(hook 是独立进程,到达顺序没有保证):不能把它又点亮
            return false;
        }
        if let Some(cwd) = ev.cwd
            && entry.info.cwd != cwd
        {
            entry.info.cwd = cwd.to_string();
            entry.info.isolated |= main_cwd.is_none_or(|main| !same_dir(main, cwd));
        }
        if entry.info.agent_type.is_none() {
            entry.info.agent_type = non_blank(ev.agent_type);
        }
        if ev.transcript.is_some() {
            entry.info.transcript = ev.transcript;
        }
        entry.info != before
    }

    fn insert(&mut self, pty_id: u32, info: SubagentInfo) -> bool {
        let entries = self.by_pty.entry(pty_id).or_default();
        if entries.len() >= SUBAGENTS_CAP {
            let Some(oldest_done) = entries.iter().position(|e| !e.info.phase.is_live()) else {
                return false;
            };
            entries.remove(oldest_done);
        }
        entries.push(Entry {
            info,
            starts: 1,
            marker_floor: 0,
            seen_len: 0,
            meta_tries: 0,
        });
        true
    }

    /// 不带 `agent_id` 的权限提醒:目录是哪个子代理的就算哪个的。同一个目录里有好几个
    /// (子代理又派了子代理)就分不出来,不猜。
    pub fn note_waiting_at(&mut self, pty_id: u32, cwd: &str) -> bool {
        let Some(entries) = self.by_pty.get_mut(&pty_id) else {
            return false;
        };
        let mut here = entries
            .iter_mut()
            .filter(|e| e.info.isolated && e.info.phase.is_live() && same_dir(&e.info.cwd, cwd));
        let (Some(entry), None) = (here.next(), here.next()) else {
            return false;
        };
        let changed = entry.info.phase != SubagentPhase::NeedsYou;
        entry.info.phase = SubagentPhase::NeedsYou;
        changed
    }

    /// 主会话的记录搬了家(进了 worktree 之后 Claude 会把会话记录挪到新目录的桶里),子代理的
    /// 跟着走 —— 已经做完的那几个自己不会再有事件来更新。
    pub fn follow_main_transcript(
        &mut self,
        pty_id: u32,
        session_id: &str,
        main_transcript: &str,
    ) -> bool {
        let Some(entries) = self.by_pty.get_mut(&pty_id) else {
            return false;
        };
        let mut changed = false;
        for entry in entries
            .iter_mut()
            .filter(|e| e.info.session_id == session_id)
        {
            let next = subagent_transcript(main_transcript, &entry.info.agent_id);
            if next.is_some() && entry.info.transcript != next {
                entry.info.transcript = next;
                changed = true;
            }
        }
        changed
    }

    /// 用户在这个终端里键入了:正等批准的都算处理过了。
    pub fn acknowledge(&mut self, pty_id: u32) -> bool {
        let mut changed = false;
        for entry in self.by_pty.get_mut(&pty_id).into_iter().flatten() {
            if entry.info.phase == SubagentPhase::NeedsYou {
                entry.info.phase = SubagentPhase::Running;
                changed = true;
            }
        }
        changed
    }

    /// 某个会话没了(`/clear` 换会话):它派出去的全部撤掉。
    pub fn drop_session(&mut self, pty_id: u32, session_id: &str) -> bool {
        let Some(entries) = self.by_pty.get_mut(&pty_id) else {
            return false;
        };
        let before = entries.len();
        entries.retain(|e| e.info.session_id != session_id);
        let changed = entries.len() != before;
        if entries.is_empty() {
            self.by_pty.remove(&pty_id);
        }
        changed
    }

    /// 这个 PTY 上的全部撤掉。
    pub fn drop_pty(&mut self, pty_id: u32) -> bool {
        self.by_pty.remove(&pty_id).is_some()
    }

    /// 全部撤掉,返回原来有名册的那些 PTY。
    pub fn drop_all(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.by_pty).into_keys().collect()
    }

    fn pty_ids(&self) -> Vec<u32> {
        self.by_pty.keys().copied().collect()
    }

    /// 轮询要去盘上看的:在跑的看有没有被打断,还没有说明的补说明。
    fn watches(&self) -> Vec<Watch> {
        self.by_pty
            .iter()
            .flat_map(|(&pty_id, entries)| {
                entries.iter().filter_map(move |e| {
                    let transcript = e.info.transcript.clone()?;
                    let wants_meta = e.info.description.is_none() && e.meta_tries < META_TRIES;
                    (e.info.phase.is_live() || wants_meta).then(|| Watch {
                        pty_id,
                        agent_id: e.info.agent_id.clone(),
                        starts: e.starts,
                        transcript,
                        marker_floor: e.marker_floor,
                        seen_len: e.seen_len,
                        wants_meta,
                    })
                })
            })
            .collect()
    }

    fn apply_sighting(&mut self, watch: &Watch, seen: Sighting) -> bool {
        let Some(entry) = self.by_pty.get_mut(&watch.pty_id).and_then(|entries| {
            entries
                .iter_mut()
                .find(|e| e.info.agent_id == watch.agent_id)
        }) else {
            return false;
        };
        let before = entry.info.clone();
        if watch.wants_meta {
            entry.meta_tries = entry.meta_tries.saturating_add(1);
        }
        if let Some(meta) = seen.meta {
            entry.meta_tries = META_TRIES;
            entry.info.description = meta.description.or(entry.info.description.take());
            entry.info.agent_type = entry.info.agent_type.take().or(meta.agent_type);
        }
        // 看的这会儿它又被续起来了:看到的「被打断」是上一次的
        if entry.starts == watch.starts {
            if let Some(len) = seen.len {
                entry.seen_len = len;
            }
            if let Some(phase) = seen.ended
                && entry.info.phase.is_live()
            {
                entry.info.phase = phase;
            }
        }
        entry.info != before
    }
}

/// 轮询线程每隔几轮调一次:pane 里已经没有 AI 会话的撤掉名册,在跑的看一眼记录有没有「被打断」,
/// 刚开跑的补上说明。
///
/// 读盘在锁外做;落表与通知在 `dispatch_lock` 里,与 hook 事件那一路的先后不会乱。
/// `status_of` 是该 pane 此刻的状态判定(`monitor::resolve_status`)。
pub(crate) fn poll(
    hook_state: &HookState,
    emitter: &StatusEmitter,
    status_of: impl Fn(u32) -> String,
) {
    let (pty_ids, watches) = {
        let tables = hook_state.tables.lock();
        (tables.subagents.pty_ids(), tables.subagents.watches())
    };
    if pty_ids.is_empty() {
        return;
    }
    let sightings: Vec<(Watch, Sighting)> = watches
        .into_iter()
        .map(|w| {
            let seen = look(&w);
            (w, seen)
        })
        .collect();

    let _dispatch = hook_state.dispatch_lock.lock();
    let mut changed: Vec<u32> = Vec::new();
    {
        let mut tables = hook_state.tables.lock();
        for (watch, seen) in sightings {
            if tables.subagents.apply_sighting(&watch, seen) {
                changed.push(watch.pty_id);
            }
        }
    }
    // Claude 没发 SessionEnd 就没了(进程被杀):停摆兜底已把 pane 收成 idle,名册跟着撤
    for pty_id in pty_ids {
        if status_of(pty_id) == "idle" && hook_state.tables.lock().subagents.drop_pty(pty_id) {
            changed.push(pty_id);
        }
    }
    changed.sort_unstable();
    changed.dedup();
    for pty_id in changed {
        emitter.notify_subagents(PaneSubagents {
            pty_id,
            subagents: hook_state.subagents_of(pty_id),
        });
    }
}

fn look(watch: &Watch) -> Sighting {
    let mut seen = Sighting::default();
    if watch.wants_meta {
        seen.meta = read_meta(&watch.transcript.with_extension("meta.json"));
    }
    if let Ok(md) = std::fs::metadata(&watch.transcript) {
        let len = md.len();
        seen.len = Some(len);
        if len > watch.marker_floor && len != watch.seen_len {
            seen.ended = ended_by_transcript(&watch.transcript, len);
        }
    }
    seen
}

fn read_meta(path: &Path) -> Option<SubagentMeta> {
    let file = std::fs::File::open(path).ok()?;
    let mut raw = String::new();
    file.take(META_MAX_BYTES).read_to_string(&mut raw).ok()?;
    // 正写到一半时解析不过:下一轮再读
    let v: Value = serde_json::from_str(&raw).ok()?;
    Some(SubagentMeta {
        description: non_blank(v.get("description").and_then(Value::as_str)),
        agent_type: non_blank(v.get("agentType").and_then(Value::as_str)),
    })
}

/// 记录的最后一条消息是不是说它已经停了:`[Request interrupted by user…]`(被打断 / 被停掉)
/// 或 API 错误(重试用尽才会写进记录)。读不了、说明不了都是 `None`。
fn ended_by_transcript(path: &Path, len: u64) -> Option<SubagentPhase> {
    for window in [TAIL_BYTES, TAIL_WIDE_BYTES] {
        let start = len.saturating_sub(window);
        let mut file = std::fs::File::open(path).ok()?;
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut raw = Vec::new();
        file.take(len - start).read_to_end(&mut raw).ok()?;
        let mut lines: Vec<&[u8]> = raw.split(|&b| b == b'\n').collect();
        // 最后一段没有换行收尾(空,或正写到一半);从中间切进来的第一段也不完整
        lines.pop();
        if start > 0 && !lines.is_empty() {
            lines.remove(0);
        }
        for line in lines.into_iter().rev() {
            if let Some(verdict) = message_line_verdict(line) {
                return verdict;
            }
        }
        if start == 0 {
            break;
        }
    }
    None
}

/// 一行记录说明了什么:`None` = 不是消息行(附件、API 请求存档……),接着往前看;
/// `Some(None)` = 普通消息,它还在跑;`Some(Some(..))` = 停了。
fn message_line_verdict(line: &[u8]) -> Option<Option<SubagentPhase>> {
    let v: Value = serde_json::from_slice(line).ok()?;
    match v.get("type").and_then(Value::as_str)? {
        "assistant" => {
            let api_error = v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true);
            Some(api_error.then_some(SubagentPhase::Failed))
        }
        "user" => {
            let content = v.get("message").and_then(|m| m.get("content"));
            let interrupted = match content {
                Some(Value::String(s)) => is_interrupt_marker(s),
                Some(Value::Array(blocks)) => blocks.iter().any(|b| {
                    b.get("text")
                        .and_then(Value::as_str)
                        .is_some_and(is_interrupt_marker)
                }),
                _ => false,
            };
            Some(interrupted.then_some(SubagentPhase::Stopped))
        }
        _ => None,
    }
}

/// Claude 打断后补写的那条用户消息:`[Request interrupted by user]` /
/// `[Request interrupted by user for tool use]`。
pub fn is_interrupt_marker(text: &str) -> bool {
    text.trim_start()
        .starts_with("[Request interrupted by user")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// 一个假的 `~/.claude/projects/<桶>/<会话>.jsonl` 与它的 `subagents/`。
    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "mini-term-subagents-{tag}-{}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(root.join("sess/subagents")).unwrap();
            Self { root }
        }

        fn main(&self) -> String {
            self.root.join("sess.jsonl").to_string_lossy().into_owned()
        }

        fn transcript(&self, agent_id: &str) -> PathBuf {
            self.root
                .join("sess/subagents")
                .join(format!("agent-{agent_id}.jsonl"))
        }

        fn append(&self, agent_id: &str, line: &str) {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.transcript(agent_id))
                .unwrap();
            writeln!(f, "{line}").unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    const PTY: u32 = 7;

    /// 目录都是编的(不在盘上):按「名册里已经记着」给,跳过那次 stat。
    fn ev<'a>(event: &'a str, id: &'a str, cwd: &'a str, main: &str) -> SubagentEvent<'a> {
        SubagentEvent::new(
            event,
            id,
            "sess",
            Some("general-purpose"),
            Some(cwd),
            Some(cwd),
            Some(main),
        )
    }

    fn note(table: &mut SubagentTable, ev: SubagentEvent<'_>) -> bool {
        table.note(PTY, ev, Some("/repo"))
    }

    fn phases(table: &SubagentTable) -> Vec<(String, SubagentPhase)> {
        table
            .list(PTY)
            .into_iter()
            .map(|s| (s.agent_id, s.phase))
            .collect()
    }

    #[test]
    fn parallel_subagents_are_all_live_at_once_and_end_one_by_one() {
        let fx = Fixture::new("parallel");
        let main = fx.main();
        let mut t = SubagentTable::default();
        assert!(note(
            &mut t,
            ev("SubagentStart", "a1", "/repo/wt/a1", &main)
        ));
        assert!(note(
            &mut t,
            ev("SubagentStart", "b2", "/repo/wt/b2", &main)
        ));
        assert!(note(
            &mut t,
            ev("SubagentStart", "c3", "/repo/wt/c3", &main)
        ));
        // 工具事件交错到达:谁都没挪地方,名册不变(不通知上层)
        for id in ["a1", "b2", "c3", "a1"] {
            let cwd = format!("/repo/wt/{id}");
            assert!(!note(&mut t, ev("PreToolUse", id, &cwd, &main)));
        }
        use SubagentPhase::*;
        assert_eq!(
            phases(&t),
            [
                ("a1".into(), Running),
                ("b2".into(), Running),
                ("c3".into(), Running)
            ]
        );
        let first = &t.list(PTY)[0];
        assert_eq!(first.cwd, "/repo/wt/a1");
        assert!(first.isolated);
        assert_eq!(
            first.transcript.as_deref(),
            Some(fx.transcript("a1").as_path())
        );

        assert!(note(&mut t, ev("SubagentStop", "b2", "/repo/wt/b2", &main)));
        assert_eq!(
            phases(&t),
            [
                ("a1".into(), Running),
                ("b2".into(), Done),
                ("c3".into(), Running)
            ]
        );
        // 迟到的工具事件不能把做完的又点亮
        assert!(!note(
            &mut t,
            ev("PostToolBatch", "b2", "/repo/wt/b2", &main)
        ));
        assert_eq!(phases(&t)[1], ("b2".into(), Done));
        // 主会话把它续起来:同一个 id 再开跑,还在原来的位置
        assert!(note(
            &mut t,
            ev("SubagentStart", "b2", "/repo/wt/b2", &main)
        ));
        assert_eq!(phases(&t)[1], ("b2".into(), Running));
    }

    #[test]
    fn compaction_fork_stop_is_not_a_subagent() {
        let fx = Fixture::new("fork");
        let main = fx.main();
        let mut t = SubagentTable::default();
        note(&mut t, ev("SubagentStart", "a1", "/repo/wt/a1", &main));
        // 压缩时内部起的:从没开过头,类型为空,目录却是外层子代理的
        let mut fork = ev("SubagentStop", "zz9", "/repo/wt/a1", &main);
        fork.agent_type = Some("");
        assert!(!note(&mut t, fork));
        assert_eq!(phases(&t), [("a1".into(), SubagentPhase::Running)]);
    }

    #[test]
    fn shared_directory_subagent_is_not_isolated() {
        let mut t = SubagentTable::default();
        note(&mut t, ev("SubagentStart", "a1", "/repo", "/x/sess.jsonl"));
        assert!(!t.list(PTY)[0].isolated);
        // 之后主会话自己挪了地方,也不改开跑时的判断
        t.note(
            PTY,
            ev("PreToolUse", "a1", "/repo", "/x/sess.jsonl"),
            Some("/repo/wt/other"),
        );
        assert!(!t.list(PTY)[0].isolated);
        // 它自己中途进了 worktree:从这时起算;做完回到仓库根也不改口
        note(
            &mut t,
            ev("PreToolUse", "a1", "/repo/wt/a1", "/x/sess.jsonl"),
        );
        assert!(t.list(PTY)[0].isolated);
        note(&mut t, ev("SubagentStop", "a1", "/repo", "/x/sess.jsonl"));
        assert!(t.list(PTY)[0].isolated);
    }

    #[test]
    fn permission_wait_lights_until_answered() {
        let fx = Fixture::new("perm");
        let main = fx.main();
        let mut t = SubagentTable::default();
        note(&mut t, ev("SubagentStart", "a1", "/repo/wt/a1", &main));
        note(&mut t, ev("SubagentStart", "b2", "/repo/wt/b2", &main));
        assert!(note(
            &mut t,
            ev("PermissionRequest", "a1", "/repo/wt/a1", &main)
        ));
        assert!(note(
            &mut t,
            ev("PermissionRequest", "b2", "/repo/wt/b2", &main)
        ));
        assert!(
            t.list(PTY)
                .iter()
                .all(|s| s.phase == SubagentPhase::NeedsYou)
        );
        // 用户键入 = 处理过了;还没轮到的 b2 由随后不带 id 的提醒按目录认回来
        assert!(t.acknowledge(PTY));
        assert!(!t.acknowledge(PTY));
        assert!(t.note_waiting_at(PTY, "/repo/wt/b2"));
        use SubagentPhase::*;
        assert_eq!(
            phases(&t),
            [("a1".into(), Running), ("b2".into(), NeedsYou)]
        );
        // 批准后工具跑完:自己的下一个事件熄灯
        assert!(note(&mut t, ev("PostToolUse", "b2", "/repo/wt/b2", &main)));
        assert_eq!(phases(&t)[1].1, Running);
        // 主会话自己的目录 / 没有子代理的目录对不上任何一个
        assert!(!t.note_waiting_at(PTY, "/repo"));
        // 同一个目录里两个都在跑:分不出是谁,不猜
        note(&mut t, ev("SubagentStart", "n1", "/repo/wt/b2", &main));
        assert!(!t.note_waiting_at(PTY, "/repo/wt/b2"));
    }

    #[test]
    fn clear_and_exit_drop_the_roster() {
        let mut t = SubagentTable::default();
        note(
            &mut t,
            ev("SubagentStart", "a1", "/repo/wt/a1", "/x/sess.jsonl"),
        );
        assert!(!t.drop_session(PTY, "another"));
        assert!(t.drop_session(PTY, "sess"));
        assert!(!t.tracks(PTY));
        note(
            &mut t,
            ev("SubagentStart", "a1", "/repo/wt/a1", "/x/sess.jsonl"),
        );
        assert!(t.drop_pty(PTY));
        assert!(!t.drop_pty(PTY));
        assert_eq!(t.tracked(), 0);
    }

    #[test]
    fn roster_is_capped_and_drops_the_oldest_finished_first() {
        let mut t = SubagentTable::default();
        for i in 0..SUBAGENTS_CAP {
            let id = format!("a{i}");
            assert!(note(
                &mut t,
                ev("SubagentStart", &id, "/repo/wt/x", "/x/sess.jsonl")
            ));
        }
        assert!(
            !note(
                &mut t,
                ev("SubagentStart", "extra", "/repo/wt/x", "/x/sess.jsonl")
            ),
            "全都在跑时不收新的"
        );
        note(
            &mut t,
            ev("SubagentStop", "a5", "/repo/wt/x", "/x/sess.jsonl"),
        );
        assert!(note(
            &mut t,
            ev("SubagentStart", "extra", "/repo/wt/x", "/x/sess.jsonl")
        ));
        let list = t.list(PTY);
        assert_eq!(list.len(), SUBAGENTS_CAP);
        assert!(!list.iter().any(|s| s.agent_id == "a5"));
        assert_eq!(list.last().unwrap().agent_id, "extra");
    }

    #[test]
    fn transcript_path_rejects_untrusted_parts() {
        let fx = Fixture::new("path");
        assert!(subagent_transcript(&fx.main(), "a1b2").is_some());
        for bad in ["", "../../x", "a/b", "a\\b", "a.b"] {
            assert!(subagent_transcript(&fx.main(), bad).is_none(), "{bad:?}");
        }
        assert!(
            subagent_transcript("sess.jsonl", "a1").is_none(),
            "相对路径"
        );
        assert!(subagent_transcript(&fx.root.to_string_lossy(), "a1").is_none());
        #[cfg(windows)]
        for unc in [r"\\evil\share\s.jsonl", "//evil/share/s.jsonl"] {
            assert!(subagent_transcript(unc, "a1").is_none(), "{unc}");
        }
    }

    #[test]
    fn finished_subagents_follow_the_moved_main_transcript() {
        let fx = Fixture::new("move");
        let moved = Fixture::new("moved");
        let main = fx.main();
        let mut t = SubagentTable::default();
        note(&mut t, ev("SubagentStart", "a1", "/repo/wt/a1", &main));
        note(&mut t, ev("SubagentStop", "a1", "/repo/wt/a1", &main));
        assert!(!t.follow_main_transcript(PTY, "sess", &main));
        assert!(!t.follow_main_transcript(PTY, "another", &moved.main()));
        assert!(t.follow_main_transcript(PTY, "sess", &moved.main()));
        assert_eq!(t.list(PTY)[0].transcript, Some(moved.transcript("a1")));
    }

    const PROMPT: &str = r#"{"type":"user","message":{"role":"user","content":"do it"}}"#;
    const TOOL: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#;
    const INTERRUPTED: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}"#;
    const RESUMED: &str = r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"The coordinator sent a message while you were working:\ngo on"}}"#;

    fn sight(t: &mut SubagentTable) -> bool {
        let watches = t.watches();
        let mut changed = false;
        for w in watches {
            let seen = look(&w);
            changed |= t.apply_sighting(&w, seen);
        }
        changed
    }

    #[test]
    fn interrupted_subagent_goes_dark_without_any_hook() {
        let fx = Fixture::new("interrupt");
        let main = fx.main();
        let mut t = SubagentTable::default();
        note(&mut t, ev("SubagentStart", "a1", "/repo/wt/a1", &main));
        assert!(!sight(&mut t), "记录还没写出来");
        fx.append("a1", PROMPT);
        fx.append("a1", TOOL);
        assert!(!sight(&mut t));
        fx.append("a1", INTERRUPTED);
        // 末尾夹着一条很长的附件行也要认得出(16 KB 的小窗口里没有完整的行)
        fx.append(
            "a1",
            &format!(
                r#"{{"type":"attachment","attachment":{{"type":"prompt_snapshot","x":"{}"}}}}"#,
                "p".repeat(60_000)
            ),
        );
        assert!(sight(&mut t));
        assert_eq!(phases(&t), [("a1".into(), SubagentPhase::Stopped)]);

        // 续起来:上一次的「被打断」还躺在末尾,不能让它一开跑就又熄灯
        note(&mut t, ev("SubagentStart", "a1", "/repo/wt/a1", &main));
        assert!(!sight(&mut t));
        fx.append("a1", RESUMED);
        assert!(!sight(&mut t));
        assert_eq!(phases(&t), [("a1".into(), SubagentPhase::Running)]);
        // 再被打断一次照样认
        fx.append("a1", INTERRUPTED);
        assert!(sight(&mut t));
        assert_eq!(phases(&t), [("a1".into(), SubagentPhase::Stopped)]);
    }

    #[test]
    fn sighting_from_before_a_restart_is_discarded() {
        let fx = Fixture::new("race");
        let main = fx.main();
        let mut t = SubagentTable::default();
        note(&mut t, ev("SubagentStart", "a1", "/repo/wt/a1", &main));
        fx.append("a1", INTERRUPTED);
        let watch = t.watches().pop().unwrap();
        let seen = look(&watch);
        assert_eq!(seen.ended, Some(SubagentPhase::Stopped));
        note(&mut t, ev("SubagentStart", "a1", "/repo/wt/a1", &main));
        assert!(!t.apply_sighting(&watch, seen));
        assert_eq!(phases(&t), [("a1".into(), SubagentPhase::Running)]);
    }

    #[test]
    fn half_written_tail_and_api_errors() {
        let fx = Fixture::new("tail");
        let path = fx.transcript("a1");
        let verdict = |raw: &str| {
            std::fs::write(&path, raw).unwrap();
            ended_by_transcript(&path, raw.len() as u64)
        };
        assert_eq!(verdict(""), None);
        assert_eq!(
            verdict(&format!("{PROMPT}\n{INTERRUPTED}")),
            None,
            "还没写完的行不算"
        );
        assert_eq!(
            verdict(&format!("{PROMPT}\n{INTERRUPTED}\n")),
            Some(SubagentPhase::Stopped)
        );
        assert_eq!(
            verdict(&format!("{INTERRUPTED}\n{TOOL}\n")),
            None,
            "之后又接着干了"
        );
        let api_error = r#"{"type":"assistant","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"API Error"}]}}"#;
        assert_eq!(
            verdict(&format!("{PROMPT}\n{api_error}\n")),
            Some(SubagentPhase::Failed)
        );
    }

    #[test]
    fn description_comes_from_meta_and_is_not_retried_forever() {
        let fx = Fixture::new("meta");
        let main = fx.main();
        let mut t = SubagentTable::default();
        note(&mut t, ev("SubagentStart", "a1", "/repo/wt/a1", &main));
        note(&mut t, ev("SubagentStart", "b2", "/repo/wt/b2", &main));
        assert!(!sight(&mut t));
        let meta = fx.transcript("a1").with_extension("meta.json");
        std::fs::write(&meta, r#"{"agentType":"x","descr"#).unwrap();
        assert!(!sight(&mut t), "写到一半:下一轮再读");
        std::fs::write(&meta, r#"{"agentType":"x","description":" 实现登录页 "}"#).unwrap();
        assert!(sight(&mut t));
        let first = &t.list(PTY)[0];
        assert_eq!(first.description.as_deref(), Some("实现登录页"));
        assert_eq!(
            first.agent_type.as_deref(),
            Some("general-purpose"),
            "hook 报的优先"
        );
        // b2 一直没有 meta:试够次数就不再去读,做完之后也不再看它
        for _ in 0..META_TRIES {
            sight(&mut t);
        }
        note(&mut t, ev("SubagentStop", "a1", "/repo/wt/a1", &main));
        note(&mut t, ev("SubagentStop", "b2", "/repo/wt/b2", &main));
        assert!(t.watches().is_empty());
    }
}
