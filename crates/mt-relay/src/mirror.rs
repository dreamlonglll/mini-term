//! 对话镜像:会话记录(JSONL)的增量解析 → 镜像消息序列。
//!
//! 数据源是 Claude/Codex/Grok/OMP/pi/agy 会话记录文件,不是终端原始输出(docs/adr/0001)。
//! 移动端按 pane 订阅;桌面端把 pane 绑定到其项目目录下**最新**的会话文件,
//! 轮询增量解析新行并推送。用轮询而非复用 mt-project 的 notify 监听是有意取舍:
//! 镜像除了"文件长大"还要发现"更新的会话文件出现"(换绑),对单文件挂 notify
//! 覆盖不了后者;1s 轮询两种情况一并处理,订阅通常只有一个,代价可忽略。
//! (每秒一次的是增量泵;扫目录的「重新定位」只在定位输入变了时做,无 hook 的
//! 启发式另按间隔节流,见 `relay::MirrorLocator`。)
//!
//! 绑定策略分两层:hook 上报过会话身份(pty→session_id)时精确绑定该会话的
//! 文件,同项目多个 AI pane 各绑各的会话;未启用 hook 时退回"项目最新文件 +
//! AI 启动时刻下限"启发式,只在 pane 自己那家 agent 的记录里找。启发式里同项目
//! 多个 Codex pane 按建会话时刻分([`CodexPeers`]);其余几家的记录不带建会话时刻,
//! 同项目同一家多个 pane 仍共同镜像最新会话(v1 限制,开 hook 即解)。
//! 两层都保证:本轮会话未落盘时(首条消息前)给空镜像,不错绑别的会话。
//! v1 限制:仅本机(Windows 宿主)来源的会话记录。
//!
//! 增量泵认「文件被换掉」不只看长度:agy 压缩上下文时把 transcript 整份重写,新内容
//! 可能比旧偏移还长。续读前核对偏移之前那一小段原文([`TailCursor`]),对不上就清
//! 运行态、下一轮从头换绑。

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mt_ai::AgentKind;
use mt_ai::sessions as ai_sessions;
use mt_core::path_key::windows_eq_key;
use mt_relay_protocol::{
    MirrorMessage, MirrorQuestionItem, MirrorQuestionOption, QuestionAnswerItem,
};

/// 整组批量作答允许的最大题目数与单题自定义文本上限(字节)。
const MAX_QUESTION_BATCH_ITEMS: usize = 32;
const MAX_CUSTOM_ANSWER_BYTES: usize = 4096;

/// 该 agent 是否有本模块能解析的会话记录(Claude / Codex / Grok / OMP / pi / agy 六家)。
///
/// 判定与其测试随 `ai_sessions.rs` 一起迁进了 mt-ai(那边是会话记录格式的归属方),
/// 这里 re-export 保留原调用点名字。**红线**:输入检测能认出的 agent 比这宽
/// (opencode 也在 `AI_COMMANDS` 里),它**没有**可解析的记录文件,调用方
/// 必须据此跳过启发式绑定 —— `resolve_session_file` 只按项目找"最新的
/// claude/codex/grok/omp/pi 记录",对一个 opencode pane 调它会把同项目里别家的对话
/// 贴到这个 pane 上(串台)。宁可空镜像。
pub use mt_ai::sessions::agent_has_session_log;

/// 打开对话默认取最近 50 条,上拉分页每页同量。**工具活动消息(kind = "tool")
/// 不计数**:真实记录里工具调用是文本消息的两三倍,按总条数切,首屏 50 条只剩
/// 十来句话(把页长加到 100 也才二三十句);工具行只有工具名 + 一行目标(序列化后
/// 单条几百字节),随页附带只多几十 KB。单纯把页长加倍则会让纯文本会话的单页体积
/// 也加倍——中转对桌面端单条入站消息有 16 MiB 上限,超了直接断连,贴过大段日志的
/// 会话离它最近。见 [`history_slice`]。
pub const MIRROR_PAGE_SIZE: usize = 50;

/// 单页消息总条数(含工具活动)的硬上限:兜住「连着几百次工具调用、中间一句话
/// 都没有」的会话,免得一页无界长大。
pub const MIRROR_PAGE_MAX_MESSAGES: usize = 400;

/// 镜像绑定的会话记录格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorAgent {
    Claude,
    Codex,
    Grok,
    Omp,
    /// pi:行形态与 OMP 相同,但没有内建提问工具 → 不出提问卡片
    Pi,
    /// Antigravity CLI:transcript_full.jsonl 一行一步,支持 `ask_question` 提问卡片与顺序对账
    Agy,
}

/// 挂起中的 agent 提问:卡片已下发、尚未见到作答或打断。
/// Claude/Codex/Grok/OMP/agy 五家共用同一套挂起与作答对账。
struct PendingQuestion {
    /// 提问卡片消息的镜像 seq(移动端作答以此定位)
    seq: u64,
    question: ai_sessions::AiQuestion,
    /// 已点选作答的题数:TUI 逐题推进,只接受按顺序作答下一题
    answered_items: usize,
}

/// agy 专用:记录当前挂起中的 `ask_question` 与同一步并发工具的剩余未回执数。
/// agy 的 `GENERIC` 结果步不带工具名和调用 id,靠它把随后的 `GENERIC` / `ERROR_MESSAGE`
/// 对回挂起的提问卡片(没有挂起提问时继续走零解析快路径跳过 `GENERIC`)。
struct AgyQuestionTurn {
    tool_use_id: String,
    max_question_num: usize,
    other_tools: usize,
}

/// [`MirrorParser::answer_keys`] 的产物:注入 PTY 的按键序列 + 选中项文本。
pub struct AnswerKeys {
    /// ↓×option_index + 回车(TUI 高亮从首项起,方向键对单选题普适;
    /// 数字键在各家 TUI 语义不一,不用)
    pub keys: String,
    /// 选中选项的 label(登记为移动端指令原文,镜像回流改标来源用)
    pub label: String,
}

/// 整组批量作答每拍写入 PTY 后的停顿档位,避免 TUI 切题或打开输入框时吞掉后续按键。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerStepPause {
    /// 最后一拍,无需额外等待
    None,
    /// 同题内移动/空格勾选后的微停
    Key,
    /// 切到下一题或提交确认页前的换页等待
    Step,
    /// 选中 Other 后等待文本输入框挂载
    InputMode,
    /// 自定义文本写入后、单独补写提交回车前的间隔:与移动端指令正文 → 回车同口径,
    /// 由写入方取它的 `submit_delay`(为什么必须分两次写见 relay.rs 的 `MOBILE_SUBMIT_DELAY`)
    Submit,
}

/// 整组批量作答单拍写入的内容种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerStepKind {
    /// 按键序列(方向键 / 空格 / Tab / 回车 / 热键),原样写入 PTY
    Keys,
    /// 用户的自定义回答(已清洗成单行、不含回车):写入方按移动端指令正文同口径编码
    /// (终端开着 bracketed paste 就包裹),提交回车是计划里单独的下一拍
    Text,
}

/// 整组批量作答的单拍写入动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerKeyStep {
    /// [`AnswerStepKind::Keys`] 时是按键序列,[`AnswerStepKind::Text`] 时是自定义文本本身
    pub keys: String,
    pub kind: AnswerStepKind,
    pub pause: AnswerStepPause,
}

impl AnswerKeyStep {
    /// 一拍按键。
    fn press(keys: impl Into<String>, pause: AnswerStepPause) -> Self {
        Self {
            keys: keys.into(),
            kind: AnswerStepKind::Keys,
            pause,
        }
    }

    /// 一拍自定义文本(随后固定隔 [`AnswerStepPause::Submit`] 再单独写提交回车)。
    fn text(text: impl Into<String>) -> Self {
        Self {
            keys: text.into(),
            kind: AnswerStepKind::Text,
            pause: AnswerStepPause::Submit,
        }
    }
}

/// [`MirrorParser::answer_batch_plan_with_cursor`] 的产物:分拍按键计划与每题标签列表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerBatchPlan {
    pub steps: Vec<AnswerKeyStep>,
    pub labels: Vec<String>,
}

/// 增量解析器:按字节块喂入,只消费完整行(以 `\n` 结尾),半行留待下一块拼接。
/// seq 在一次绑定内从 0 连续递增——`history_slice` 的下标分页依赖此不变量。
pub struct MirrorParser {
    agent: MirrorAgent,
    next_seq: u64,
    partial: Vec<u8>,
    /// `partial` 里已确认不含 `\n` 的前缀长度。超长行(工具输出动辄几 MB)跨好几块
    /// 才到齐时,下一块只从这里往后找换行,不必把攒着的半行从头再扫一遍。
    scanned: usize,
    /// grok 专用:消息被拆成任意多个 chunk 行,要攒到边界才成一条。
    /// 其余两家一行即一条,该状态机不参与。
    grok: Option<ai_sessions::GrokUpdateParser>,
    /// 挂起中的提问(五家共用)。换绑即随解析器整体重建,天然清空。
    pending: Vec<PendingQuestion>,
    /// agy 专用:当前挂起中的 `ask_question` 对账槽。换绑随解析器重建清空。
    agy_question_turn: Option<AgyQuestionTurn>,
    /// 工具活动里路径类目标的缩短口径(项目根之下 → 相对路径、家目录 → `~`):
    /// 手机窄屏上绝对路径一截就丢了文件名。哪些目标算路径由 mt-ai 按工具声明。
    tool_paths: ai_sessions::ToolPathScope,
}

impl MirrorParser {
    /// `project_root`:被镜像 pane 所属项目的根目录,工具活动的路径类目标按它缩短。
    pub fn new(agent: MirrorAgent, project_root: &str) -> Self {
        Self {
            agent,
            next_seq: 0,
            partial: Vec::new(),
            scanned: 0,
            grok: (agent == MirrorAgent::Grok).then(ai_sessions::GrokUpdateParser::new),
            pending: Vec::new(),
            agy_question_turn: None,
            tool_paths: ai_sessions::ToolPathScope::new(project_root),
        }
    }

    /// 喂入新到的字节,返回其中完整行解析出的镜像消息(噪音行静默跳过)。
    ///
    /// grok 的尾部消息会**滞留**到下一个边界行到达才产出:回合收尾时 grok 会
    /// 落一条 `turn_completed`,它就是边界,所以正常对话不会卡住最后一条;
    /// 真正流式写到一半的那条本就不完整,晚一秒出比碎成几十条强。
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<MirrorMessage> {
        self.partial.extend_from_slice(chunk);
        let mut out = Vec::new();
        // 按下标逐行切片,整块切完再一次性丢掉已消费的前缀。此前是逐行
        // `drain(..=pos)`:每切一行都把剩下的字节整体前移一遍,整份会话记录一次
        // 喂进来(换绑)时是 O(字节数 × 行数)的搬运 —— 实测 19 MB 的记录光这一步
        // 就是几百毫秒。
        let buf = std::mem::take(&mut self.partial);
        let mut start = 0;
        let mut from = self.scanned;
        while let Some(pos) = buf[from..].iter().position(|&b| b == b'\n') {
            let end = from + pos;
            let line = String::from_utf8_lossy(&buf[start..end]);
            start = end + 1;
            from = start;
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                continue;
            }
            self.parse_line(line, &mut out);
        }
        self.scanned = buf.len() - start;
        self.partial = buf;
        self.partial.drain(..start);
        out
    }

    /// 读到静态历史文件末尾时收尾:冲出不以 `\n` 结尾的残行与 grok 分片缓冲区里的最后一条。
    /// 实时增量镜像不调它(实时流里末尾半行 / 未收尾分片还要等下一批字节)。
    pub fn finish(&mut self) -> Vec<MirrorMessage> {
        let mut out = Vec::new();
        if !self.partial.is_empty() {
            let tail = std::mem::take(&mut self.partial);
            self.scanned = 0;
            let line = String::from_utf8_lossy(&tail);
            let line = line.trim_end_matches(['\n', '\r']);
            if !line.is_empty() {
                self.parse_line(line, &mut out);
            }
        }
        if let Some(raw) = self
            .grok
            .as_mut()
            .and_then(ai_sessions::GrokUpdateParser::flush)
        {
            let msg = self.next_text_message(raw);
            out.push(msg);
        }
        out
    }

    fn parse_line(&mut self, line: &str, out: &mut Vec<MirrorMessage>) {
        match self.agent {
            // 一行可产出多条（说明文字 + 工具活动 + 提问卡片 / 作答标记）。
            MirrorAgent::Claude => self.parse_claude_line(line, out),
            MirrorAgent::Codex => self.parse_codex_line(line, out),
            MirrorAgent::Grok => self.parse_grok_line(line, out),
            MirrorAgent::Omp => self.parse_omp_line(line, out),
            MirrorAgent::Pi => self.parse_pi_line(line, out),
            MirrorAgent::Agy => self.parse_agy_line(line, out),
        }
    }

    /// 来源标注:user = 桌面输入,assistant = AI 回复;与最近移动端指令匹配的
    /// user 消息由 relay::MobileRelayManager::relabel_mobile_sources 改标为 "mobile"
    fn next_text_message(&mut self, raw: ai_sessions::AiSessionMessage) -> MirrorMessage {
        let source = if raw.role == "user" {
            "desktop"
        } else {
            "assistant"
        };
        let msg = MirrorMessage {
            seq: self.next_seq,
            source: source.into(),
            content: raw.content,
            timestamp: raw.timestamp,
            ..Default::default()
        };
        self.next_seq += 1;
        msg
    }

    /// 工具活动消息(kind = "tool"):AI 的动作,source 恒为 assistant;content 是
    /// `工具名 目标` 的纯文本兜底(旧移动端只渲染 content)。
    ///
    /// 只占 seq,**不碰挂起提问**:工具调用不是用户动作,与提问并行的工具
    /// (同一条 assistant 消息里 AskUserQuestion + Bash)也不代表提问已了结。
    /// 同一行内的产出顺序是 文本 → 工具 → 提问卡片:一条 assistant 消息里工具
    /// 调用块总在说明文字之后(模型发出工具调用就停下等结果),文本又被合并成
    /// 一条,这个顺序即块序。
    fn push_tool_calls(
        &mut self,
        calls: Vec<ai_sessions::AiToolCall>,
        out: &mut Vec<MirrorMessage>,
    ) {
        for call in calls {
            let content = format!("{} {}", call.name, call.target.as_deref().unwrap_or(""))
                .trim()
                .to_string();
            out.push(MirrorMessage {
                seq: self.next_seq,
                source: "assistant".into(),
                content,
                timestamp: call.timestamp,
                kind: Some("tool".into()),
                tool_name: Some(call.name),
                tool_target: call.target,
                ..Default::default()
            });
            self.next_seq += 1;
        }
    }

    /// Claude 行的完整解析:普通文本之外还产出提问卡片(assistant 行的
    /// AskUserQuestion tool_use)与已作答标记(user 行的 tool_result 对账)。
    fn parse_claude_line(&mut self, line: &str, out: &mut Vec<MirrorMessage>) {
        if let Some(answer) = ai_sessions::claude_question_answer_from_line(line) {
            self.resolve_answer(&answer, out);
        }

        if let Some(raw) = ai_sessions::claude_message_from_line(line) {
            // 真实用户文本(键入/打断标记)= 提问 TUI 必已了结:打断可能不落
            // tool_result,靠这里把挂起清掉,卡片按钮随之失效
            let is_user_text = raw.role == "user";
            let msg = self.next_text_message(raw);
            out.push(msg);
            if is_user_text {
                self.pending.clear();
            }
        }

        let calls = ai_sessions::claude_tool_calls_from_line(line, &self.tool_paths);
        self.push_tool_calls(calls, out);

        if let Some(question) = ai_sessions::claude_question_from_line(line) {
            self.push_question(question, out);
        }
    }

    /// Codex 行的完整解析:与 Claude 同构——提问是 `function_call`
    /// (name=request_user_input),回执是 `function_call_output` 按 call_id 对账。
    fn parse_codex_line(&mut self, line: &str, out: &mut Vec<MirrorMessage>) {
        if let Some(answer) = ai_sessions::codex_question_answer_from_line(line) {
            self.resolve_answer(&answer, out);
        }

        if let Some(raw) = ai_sessions::codex_message_from_line(line) {
            // Codex 把系统注入(`# AGENTS.md`/`<turn_aborted>` 等)写成普通 user
            // 消息行,不进镜像(判据与 codex_user_title_from_line 同源);但仍算
            // 「用户动作」——TUI 已了结,挂起提问照清
            let is_user_text = raw.role == "user";
            if !(is_user_text && is_codex_injected_text(&raw.content)) {
                let msg = self.next_text_message(raw);
                out.push(msg);
            }
            if is_user_text {
                self.pending.clear();
            }
        }

        let calls = ai_sessions::codex_tool_calls_from_line(line, &self.tool_paths);
        self.push_tool_calls(calls, out);

        if let Some(question) = ai_sessions::codex_question_from_line(line) {
            self.push_question(question, out);
        }
    }

    /// Grok 行的完整解析:分片攒消息之外,提问是 tool_call 行
    /// (title=ask_user_question),回执是 tool_call_update 终态行按 call_id 对账。
    fn parse_grok_line(&mut self, line: &str, out: &mut Vec<MirrorMessage>) {
        if let Some(answer) = ai_sessions::grok_question_answer_from_line(line) {
            self.resolve_answer(&answer, out);
        }

        if let Some(raw) = self.grok.as_mut().and_then(|g| g.feed_line(line)) {
            // 分片解析器在边界行才吐出上一条消息:user 消息成形 = TUI 已了结,
            // 挂起照清(与 Claude/Codex 的用户文本清挂起同语义,晚一行到账)
            let is_user_text = raw.role == "user";
            let msg = self.next_text_message(raw);
            out.push(msg);
            if is_user_text {
                self.pending.clear();
            }
        }

        // tool_call 首行本身就是消息边界:上面先冲出被它收尾的文本,再出工具
        let calls = ai_sessions::grok_tool_calls_from_line(line, &self.tool_paths);
        self.push_tool_calls(calls, out);

        if let Some(question) = ai_sessions::grok_question_from_line(line) {
            // 富化行可能重发同一提问:已挂起即跳过,不重复出卡
            if !self
                .pending
                .iter()
                .any(|p| p.question.tool_use_id == question.tool_use_id)
            {
                self.push_question(question, out);
            }
        }
    }
    /// OMP 行：普通 user/assistant 文本 + assistant 的 ask toolCall +
    /// toolResult(toolName=ask) 作答回执。
    fn parse_omp_line(&mut self, line: &str, out: &mut Vec<MirrorMessage>) {
        if let Some(answer) = ai_sessions::omp_question_answer_from_line(line) {
            self.resolve_answer(&answer, out);
        }

        if let Some(raw) = ai_sessions::omp_message_from_line(line) {
            let is_user_text = raw.role == "user";
            out.push(self.next_text_message(raw));
            if is_user_text {
                self.pending.clear();
            }
        }

        let calls = ai_sessions::omp_tool_calls_from_line(line, &self.tool_paths);
        self.push_tool_calls(calls, out);

        if let Some(question) = ai_sessions::omp_question_from_line(line) {
            self.push_question(question, out);
        }
    }

    /// pi 行:与 OMP 同形的 user/assistant 文本 + 工具活动。pi 没有内建提问工具,
    /// 第三方扩展的提问对话框在 TUI 里怎么作答各不相同,注不进按键 —— 不出提问卡片,
    /// 扩展的 `ask` 之类工具照常算一行工具活动。
    fn parse_pi_line(&mut self, line: &str, out: &mut Vec<MirrorMessage>) {
        if let Some(raw) = ai_sessions::omp_message_from_line(line) {
            out.push(self.next_text_message(raw));
        }
        let calls = ai_sessions::pi_tool_calls_from_line(line, &self.tool_paths);
        self.push_tool_calls(calls, out);
    }

    /// agy 行(一行一步):用户请求 / 模型正文与桌面历史同一口径
    /// ([`ai_sessions::agy_message_from_step`]),同一步里的非提问 `tool_calls` 随后各出
    /// 一行工具活动,`ask_question` 产出提问卡片并由随后的 `GENERIC` / `ERROR_MESSAGE`
    /// 步按序对账。
    ///
    /// 无挂起提问时继续沿用 [`ai_sessions::agy_dialogue_step_from_line`] 预筛,跳过动辄几 MB
    /// 的 `GENERIC` 工具输出;仅当 `agy_question_turn` 挂起时才解析随后的 `GENERIC` /
    /// `ERROR_MESSAGE`,不拖慢换绑整份重放。
    fn parse_agy_line(&mut self, line: &str, out: &mut Vec<MirrorMessage>) {
        let step = if self.agy_question_turn.is_some()
            && (line.contains("GENERIC") || line.contains("ERROR_MESSAGE"))
        {
            let Some(step) = ai_sessions::parse_agy_step(line) else {
                return;
            };
            step
        } else {
            let Some(step) = ai_sessions::agy_dialogue_step_from_line(line) else {
                return;
            };
            step
        };

        match step.kind {
            ai_sessions::AgyStepKind::Generic => {
                if let Some(mut turn) = self.agy_question_turn.take() {
                    if turn.other_tools == 0
                        || ai_sessions::agy_looks_like_question_answer(&step, turn.max_question_num)
                    {
                        if let Some(answer) = ai_sessions::agy_question_answer_from_step(
                            &step,
                            &turn.tool_use_id,
                            turn.max_question_num,
                        ) {
                            self.resolve_answer(&answer, out);
                        }
                    } else {
                        turn.other_tools -= 1;
                        self.agy_question_turn = Some(turn);
                    }
                }
            }
            ai_sessions::AgyStepKind::ErrorMessage => {
                if let Some(turn) = self.agy_question_turn.take()
                    && let Some(answer) = ai_sessions::agy_question_answer_from_step(
                        &step,
                        &turn.tool_use_id,
                        turn.max_question_num,
                    )
                {
                    self.resolve_answer(&answer, out);
                }
            }
            ai_sessions::AgyStepKind::UserInput => {
                if let Some(raw) = ai_sessions::agy_message_from_step(&step) {
                    out.push(self.next_text_message(raw));
                }
                self.pending.clear();
                self.agy_question_turn = None;
            }
            ai_sessions::AgyStepKind::PlannerResponse => {
                // 新一轮模型调用到来时,上一轮尚未见到回执的挂起提问必已结束
                self.pending.clear();
                self.agy_question_turn = None;
                if let Some(raw) = ai_sessions::agy_message_from_step(&step) {
                    out.push(self.next_text_message(raw));
                }
                let calls = ai_sessions::agy_tool_calls_from_step(&step, &self.tool_paths);
                self.push_tool_calls(calls, out);
                if let Some(question) = ai_sessions::agy_question_from_step(&step) {
                    let max_question_num = question
                        .items
                        .iter()
                        .filter_map(|i| i.id.strip_prefix('q')?.parse::<usize>().ok())
                        .max()
                        .unwrap_or(question.items.len());
                    let other_tools = step
                        .tool_calls
                        .iter()
                        .filter(|c| !c.name.is_empty() && c.name != "ask_question")
                        .count();
                    self.agy_question_turn = Some(AgyQuestionTurn {
                        tool_use_id: question.tool_use_id.clone(),
                        max_question_num,
                        other_tools,
                    });
                    self.push_question(question, out);
                }
            }
            _ => {}
        }
    }

    /// 作答对账:回执命中挂起提问 → 产出标记并只移除**该**提问。
    /// 不能一刀切清空——提问可能与别的工具调用并行(同一条 assistant 消息里
    /// AskUserQuestion + Bash),别家工具的回执行不代表提问已了结
    fn resolve_answer(
        &mut self,
        answer: &ai_sessions::AiQuestionAnswer,
        out: &mut Vec<MirrorMessage>,
    ) {
        let (resolved, still): (Vec<_>, Vec<_>) = self
            .pending
            .drain(..)
            .partition(|p| answer.tool_use_ids.contains(&p.question.tool_use_id));
        self.pending = still;
        for pending in resolved {
            // is_error = Esc 打断/报错的回执,不是用户的选择:labels 留空,
            // 移动端据此显示中性的「已处理」而不是「已作答」
            let labels: Vec<String> = if answer.is_error {
                Vec::new()
            } else {
                pending
                    .question
                    .items
                    .iter()
                    .flat_map(|item| {
                        // Claude 的 answers 按题文对账;Codex / agy 按题目 id
                        let raw = answer
                            .answers
                            .get(&item.question)
                            .or_else(|| answer.answers.get(&item.id))
                            .cloned()
                            .unwrap_or_default();
                        expand_multi_answer_labels(item, raw)
                    })
                    .collect()
            };
            let msg = MirrorMessage {
                seq: self.next_seq,
                // 作答是用户动作;移动端点选过的由 relabel_mobile_sources 改标
                source: "desktop".into(),
                // content 只是旧链路的纯文本兜底;结构化选中项在 labels
                content: labels.join(", "),
                timestamp: answer.timestamp.clone(),
                kind: Some("questionAnswered".into()),
                ref_seq: Some(pending.seq),
                labels,
                ..Default::default()
            };
            self.next_seq += 1;
            out.push(msg);
        }
    }

    /// 产出提问卡片并登记挂起。
    ///
    /// 四家 TUI 都会在选项末尾自动追加一个会话记录里没有的兜底项
    /// (Claude「Other」/Codex「None of the above」/Grok「z. Type your answer here」/OMP「Other (type your own)」),
    /// 这里补进卡片与挂起,让移动端也点得到它——追加在尾部,已有选项的下标映射
    /// 不受影响。选中后 TUI 进入文本输入态(Codex 直接提交,是普通选项):整组作答时
    /// 自定义文本随卡片一起提交;逐题作答(旧链路)时移动端用下方指令输入框接着打字。
    fn push_question(
        &mut self,
        mut question: ai_sessions::AiQuestion,
        out: &mut Vec<MirrorMessage>,
    ) {
        let extra_label = match self.agent {
            MirrorAgent::Claude | MirrorAgent::Agy => "Other",
            MirrorAgent::Codex => "None of the above",
            MirrorAgent::Grok => "Type your answer here",
            // pi 不出提问卡片(见 `parse_pi_line`),走不到这里;按 OMP 写只为穷尽
            MirrorAgent::Omp | MirrorAgent::Pi => "Other (type your own)",
        };
        for item in &mut question.items {
            // OMP 在追加 Other 前按真实选项范围钳位 recommended。
            if let Some(index) = item.recommended_index.as_mut() {
                *index = (*index).min(item.options.len().saturating_sub(1));
            }
            // 多选题不补:多选可整组作答(勾选预置选项),但不追加兜底项
            if !item.multi_select {
                item.options.push(ai_sessions::AiQuestionOption {
                    label: extra_label.to_string(),
                    description: String::new(),
                });
            }
        }
        let questions: Vec<MirrorQuestionItem> = question
            .items
            .iter()
            .map(|item| MirrorQuestionItem {
                question: item.question.clone(),
                header: item.header.clone(),
                options: item
                    .options
                    .iter()
                    .map(|o| MirrorQuestionOption {
                        label: o.label.clone(),
                        description: o.description.clone(),
                    })
                    .collect(),
                multi_select: item.multi_select,
                allow_other: false,
                placeholder: None,
            })
            .collect();
        let msg = MirrorMessage {
            seq: self.next_seq,
            source: "assistant".into(),
            // 纯文本兜底:旧移动端/被旧中转丢掉结构化字段时仍可读
            content: question_fallback_text(&question),
            timestamp: question.timestamp.clone(),
            kind: Some("question".into()),
            questions,
            question_id: Some(question.tool_use_id.clone()),
            ..Default::default()
        };
        self.pending.push(PendingQuestion {
            seq: msg.seq,
            question,
            answered_items: 0,
        });
        self.next_seq += 1;
        out.push(msg);
    }

    /// 移动端点选作答:校验 seq **与提问身份(tool_use id)**指向的提问仍挂起、
    /// 按题序作答、选项下标合法且非多选题,通过则返回注入 PTY 的按键序列。
    /// 身份对账挡住换绑后的 seq 碰撞——新会话恰好在同 seq 也有挂起提问时,
    /// 旧卡片的作答不能记到新提问头上。不推进进度——PTY 写入成功后由调用方
    /// 回调 [`Self::mark_answered`],写失败不脏化进度。
    /// 校验不过返回 None——提问已作答/被打断/镜像已换绑,调用方回执 QuestionNotPending。
    pub fn answer_keys(
        &self,
        seq: u64,
        question_id: &str,
        question_index: u32,
        option_index: u32,
    ) -> Option<AnswerKeys> {
        self.answer_keys_with_cursor(seq, question_id, question_index, option_index, false)
    }

    /// 同 [`Self::answer_keys`],按目标终端当前 `DECCKM`（[`app_cursor`]）编码方向键序列
    /// (`CSI [A/B` vs `SS3 OA/OB`)。
    pub fn answer_keys_with_cursor(
        &self,
        seq: u64,
        question_id: &str,
        question_index: u32,
        option_index: u32,
        app_cursor: bool,
    ) -> Option<AnswerKeys> {
        let pending = self
            .pending
            .iter()
            .find(|p| p.seq == seq && p.question.tool_use_id == question_id)?;
        if question_index as usize != pending.answered_items {
            return None;
        }
        let item = pending.question.items.get(question_index as usize)?;
        if item.multi_select {
            return None;
        }
        let option = item.options.get(option_index as usize)?;
        // grok 的自由输入项(TUI 里的 z 项)不在方向键导航序列里:↓×N 会停在
        // 最后一个编号项、回车把它交出去(踩过)。热键 z 直达输入态,后续
        // 文本由用户经指令输入框补上。该项永远是我们追加在尾部的那一个
        let is_grok_free_input = matches!(self.agent, MirrorAgent::Grok)
            && option_index as usize == item.options.len() - 1;
        let is_omp_other = matches!(self.agent, MirrorAgent::Omp)
            && option_index as usize == item.options.len() - 1;
        // Claude Code(2.1.333 实测)的 Other 行光标移上去就已经是输入态,后续文本由用户
        // 经指令输入框补上;在**空的** Other 行上按回车会把整次提问拒掉(记录里是
        // `User rejected tool use`),所以只移动、不回车
        let is_claude_other = matches!(self.agent, MirrorAgent::Claude)
            && option_index as usize == item.options.len() - 1;
        let initial = if matches!(self.agent, MirrorAgent::Omp) {
            item.recommended_index.unwrap_or(0)
        } else {
            0
        };
        let target = option_index as usize;
        let down = if app_cursor { "\x1bOB" } else { "\x1b[B" };
        let up = if app_cursor { "\x1bOA" } else { "\x1b[A" };
        let mut keys = if is_grok_free_input {
            "z".to_string()
        } else {
            let mut keys = if target >= initial {
                down.repeat(target - initial)
            } else {
                up.repeat(initial - target)
            };
            if !is_claude_other {
                keys.push('\r');
            }
            keys
        };
        // OMP 与 Claude 多题最后一题普通选项后进入 Submit / 复核页,需要第二个 CR
        // (Claude 2.1.333 实测:答完末题停在「Review your answers」,不会自动提交)。
        // Other 会打开输入态,不能提交第二个 CR。
        if matches!(self.agent, MirrorAgent::Omp | MirrorAgent::Claude)
            && question_index + 1 == pending.question.items.len() as u32
            && pending.question.items.len() > 1
            && !is_omp_other
            && !is_claude_other
        {
            keys.push('\r');
        }
        // 已知限制:最后一题选 Other 后,OMP / Claude 会切到 Submit / 复核页;手机端自定义
        // 文本发完后无法通过底部输入框发送裸回车(sendMobileCommand 会 trim 空文本),
        // 因此用户需要在终端视图(或回到桌面)再按一次 Enter 完成提交。
        // 整组批量作答([`Self::answer_batch_plan_with_cursor`])没有这个限制。
        Some(AnswerKeys {
            keys,
            label: option.label.clone(),
        })
    }

    /// 点选作答的按键已成功写入 PTY:推进该提问的作答进度(逐题推进)。
    pub fn mark_answered(&mut self, seq: u64) {
        if let Some(pending) = self.pending.iter_mut().find(|p| p.seq == seq) {
            pending.answered_items += 1;
        }
    }

    /// 整组批量作答(t3code 风格表单统一提交):校验 `seq` 与 `question_id` 仍挂起、
    /// 尚未经旧链路作答过部分题目、答案数与题目数完全对齐且每题合法,返回分拍注入计划。
    ///
    /// - 单选题:支持预置选项下标,以及选会进文本输入态的尾部兜底项(Claude / agy「Other」、
    ///   OMP「Other (type your own)」、Grok「Type your answer here」)附带内联 `custom_text`:
    ///   先打开输入态,间隔一拍写入清洗过的单行文本([`AnswerStepKind::Text`]),再隔
    ///   [`AnswerStepPause::Submit`] 单独写 `\r`。选了这类兜底项却没有非空文本一律拒绝——
    ///   TUI 会停在输入框里,后续按键全灌进去。Codex 的「None of the above」选中即提交、
    ///   没有输入态,按普通选项处理;对 Codex 带非空 `custom_text` 同样拒绝(无处可落)。
    /// - 多选题:先对 `option_indices` 升序去重,按最短下移路径逐项 `Space` 勾选,再按各家
    ///   CLI 规则推进/提交:agy 回车确认(末题即提交);Claude 用 `\t` 切到下一题页签 /
    ///   Submit 复核页(多选里回车是切换勾选,不能用来收尾);OMP 同样用 `\t`。
    /// - 收尾:Claude 与 OMP 的多题(以及单题多选)最后停在复核 / Submit 页,补一个 `\r`。
    ///
    /// 按键规则的验证状态:**Claude Code 2.1.333 与 agy 1.5.23 是 2026-12-03 真机实测**
    /// (单选 / 多选 / 混合 / Other 文本,逐键与连发各跑过);**Grok 与 OMP 的多选规则没有
    /// 真机验证过**,是照各自单选路径的经验推的。
    pub fn answer_batch_plan(
        &self,
        seq: u64,
        question_id: &str,
        answers: &[QuestionAnswerItem],
    ) -> Option<AnswerBatchPlan> {
        self.answer_batch_plan_with_cursor(seq, question_id, answers, false)
    }

    /// 同 [`Self::answer_batch_plan`],按目标终端当前 `DECCKM`(`app_cursor`) 编码方向键。
    pub fn answer_batch_plan_with_cursor(
        &self,
        seq: u64,
        question_id: &str,
        answers: &[QuestionAnswerItem],
        app_cursor: bool,
    ) -> Option<AnswerBatchPlan> {
        let pending = self
            .pending
            .iter()
            .find(|p| p.seq == seq && p.question.tool_use_id == question_id)?;
        let total = pending.question.items.len();
        if pending.answered_items != 0
            || total == 0
            || total > MAX_QUESTION_BATCH_ITEMS
            || answers.len() != total
        {
            return None;
        }

        let down = if app_cursor { "\x1bOB" } else { "\x1b[B" };
        let up = if app_cursor { "\x1bOA" } else { "\x1b[A" };
        let mut steps: Vec<AnswerKeyStep> = Vec::new();
        let mut labels: Vec<String> = Vec::new();
        // 尾部兜底项选中后会进文本输入态的几家(Claude / agy / OMP / Grok;pi 不出卡片,按 OMP
        // 算只为穷尽)。Codex 的「None of the above」选中即提交,就是普通选项
        let fallback_opens_input = !matches!(self.agent, MirrorAgent::Codex);

        for (qi, (item, ans)) in pending
            .question
            .items
            .iter()
            .zip(answers.iter())
            .enumerate()
        {
            let is_last = qi + 1 == total;
            let next_pause = if is_last {
                AnswerStepPause::None
            } else {
                AnswerStepPause::Step
            };
            let initial = if matches!(self.agent, MirrorAgent::Omp) {
                item.recommended_index.unwrap_or(0)
            } else {
                0
            };

            if item.multi_select {
                if ans.option_indices.is_empty() {
                    return None;
                }
                let mut sorted: Vec<usize> = Vec::with_capacity(ans.option_indices.len());
                for &raw_idx in &ans.option_indices {
                    let idx = raw_idx as usize;
                    if idx >= item.options.len() {
                        return None;
                    }
                    sorted.push(idx);
                }
                sorted.sort_unstable();
                sorted.dedup();

                let mut cur = initial;
                for &idx in &sorted {
                    let mut keys = cursor_move_keys(cur, idx, up, down);
                    keys.push(' ');
                    steps.push(AnswerKeyStep::press(keys, AnswerStepPause::Key));
                    labels.push(item.options[idx].label.clone());
                    cur = idx;
                }

                match self.agent {
                    MirrorAgent::Omp => {
                        // OMP 多选里 Enter 是 toggle,必须用 Tab 切到下一题或 Submit tab
                        steps.push(AnswerKeyStep::press("\t", AnswerStepPause::Step));
                    }
                    MirrorAgent::Claude => {
                        // Claude Code(2.1.333 实测)多选列表里回车与空格**都是切换勾选**——
                        // 用回车收尾会把刚勾的最后一项取消掉、且不提交。Tab 切到下一题页签,
                        // 末题(单题也一样)切到 Submit 复核页,由下面的收尾回车提交
                        steps.push(AnswerKeyStep::press("\t", AnswerStepPause::Step));
                    }
                    _ => {
                        // agy(1.5.23 实测):回车带着当前勾选进下一题,末题即提交全部,没有复核页。
                        // Grok 照此推,未实测;Codex 没有多选形态,走不到这里
                        steps.push(AnswerKeyStep::press("\r", next_pause));
                    }
                }
            } else {
                if ans.option_indices.len() != 1 {
                    return None;
                }
                let target = ans.option_indices[0] as usize;
                let option = item.options.get(target)?;
                let opens_input = fallback_opens_input && target + 1 == item.options.len();
                let custom = match ans.custom_text.as_deref() {
                    Some(raw) if raw.len() > MAX_CUSTOM_ANSWER_BYTES => return None,
                    Some(raw) => sanitize_inline_answer(raw),
                    None => None,
                };
                // Codex 没有可写自定义文本的输入态:文本只会落进下一题或主输入框
                if custom.is_some() && matches!(self.agent, MirrorAgent::Codex) {
                    return None;
                }

                if opens_input {
                    // 进输入态的兜底项必须带文本:否则 TUI 停在输入框里,后续题目的按键
                    // (以及 OMP 收尾的 Submit 回车)全会灌进去
                    let text = custom?;
                    let select_keys = match self.agent {
                        // grok 的自由输入项不在方向键导航序列里,热键 z 直达输入态
                        MirrorAgent::Grok => "z".to_string(),
                        // Claude Code(2.1.333 实测)的 Other 行光标移上去就已经是输入态,
                        // 直接打字即可;在**空的** Other 行上按回车会把整次提问拒掉
                        // (记录里是 `User rejected tool use`),所以这里只移动、不回车
                        MirrorAgent::Claude => cursor_move_keys(initial, target, up, down),
                        // agy(1.5.23 实测)等:回车打开输入框
                        _ => {
                            let mut keys = cursor_move_keys(initial, target, up, down);
                            keys.push('\r');
                            keys
                        }
                    };
                    if !select_keys.is_empty() {
                        steps.push(AnswerKeyStep::press(
                            select_keys,
                            AnswerStepPause::InputMode,
                        ));
                    }
                    // 文本与提交回车分两拍写(与移动端指令正文同口径)
                    steps.push(AnswerKeyStep::text(text.clone()));
                    steps.push(AnswerKeyStep::press("\r", next_pause));
                    labels.push(text);
                } else {
                    // 非兜底项上的 custom_text(Codex 以外)不落 PTY,忽略
                    let mut keys = cursor_move_keys(initial, target, up, down);
                    keys.push('\r');
                    steps.push(AnswerKeyStep::press(keys, next_pause));
                    labels.push(option.label.clone());
                }
            }
        }

        // 末尾 Submit 确认页补发回车:
        // - OMP:多题(最后一题即便是「Other + 文本」,文本回车后也落在 Submit 页),
        //   或单题多选(已 Tab 进 Submit tab)
        // - Claude(2.1.333 实测):只要是多题、或者单题多选,最后都停在「Review your answers」
        //   复核页(焦点在 Submit answers),要再按一次回车才提交——末题是单选时也一样,
        //   不会自动提交;只有单题单选是回车直接提交
        // - agy 没有复核页
        let needs_final_submit = match self.agent {
            MirrorAgent::Omp | MirrorAgent::Claude => {
                total > 1 || pending.question.items[0].multi_select
            }
            _ => false,
        };
        if needs_final_submit {
            if let Some(last) = steps.last_mut()
                && last.pause == AnswerStepPause::None
            {
                last.pause = AnswerStepPause::Step;
            }
            steps.push(AnswerKeyStep::press("\r", AnswerStepPause::None));
        }
        if let Some(last) = steps.last_mut() {
            last.pause = AnswerStepPause::None;
        }

        Some(AnswerBatchPlan { steps, labels })
    }

    /// 整组批量作答已锁定并开始注入:一次性推进进度到题数末尾,防并发重复提交。
    pub fn mark_all_answered(&mut self, seq: u64, question_id: &str) {
        if let Some(pending) = self
            .pending
            .iter_mut()
            .find(|p| p.seq == seq && p.question.tool_use_id == question_id)
        {
            pending.answered_items = pending.question.items.len();
        }
    }

    /// 第一拍写入 PTY 尚未成功就失败时回滚进度,允许用户重试(中途写失败不回滚)。
    pub fn rollback_answered(&mut self, seq: u64, question_id: &str) {
        if let Some(pending) = self
            .pending
            .iter_mut()
            .find(|p| p.seq == seq && p.question.tool_use_id == question_id)
        {
            pending.answered_items = 0;
        }
    }
}

fn cursor_move_keys(from: usize, to: usize, up: &str, down: &str) -> String {
    if to >= from {
        down.repeat(to - from)
    } else {
        up.repeat(from - to)
    }
}

/// 清洗单行自定义回答:换行与制表归一成空格、剔除其它控制字符(防 ESC 序列注入)。
fn sanitize_inline_answer(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 将 agy 等 CLI 用 `", "` 拼成单串的多选题回答精确拆回各选项 label,
/// 让移动端能逐项高亮勾选状态并与 `record_mobile_cmd` 精确对账。
/// 优先匹配最长已知选项,避免选项自身含逗号时被误拆;拆不开则原样保留。
fn expand_multi_answer_labels(item: &ai_sessions::AiQuestionItem, raw: Vec<String>) -> Vec<String> {
    if !item.multi_select || raw.len() != 1 || item.options.is_empty() {
        return raw;
    }
    let joined = raw[0].trim();
    if joined.is_empty() {
        return raw;
    }
    let mut known: Vec<&str> = item
        .options
        .iter()
        .map(|o| o.label.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    known.sort_by_key(|label| std::cmp::Reverse(label.len()));
    let mut parsed = Vec::new();
    if split_joined_labels_dfs(joined, &known, &mut parsed) && !parsed.is_empty() {
        parsed
    } else {
        raw
    }
}

fn split_joined_labels_dfs(rem: &str, known: &[&str], out: &mut Vec<String>) -> bool {
    for &label in known {
        if let Some(after) = rem.strip_prefix(label) {
            out.push(label.to_string());
            if after.is_empty() {
                return true;
            }
            if let Some(next) = after.strip_prefix(", ")
                && split_joined_labels_dfs(next, known, out)
            {
                return true;
            }
            out.pop();
        }
    }
    false
}

/// Codex 会话记录里的系统注入 user 行(`<user_instructions>`/`<turn_aborted>`/
/// `# AGENTS.md` 等),判据与 `codex_user_title_from_line` 的跳过规则同源。
fn is_codex_injected_text(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with('<') || trimmed.starts_with("# AGENTS.md")
}

/// 提问卡片的纯文本兜底:`[header] 题目` + 编号选项,语言中立。
fn question_fallback_text(q: &ai_sessions::AiQuestion) -> String {
    let mut s = String::new();
    for item in &q.items {
        if !s.is_empty() {
            s.push_str("\n\n");
        }
        if !item.header.is_empty() {
            s.push('[');
            s.push_str(&item.header);
            s.push_str("] ");
        }
        s.push_str(&item.question);
        for (i, opt) in item.options.iter().enumerate() {
            s.push_str(&format!("\n{}. {}", i + 1, opt.label));
            if !opt.description.is_empty() {
                s.push_str(" — ");
                s.push_str(&opt.description);
            }
        }
    }
    s
}

/// 分页取数:`before_seq = None` 取最近 `limit` 条(打开对话的首屏),
/// `Some(s)` 取 seq 严格小于 s 的最近 `limit` 条(上拉加载更早)。
/// 工具活动消息不计入 `limit`(理由见 [`MIRROR_PAGE_SIZE`]),夹在其间的随页带上;
/// 单页总条数另受 [`MIRROR_PAGE_MAX_MESSAGES`] 封顶。凑够 `limit` 条即停,所以
/// 页首总是一条非工具消息,它前面紧挨着的工具行归下一页。
/// 返回 (切片, 是否还有更早)。依赖 `messages[i].seq == i`。
pub fn history_slice(
    messages: &[MirrorMessage],
    before_seq: Option<u64>,
    limit: usize,
) -> (Vec<MirrorMessage>, bool) {
    let end = match before_seq {
        None => messages.len(),
        Some(s) => messages.partition_point(|m| m.seq < s),
    };
    let max_total = MIRROR_PAGE_MAX_MESSAGES.max(limit);
    let mut start = end;
    let mut counted = 0;
    while start > 0 && counted < limit && end - start < max_total {
        start -= 1;
        if !is_tool_message(&messages[start]) {
            counted += 1;
        }
    }
    (messages[start..end].to_vec(), start > 0)
}

fn is_tool_message(msg: &MirrorMessage) -> bool {
    msg.kind.as_deref() == Some("tool")
}

fn mtime(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|m| m.modified()).ok()
}

/// 项目的最新 Claude 会话文件(Windows 宿主来源)。
///
/// 连项目的 worktree 桶一起看:会话中途进了 git worktree 后 transcript 被整份搬过去,
/// 只看项目桶,无 hook 的启发式镜像就停在搬家前、再也找不到它。
fn newest_claude_file(project_path: &str) -> Option<(PathBuf, SystemTime)> {
    let mut newest: Option<(PathBuf, SystemTime)> = None;
    let dirs = ai_sessions::find_claude_project_dirs(project_path)
        .into_iter()
        .chain(ai_sessions::find_claude_worktree_dirs(project_path));
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(t) = mtime(&path) else { continue };
            if newest.as_ref().is_none_or(|(_, cur)| t > *cur) {
                newest = Some((path, t));
            }
        }
    }
    newest
}

/// 按 mtime 从新到旧最多读多少个 Codex 会话文件的头(避免历史膨胀拖慢轮询)。
const CODEX_MAX_SCAN: usize = 30;

/// 读 Codex 会话文件头部的 session_meta(只看前 5 行,取第一条)。
fn read_codex_meta(path: &Path) -> Option<ai_sessions::CodexSessionMeta> {
    use std::io::BufRead;
    let file = fs::File::open(path).ok()?;
    std::io::BufReader::new(file)
        .lines()
        .take(5)
        .filter_map(Result::ok)
        .find_map(|line| ai_sessions::codex_meta_from_line(&line))
}

fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(SystemTime::from)
}

/// 同项目里其他 Codex pane 划给本 pane 的范围(启发式绑定用,见 [`resolve_session_file`])。
///
/// 没有 hook 时只知道每个 pane 什么时候敲下了 `codex`,不知道它写的是哪个会话文件。
/// Codex 记录头 `session_meta.payload.timestamp` 是**建会话**的时刻:进程一起来就建,
/// 文件却等首条消息才落盘(Windows 上新版 Codex 追加写还不刷新 mtime,本机实测
/// 0.146~0.152,文件 mtime 一直停在首次写入)。建会话一定晚于所在 pane 那次 Enter,
/// 所以把同项目的无 hook Codex pane 按启动时刻排开,建会话时刻落在
/// [本 pane 启动, 下一个 pane 启动) 里的会话归本 pane,取其中最新的(`/new` 换出来的)。
/// 与各 pane 谁先发首条消息无关(issue #103:此前一律镜像「项目最新」,两个 pane
/// 看到的是同一个会话)。
///
/// 已知限制:先启动的 pane 在后一个 pane 启动之后 `/new`,新会话会算到后一个 pane
/// 头上;`codex resume` 恢复的旧会话建会话时刻早于启动,在这种多 pane 场景下不绑
/// (空镜像)。要精确就开 hook。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexPeers {
    /// 同项目里还有别的**没有 hook 身份**的 Codex pane:按启动区间分配;
    /// 否则沿用「项目里最新的那个」
    pub contested: bool,
    /// 那些 pane 里比本 pane 晚启动的最早一个的启动时刻 = 区间上界;`None` = 本 pane 最晚
    pub next_start: Option<SystemTime>,
    /// 有 hook 身份的 Codex pane 已认领的会话 id(升序去重):这些会话一律不绑
    pub claimed: Vec<String>,
}

/// 启发式下本 pane 该镜像的 Codex 会话文件,返回 (路径, 比新用的时刻)。
fn codex_candidate(
    project_path: &str,
    started: Option<SystemTime>,
    peers: &CodexPeers,
) -> Option<(PathBuf, SystemTime)> {
    let sessions_dir = dirs::home_dir()?.join(".codex").join("sessions");
    codex_candidate_in(&sessions_dir, project_path, started, peers)
}

fn codex_candidate_in(
    sessions_dir: &Path,
    project_path: &str,
    started: Option<SystemTime>,
    peers: &CodexPeers,
) -> Option<(PathBuf, SystemTime)> {
    if !sessions_dir.exists() {
        return None;
    }
    let mut paths = Vec::new();
    ai_sessions::collect_codex_session_paths(sessions_dir, &mut paths);
    ai_sessions::sort_newest_session_paths(&mut paths, CODEX_MAX_SCAN);

    let normalized = windows_eq_key(project_path);
    let mut ours = paths.into_iter().filter_map(|path| {
        let meta = read_codex_meta(&path)?;
        (windows_eq_key(&meta.cwd) == normalized && !peers.claimed.contains(&meta.id))
            .then_some((path, meta))
    });
    match (peers.contested, started) {
        // 同项目还有别的无 hook Codex pane:按建会话时刻认领,时刻读不出的分不了,不要
        (true, Some(start)) => ours
            .filter_map(|(path, meta)| {
                let created = parse_rfc3339(&meta.timestamp)?;
                let mine = created >= start && peers.next_start.is_none_or(|end| created < end);
                mine.then_some((path, created))
            })
            .max_by_key(|(_, created)| *created),
        // 只有本 pane 在跑 Codex:项目里 mtime 最新的那个(原行为),早于本轮启动的不要
        _ => {
            let (path, _) = ours.next()?;
            fresh_since(mtime(&path).map(|t| (path, t)), started)
        }
    }
}

/// 丢弃早于 `min_mtime` 的候选:候选取的是项目内 mtime 最大者,它若早于锚点,
/// 项目里就不存在属于本轮会话的文件。锚点为 None(无法确定启动时刻)时不过滤。
fn fresh_since(
    candidate: Option<(PathBuf, SystemTime)>,
    min_mtime: Option<SystemTime>,
) -> Option<(PathBuf, SystemTime)> {
    match (candidate, min_mtime) {
        (Some((_, t)), Some(min)) if t < min => None,
        (candidate, _) => candidate,
    }
}

/// 项目的最新 grok 会话文件(`{组目录}/{session-id}/updates.jsonl`)。
/// grok 一个会话是一整个目录,这里只在项目命中的组目录里逐会话取 updates.jsonl。
fn newest_grok_file(project_path: &str) -> Option<(PathBuf, SystemTime)> {
    let mut newest: Option<(PathBuf, SystemTime)> = None;
    for group in ai_sessions::find_grok_cwd_dirs(project_path) {
        let Ok(entries) = fs::read_dir(&group) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(path) = ai_sessions::grok_updates_path(&dir) else {
                continue;
            };
            let Some(t) = mtime(&path) else { continue };
            if newest.as_ref().is_none_or(|(_, cur)| t > *cur) {
                newest = Some((path, t));
            }
        }
    }
    newest
}

/// 启发式绑定(pane 没有 hook 会话身份)的全部输入。
#[derive(Debug, Clone, Copy)]
pub struct HeuristicScope<'a> {
    /// 输入检测认出的 agent 名(`ai_session_agent`)
    pub agent: Option<&'a str>,
    /// 本轮 AI 会话的启动时刻:更早的文件属于以前的会话,一律不绑
    pub started: Option<SystemTime>,
    /// 同项目里其他 Codex pane 划给本 pane 的范围;只在本 pane 跑 Codex 时有内容
    pub codex_peers: &'a CodexPeers,
}

/// 启发式在哪几家的记录里找。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentFilter {
    /// 认不出 agent:各家里最新的那个(原行为)
    Any,
    /// 认得出:只找这一家 —— 各家比新会把同项目里别家 pane 的对话贴到这个 pane 上
    Only(MirrorAgent),
    /// 认得出但没有可解析的记录(opencode):一家都不找。调用方本该已经走了
    /// NoLog,这里再守一道
    Nothing,
}

fn agent_filter(agent: Option<&str>) -> AgentFilter {
    let Some(kind) = agent.and_then(AgentKind::parse) else {
        return AgentFilter::Any;
    };
    match kind {
        AgentKind::Claude => AgentFilter::Only(MirrorAgent::Claude),
        AgentKind::Codex => AgentFilter::Only(MirrorAgent::Codex),
        AgentKind::Grok => AgentFilter::Only(MirrorAgent::Grok),
        AgentKind::Omp => AgentFilter::Only(MirrorAgent::Omp),
        AgentKind::Pi => AgentFilter::Only(MirrorAgent::Pi),
        AgentKind::Agy => AgentFilter::Only(MirrorAgent::Agy),
        AgentKind::OpenCode => AgentFilter::Nothing,
    }
}

/// 解析 pane 所属项目当前应镜像的会话记录(没有 hook 身份时的启发式):
/// pane 的 agent 认得出就只看这一家,否则各家比新;一家之内取项目里最新的那个,
/// Codex 在同项目有多个 pane 时按 [`CodexPeers`] 分。
/// `scope.started` 是本轮 AI 会话的启动时刻:更早的文件属于以前的会话,一律不绑,
/// 宁可先给空镜像等新会话落盘(代价:`--resume` 恢复的旧记录在下一条消息前不显示)。
pub fn resolve_session_file(
    project_path: &str,
    scope: &HeuristicScope,
) -> Option<(PathBuf, MirrorAgent)> {
    let filter = agent_filter(scope.agent);
    if filter == AgentFilter::Nothing {
        return None;
    }
    let min_mtime = scope.started;
    let mut best: Option<(PathBuf, SystemTime, MirrorAgent)> = None;
    // 只对要找的那家做 IO;严格大于:同刻并列时保留先出现的(Claude > Codex > Grok)
    let mut consider = |agent: MirrorAgent, find: &dyn Fn() -> Option<(PathBuf, SystemTime)>| {
        if matches!(filter, AgentFilter::Only(only) if only != agent) {
            return;
        }
        let Some((path, t)) = find() else { return };
        if best.as_ref().is_none_or(|(_, cur, _)| t > *cur) {
            best = Some((path, t, agent));
        }
    };
    consider(MirrorAgent::Claude, &|| {
        fresh_since(newest_claude_file(project_path), min_mtime)
    });
    consider(MirrorAgent::Codex, &|| {
        codex_candidate(project_path, min_mtime, scope.codex_peers)
    });
    consider(MirrorAgent::Grok, &|| {
        fresh_since(newest_grok_file(project_path), min_mtime)
    });
    consider(MirrorAgent::Omp, &|| {
        fresh_since(
            ai_sessions::newest_omp_session_file(project_path),
            min_mtime,
        )
    });
    consider(MirrorAgent::Pi, &|| {
        fresh_since(ai_sessions::newest_pi_session_file(project_path), min_mtime)
    });
    // 只认主会话:同工作区的子代理 transcript 跑着时比主会话新
    consider(MirrorAgent::Agy, &|| {
        fresh_since(ai_sessions::newest_agy_transcript(project_path), min_mtime)
    });
    best.map(|(path, _, agent)| (path, agent))
}

/// session_id 白名单;拒绝任何可构成路径穿越或参数注入的字符——hook 端口与
/// 移动端输入都不可未经校验直接拼文件路径。口径与 `mt_ai::agent::session_id_ok` 对齐。
fn valid_session_id(id: &str) -> bool {
    mt_ai::agent::session_id_ok(id)
}

/// 在给定目录列表中定位 `<session_id>.jsonl`(Claude 会话文件名即 session id)。
fn claude_session_file_in(dirs: &[PathBuf], session_id: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(format!("{session_id}.jsonl")))
        .find(|p| p.is_file())
}

/// 先在项目桶里找;找不到再按 id 在 `projects_dir` 全部桶里精确找 —— 会话中途进了
/// git worktree 时 Claude Code 把 transcript 整份搬进 worktree 路径的桶、旧桶不留文件,
/// 只看项目桶镜像就成了空的(见 [`ai_sessions::find_claude_session_file_any_bucket_in`])。
fn claude_session_file_with_fallback(
    dirs: &[PathBuf],
    projects_dir: Option<&Path>,
    session_id: &str,
) -> Option<PathBuf> {
    claude_session_file_in(dirs, session_id)
        .or_else(|| ai_sessions::find_claude_session_file_any_bucket_in(projects_dir?, session_id))
}

/// 在 Codex sessions 目录中按头部 session_meta 的 id 定位会话文件。
///
/// 文件名 `rollout-<时刻>-<id>.jsonl` 本身带着 id:先按名字找、读头核对,不受
/// 「最新 [`CODEX_MAX_SCAN`] 个」的限制 —— Windows 上新版 Codex 追加写不刷新 mtime,
/// `codex resume` 恢复的旧会话按 mtime 排不进前 30。名字对不上(旧版命名、改过名)
/// 再退回按 mtime 读最新那批的头。
fn codex_session_file_in(sessions_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if !sessions_dir.exists() {
        return None;
    }
    let mut paths = Vec::new();
    ai_sessions::collect_codex_session_paths(sessions_dir, &mut paths);
    let has_id = |path: &Path| read_codex_meta(path).is_some_and(|meta| meta.id == session_id);
    let suffix = format!("-{session_id}.jsonl");
    if let Some(path) = paths.iter().find(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(&suffix))
            && has_id(path)
    }) {
        return Some(path.clone());
    }
    ai_sessions::sort_newest_session_paths(&mut paths, CODEX_MAX_SCAN);
    paths.into_iter().find(|path| has_id(path))
}

/// 按 hook 上报的会话身份精确定位记录文件——同项目多个 AI pane 各绑各的
/// 会话,不再共同镜像"项目最新"。文件尚未落盘(首条消息前)返回 None。
pub fn resolve_session_file_by_id(
    project_path: &str,
    agent: Option<&str>,
    session_id: &str,
) -> Option<(PathBuf, MirrorAgent)> {
    if !valid_session_id(session_id) {
        return None;
    }
    // 识别口径统一在 mt-ai 的 agent 表(缺省 / 空串按 Claude;opencode 没有
    // 记录格式 → None)
    match AgentKind::from_session_agent(agent)? {
        AgentKind::Codex => {
            let sessions_dir = dirs::home_dir()?.join(".codex").join("sessions");
            codex_session_file_in(&sessions_dir, session_id).map(|p| (p, MirrorAgent::Codex))
        }
        AgentKind::Grok => {
            let dir = ai_sessions::find_grok_session_dir(project_path, session_id)?;
            ai_sessions::grok_updates_path(&dir).map(|p| (p, MirrorAgent::Grok))
        }
        AgentKind::Omp => ai_sessions::find_omp_session_file(project_path, session_id)
            .map(|p| (p, MirrorAgent::Omp)),
        AgentKind::Pi => ai_sessions::find_pi_session_file(project_path, session_id)
            .map(|p| (p, MirrorAgent::Pi)),
        AgentKind::Claude => {
            let dirs = ai_sessions::find_claude_project_dirs(project_path);
            let projects_dir = ai_sessions::claude_projects_dir();
            claude_session_file_with_fallback(&dirs, projects_dir.as_deref(), session_id)
                .map(|p| (p, MirrorAgent::Claude))
        }
        AgentKind::OpenCode => None,
        // transcript 在全局 `brain/<id>/` 下,按 id 直达,不按项目找
        AgentKind::Agy => {
            ai_sessions::find_agy_transcript(session_id).map(|p| (p, MirrorAgent::Agy))
        }
    }
}

/// 读取并解析一条本机历史会话的完整镜像消息序列(供移动端只读预览与分页)。
///
/// - **pi / OMP**：走 `mt_ai::sessions::get_ai_session_content`，按 `parentId` /
///   `activeLeafId` 重放当前活动对话分支(避免把历史选枝里的非活动分支或后台记录混入)；
/// - **Claude / Codex / Grok / agy**：优先复用 [`resolve_session_file_by_id`] +
///   [`parse_whole_file`] + [`MirrorParser::finish`]，保留工具活动折叠行与提问记录，
///   找不到或读失败时再回落 `get_ai_session_content`。
pub fn parse_session_history_messages(
    project_path: &str,
    agent: &str,
    session_id: &str,
) -> Result<Vec<MirrorMessage>, String> {
    if !valid_session_id(session_id) {
        return Err("invalid session id".into());
    }
    let kind = AgentKind::parse(agent).ok_or_else(|| format!("unsupported agent: {agent}"))?;
    if !matches!(kind, AgentKind::Pi | AgentKind::Omp)
        && let Some((path, mirror_agent)) =
            resolve_session_file_by_id(project_path, Some(kind.key()), session_id)
    {
        let mut parser = MirrorParser::new(mirror_agent, project_path);
        if let Some((mut msgs, _)) = parse_whole_file(&path, &mut parser) {
            msgs.extend(parser.finish());
            return Ok(msgs);
        }
    }
    let raw = ai_sessions::get_ai_session_content(
        kind.key().to_string(),
        session_id.to_string(),
        project_path.to_string(),
        None,
    )?;
    Ok(raw
        .into_iter()
        .enumerate()
        .map(|(seq, m)| MirrorMessage {
            seq: seq as u64,
            source: if m.role == "user" {
                "desktop".into()
            } else {
                "assistant".into()
            },
            content: m.content,
            timestamp: m.timestamp,
            ..Default::default()
        })
        .collect())
}

/// 换绑时整份解析每次读多少字节。
const REBIND_CHUNK: usize = 256 * 1024;

/// 换绑:从头把整份会话记录解析一遍。**分块读、边读边喂**,原始字节同一时刻只有
/// 一块在内存里 —— 此前是 `read_to_end` 整份读进来再喂,Claude 的长会话记录实测
/// 能到 19 MB,每次换绑就是一份等大的临时分配。
///
/// **为什么不只读尾部**:镜像要的是整段对话 —— seq 在一次绑定内从 0 连续编号,
/// 移动端上拉分页一直翻得到第一条([`history_slice`] 的下标就是 seq);挂起提问的
/// 作答对账、grok 的分片状态机也都要从头走一遍才对得上。只读尾部这三样全会走样,
/// 所以省的是「整份字节同时在内存」,不是「整份都要解析」。
///
/// 返回 (解析出的全部消息, 读到文件尾的游标 = 之后增量泵的起点);打不开 / 读失败
/// 返回 None(调用方下一轮重试)。
pub fn parse_whole_file(
    path: &Path,
    parser: &mut MirrorParser,
) -> Option<(Vec<MirrorMessage>, TailCursor)> {
    parse_whole_file_chunked(path, parser, REBIND_CHUNK)
}

fn parse_whole_file_chunked(
    path: &Path,
    parser: &mut MirrorParser,
    chunk: usize,
) -> Option<(Vec<MirrorMessage>, TailCursor)> {
    let mut file = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; chunk.max(1)];
    let mut cursor = TailCursor::default();
    let mut out = Vec::new();
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        cursor.advance(&buf[..n]);
        out.extend(parser.feed(&buf[..n]));
    }
    Some((out, cursor))
}

/// 续读锚的长度。一行 JSON 的尾巴(时间戳、id、收尾括号)几十字节里就有足够的
/// 区分度;整份重写之后同一偏移前恰好还是原来这些字节,概率可以忽略。
const TAIL_ANCHOR_LEN: usize = 64;

/// 增量读的游标:读到哪(偏移)+ 偏移之前最后一小段原文(续读锚)。
///
/// 只比长度挡不住「整份重写」:agy 压缩上下文时把 transcript 整份重写,新内容可能
/// 比旧偏移还长,从旧偏移接着读就是半截乱行、前文全对不上。所以续读前先核对锚还在
/// 原处。追加写的记录(其余几家)前文不变,锚恒等,代价只是每次多读几十字节。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailCursor {
    offset: u64,
    /// 不变量:`anchor.len() <= offset`,且就是文件 `[offset - len, offset)` 的原文
    anchor: Vec<u8>,
}

impl TailCursor {
    /// 已读到的字节数。
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// 吞下紧接着偏移读到的一段:偏移后移,锚换成新的最后 [`TAIL_ANCHOR_LEN`] 字节。
    fn advance(&mut self, bytes: &[u8]) {
        self.offset += bytes.len() as u64;
        if bytes.len() >= TAIL_ANCHOR_LEN {
            self.anchor.clear();
            self.anchor
                .extend_from_slice(&bytes[bytes.len() - TAIL_ANCHOR_LEN..]);
        } else {
            self.anchor.extend_from_slice(bytes);
            let excess = self.anchor.len().saturating_sub(TAIL_ANCHOR_LEN);
            self.anchor.drain(..excess);
        }
    }
}

/// 从游标处读到文件尾,返回新字节(没有新内容时为空)并推进游标。
///
/// 文件比偏移短(被截断)、或偏移之前的原文对不上(被整份重写)返回 None,游标不动
/// —— 调用方应清掉运行态、从头重新绑定。
pub fn read_appended(path: &Path, cursor: &mut TailCursor) -> Option<Vec<u8>> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len < cursor.offset {
        return None;
    }
    // 从锚的起点读:锚与新字节一次读回来,省一次 seek
    let start = cursor.offset - cursor.anchor.len() as u64;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    if !buf.starts_with(&cursor.anchor) {
        return None;
    }
    let fresh = buf.split_off(cursor.anchor.len());
    cursor.advance(&fresh);
    Some(fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用项目根:既有用例的路径都不在它下面,目标按原文断言。
    const PROJECT: &str = r"D:\proj";

    fn claude_line(role: &str, text: &str, ts: &str) -> String {
        format!(
            r#"{{"type":"{role}","message":{{"role":"{role}","content":[{{"type":"text","text":"{text}"}}]}},"timestamp":"{ts}"}}"#
        )
    }

    /// grok 把一条消息拆成任意多个 chunk 行:必须攒到边界才产出一条,
    /// 否则一句回答会在镜像里碎成几十条。
    #[test]
    fn parser_joins_grok_chunks_into_one_message() {
        let mut parser = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        let chunk = |tag: &str, text: &str, ts: u64| {
            format!(
                r#"{{"timestamp":{ts},"method":"session/update","params":{{"sessionId":"s","update":{{"sessionUpdate":"{tag}","content":{{"type":"text","text":"{text}"}}}}}}}}"#
            )
        };
        let data = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            chunk("user_message_chunk", "fix ", 1_800_000_000),
            chunk("user_message_chunk", "the bug", 1_800_000_001),
            // 工具调用是边界:用户消息在此收尾
            r#"{"timestamp":1800000002,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","title":"read_file"}}}"#,
            chunk("agent_message_chunk", "done", 1_800_000_003),
            chunk("agent_message_chunk", " ✅", 1_800_000_004),
            // 回合收尾(xAI 扩展轨)同样是边界:AI 回复在此收尾
            r#"{"timestamp":1800000005,"method":"_x.ai/session/update","params":{"sessionId":"s","update":{"sessionUpdate":"turn_completed","stop_reason":"end_turn"}}}"#,
        );
        let msgs = parser.feed(data.as_bytes());
        // 文本两条 + 边界那次工具调用本身的工具活动行
        assert_eq!(msgs.len(), 3, "chunk 未合并: {msgs:?}");
        assert_eq!(msgs[0].source, "desktop");
        assert_eq!(msgs[0].content, "fix the bug");
        assert_eq!(msgs[0].seq, 0);
        assert_eq!(msgs[1].kind.as_deref(), Some("tool"));
        assert_eq!(msgs[1].tool_name.as_deref(), Some("read_file"));
        assert_eq!(msgs[1].seq, 1);
        assert_eq!(msgs[2].source, "assistant");
        assert_eq!(msgs[2].content, "done ✅");
        assert_eq!(msgs[2].seq, 2);
        // 时间戳取该消息**第一个** chunk 的时刻
        assert!(
            msgs[0].timestamp.starts_with("2027-01-15T"),
            "{}",
            msgs[0].timestamp
        );
    }

    /// 宿主注入的回合(工具结果/系统提醒)与 `!bash` 直通命令的回显都不是
    /// 用户说的话,镜像里不该出现——与 grok 自身的提示词抽取口径一致。
    #[test]
    fn parser_skips_grok_injected_user_chunks() {
        let mut parser = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        let data = concat!(
            r#"{"timestamp":1,"method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"tool result"},"_meta":{"hostTurn":true}}}}"#,
            "\n",
            r#"{"timestamp":2,"method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"ls -la","_meta":{"bash_command":"ls -la"}}}}}"#,
            "\n",
            r#"{"timestamp":3,"method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"real prompt"}}}}"#,
            "\n",
            r#"{"timestamp":4,"method":"session/update","params":{"update":{"sessionUpdate":"tool_call"}}}"#,
            "\n",
        );
        let msgs = parser.feed(data.as_bytes());
        assert_eq!(msgs.len(), 1, "注入行未被跳过: {msgs:?}");
        assert_eq!(msgs[0].content, "real prompt");
    }

    /// 半行拼接对 grok 同样成立(轮询按字节读,行边界不保证)
    #[test]
    fn parser_handles_grok_partial_line_across_chunks() {
        let mut parser = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        let line = r#"{"timestamp":9,"method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"split me"}}}}"#;
        let bytes = format!("{line}\n");
        let (head, tail) = bytes.as_bytes().split_at(bytes.len() / 2);
        assert!(parser.feed(head).is_empty(), "半行不应产出消息");
        // 补齐后仍在缓冲(等边界),再喂一个边界行才收尾
        assert!(parser.feed(tail).is_empty());
        let out = parser.feed(
            b"{\"method\":\"session/update\",\"params\":{\"update\":{\"sessionUpdate\":\"tool_call\"}}}\n",
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].content, "split me");
        assert_eq!(out[0].seq, 0);
    }

    /// 静态历史文件末尾没有 `\n` 或 grok 最后一条未跟边界行时,`finish()` 必须冲出。
    #[test]
    fn parser_finish_flushes_trailing_grok_and_partial_line() {
        let mut grok = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        let tail = r#"{"timestamp":10,"method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"final answer"}}}}"#;
        assert!(grok.feed(tail.as_bytes()).is_empty());
        let flushed = grok.finish();
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].source, "assistant");
        assert_eq!(flushed[0].content, "final answer");
        assert_eq!(flushed[0].seq, 0);

        let mut claude = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let no_nl = claude_line("user", "last without newline", "2026-11-21T08:00:00Z");
        assert!(claude.feed(no_nl.as_bytes()).is_empty());
        let flushed = claude.finish();
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].content, "last without newline");
    }

    #[test]
    fn parser_labels_sources_and_skips_noise() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let data = format!(
            "{}\n{}\n{}\n{}\n",
            claude_line("user", "fix the bug", "2026-07-24T10:00:00Z"),
            r#"{"type":"summary","summary":"noise line"}"#,
            claude_line("assistant", "done", "2026-07-24T10:01:00Z"),
            "not json at all",
        );
        let msgs = parser.feed(data.as_bytes());
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].source, "desktop");
        assert_eq!(msgs[0].content, "fix the bug");
        assert_eq!(msgs[0].seq, 0);
        assert_eq!(msgs[1].source, "assistant");
        assert_eq!(msgs[1].content, "done");
        assert_eq!(msgs[1].seq, 1);
    }

    // ── agent 提问(AskUserQuestion)镜像 ──

    /// assistant 行:说明文字 + 两题里取一题的 AskUserQuestion。
    fn question_line() -> String {
        r#"{"type":"assistant","timestamp":"2026-09-01T03:30:00Z","message":{"role":"assistant","content":[{"type":"text","text":"先确认方案。"},{"type":"tool_use","id":"toolu_q1","name":"AskUserQuestion","input":{"questions":[{"question":"选哪个?","header":"方案","options":[{"label":"方案A","description":"稳"},{"label":"方案B","description":"快"},{"label":"方案C","description":""}],"multiSelect":false}]}}]}}"#.to_string()
    }

    /// 作答行:tool_result + 顶层 answers 映射。
    fn answer_line() -> String {
        r#"{"type":"user","timestamp":"2026-09-01T03:31:00Z","message":{"role":"user","content":[{"type":"tool_result","content":"answered","tool_use_id":"toolu_q1"}]},"toolUseResult":{"answers":{"选哪个?":"方案B"}}}"#.to_string()
    }

    /// 同一 assistant 行产出说明文字 + 提问卡片两条;卡片带结构化题目与
    /// 纯文本兜底,且随即可点选作答。
    #[test]
    fn parser_emits_question_card_beside_text() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let msgs = parser.feed(format!("{}\n", question_line()).as_bytes());
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert_eq!(msgs[0].content, "先确认方案。");
        assert_eq!(msgs[0].kind, None);
        let card = &msgs[1];
        assert_eq!(card.seq, 1);
        assert_eq!(card.source, "assistant");
        assert_eq!(card.kind.as_deref(), Some("question"));
        assert_eq!(card.question_id.as_deref(), Some("toolu_q1"));
        assert_eq!(card.questions.len(), 1);
        // 3 个结构化选项 + 追加的「Other」兜底项(TUI 有、记录里没有)
        assert_eq!(card.questions[0].options.len(), 4);
        assert_eq!(card.questions[0].options[3].label, "Other");
        assert!(!card.questions[0].multi_select);
        // 兜底文本:标签 + 题目 + 编号选项(有描述的带描述)
        assert_eq!(
            card.content,
            "[方案] 选哪个?\n1. 方案A — 稳\n2. 方案B — 快\n3. 方案C\n4. Other"
        );

        // 点选第 2 项(下标 1):↓×1 + 回车;写入成功后推进进度
        let keys = parser
            .answer_keys(1, "toolu_q1", 0, 1)
            .expect("提问应挂起可作答");
        assert_eq!(keys.keys, "\x1b[B\r");
        assert_eq!(keys.label, "方案B");
        // 未 mark_answered 前重复校验仍通过(写失败可重试)
        assert!(parser.answer_keys(1, "toolu_q1", 0, 1).is_some());
        parser.mark_answered(1);
        // 单题作答完毕:题序推进后不再接受
        assert!(parser.answer_keys(1, "toolu_q1", 0, 0).is_none());
    }

    /// tool_result 回流:产出已作答标记(指回卡片 seq,选中项在结构化 labels,
    /// content 只是兜底文本),挂起随之清除。
    #[test]
    fn parser_marks_question_answered_on_tool_result() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        parser.feed(format!("{}\n", question_line()).as_bytes());
        let msgs = parser.feed(format!("{}\n", answer_line()).as_bytes());
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        let marker = &msgs[0];
        assert_eq!(marker.kind.as_deref(), Some("questionAnswered"));
        assert_eq!(marker.ref_seq, Some(1));
        assert_eq!(marker.labels, vec!["方案B".to_string()]);
        assert_eq!(marker.content, "方案B");
        assert_eq!(marker.source, "desktop");
        assert!(
            parser.answer_keys(1, "toolu_q1", 0, 0).is_none(),
            "已作答不可再点选"
        );
    }

    /// 与提问并行的**别家工具**回执行不代表提问已了结:不能清挂起,
    /// 否则桌面还在等作答、移动端却只能收 QuestionNotPending。
    #[test]
    fn parser_keeps_pending_on_unrelated_tool_result() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        parser.feed(format!("{}\n", question_line()).as_bytes());
        let unrelated = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"file list...","tool_use_id":"toolu_other"}]}}"#;
        let msgs = parser.feed(format!("{unrelated}\n").as_bytes());
        assert!(msgs.is_empty(), "别家回执不产出消息也不发标记: {msgs:?}");
        assert!(
            parser.answer_keys(1, "toolu_q1", 0, 0).is_some(),
            "提问应仍挂起可作答"
        );
    }

    /// Esc 打断落下的 is_error 回执不是用户的选择:标记 labels 留空
    /// (移动端显示中性「已处理」),挂起清除。
    #[test]
    fn parser_marks_interrupted_question_as_handled() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        parser.feed(format!("{}\n", question_line()).as_bytes());
        let interrupted = r#"{"type":"user","timestamp":"2026-09-01T03:33:00Z","message":{"role":"user","content":[{"type":"tool_result","content":"The user doesn't want to proceed","is_error":true,"tool_use_id":"toolu_q1"}]}}"#;
        let msgs = parser.feed(format!("{interrupted}\n").as_bytes());
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind.as_deref(), Some("questionAnswered"));
        assert!(msgs[0].labels.is_empty(), "打断不该伪装成有选中项");
        assert_eq!(msgs[0].content, "");
        assert!(parser.answer_keys(1, "toolu_q1", 0, 0).is_none());
    }

    /// 打断也可能只落一条 user 文本(无 tool_result):真实用户文本一律清挂起,
    /// 否则卡片按钮会对着一个已消失的 TUI 注入按键。
    #[test]
    fn parser_clears_pending_on_user_interrupt() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        parser.feed(format!("{}\n", question_line()).as_bytes());
        assert!(parser.answer_keys(1, "toolu_q1", 0, 0).is_some());
        let msgs = parser.feed(
            format!(
                "{}\n",
                claude_line("user", "算了,先不选", "2026-09-01T03:32:00Z")
            )
            .as_bytes(),
        );
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind, None, "打断不产出已作答标记");
        assert!(parser.answer_keys(1, "toolu_q1", 0, 0).is_none());
    }

    /// 回合中途的系统注入(isMeta 的 skill 正文、本地命令输出、后台任务通知)
    /// 不是用户作答:不进镜像、不占 seq,卡片仍挂起可点选。
    #[test]
    fn parser_keeps_pending_on_injected_claude_lines() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        parser.feed(format!("{}\n", question_line()).as_bytes());
        let injected = [
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: C:\\skills\\demo"}]},"timestamp":"2026-09-01T03:30:10Z"}"#,
            r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>Set model to opus</local-command-stdout>"},"timestamp":"2026-09-01T03:30:11Z"}"#,
            r#"{"type":"user","origin":{"kind":"task-notification"},"message":{"role":"user","content":"<task-notification>\n<status>completed</status>\n</task-notification>"},"timestamp":"2026-09-01T03:30:12Z"}"#,
        ];
        for line in injected {
            let msgs = parser.feed(format!("{line}\n").as_bytes());
            assert!(msgs.is_empty(), "注入不进镜像: {msgs:?}");
        }
        assert!(
            parser.answer_keys(1, "toolu_q1", 0, 1).is_some(),
            "注入行不清挂起"
        );
        // 被滤掉的注入不消耗 seq:下一条正文接着卡片编号
        let next = parser.feed(format!("{}\n", answer_line()).as_bytes());
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].seq, 2);
    }

    /// 斜杠命令是用户动作:以键入形态(`/x args`)进镜像,并清挂起。
    #[test]
    fn parser_shows_slash_command_and_clears_pending() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        parser.feed(format!("{}\n", question_line()).as_bytes());
        let command = r#"{"type":"user","message":{"role":"user","content":"<command-name>/model</command-name>\n            <command-message>model</command-message>\n            <command-args>opus</command-args>"},"timestamp":"2026-09-01T03:32:00Z"}"#;
        let msgs = parser.feed(format!("{command}\n").as_bytes());
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert_eq!(msgs[0].content, "/model opus");
        assert_eq!(msgs[0].source, "desktop");
        assert!(parser.answer_keys(1, "toolu_q1", 0, 0).is_none());
    }

    /// Codex 提问行(request_user_input 的 function_call,arguments 是 JSON 字符串)。
    fn codex_question_line() -> String {
        r#"{"timestamp":"t1","type":"response_item","payload":{"type":"function_call","name":"request_user_input","arguments":"{\"questions\":[{\"header\":\"测试选择\",\"id\":\"test_choice\",\"question\":\"测哪个?\",\"options\":[{\"label\":\"方案A\",\"description\":\"稳\"},{\"label\":\"方案B\",\"description\":\"\"}]}]}","call_id":"call_q1"}}"#.to_string()
    }

    fn codex_user_line(text: &str) -> String {
        format!(
            r#"{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":{}}}]}}}}"#,
            serde_json::to_string(text).unwrap()
        )
    }

    /// Codex 提问出卡 + 点选作答按键与 Claude 同一套(↓×n + 回车)。
    #[test]
    fn parser_codex_question_card_and_answer_keys() {
        let mut parser = MirrorParser::new(MirrorAgent::Codex, PROJECT);
        let msgs = parser.feed(format!("{}\n", codex_question_line()).as_bytes());
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        let card = &msgs[0];
        assert_eq!(card.kind.as_deref(), Some("question"));
        assert_eq!(card.question_id.as_deref(), Some("call_q1"));
        assert_eq!(card.questions.len(), 1);
        // 2 个结构化选项 + 追加的「None of the above」兜底项
        assert_eq!(card.questions[0].options.len(), 3);
        assert_eq!(card.questions[0].options[2].label, "None of the above");
        assert!(!card.questions[0].multi_select);

        let keys = parser
            .answer_keys(0, "call_q1", 0, 1)
            .expect("提问应挂起可作答");
        assert_eq!(keys.keys, "\x1b[B\r");
        assert_eq!(keys.label, "方案B");
        // 兜底项也可点选:↓×2 + 回车
        let none = parser.answer_keys(0, "call_q1", 0, 2).unwrap();
        assert_eq!(none.keys, "\x1b[B\x1b[B\r");
        assert_eq!(none.label, "None of the above");
    }

    /// Esc 打断的回执("aborted by user …")不是用户的选择:标记 labels 留空。
    #[test]
    fn parser_codex_abort_marks_handled() {
        let mut parser = MirrorParser::new(MirrorAgent::Codex, PROJECT);
        parser.feed(format!("{}\n", codex_question_line()).as_bytes());
        let abort = r#"{"timestamp":"t2","type":"response_item","payload":{"type":"function_call_output","call_id":"call_q1","output":"aborted by user after 32.9s"}}"#;
        let msgs = parser.feed(format!("{abort}\n").as_bytes());
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert_eq!(msgs[0].kind.as_deref(), Some("questionAnswered"));
        assert_eq!(msgs[0].ref_seq, Some(0));
        assert!(msgs[0].labels.is_empty(), "打断不该伪装成有选中项");
        assert!(parser.answer_keys(0, "call_q1", 0, 0).is_none());
    }

    /// 模式门禁回执(Default 模式下工具不可用):卡片立即失效,不可再点选。
    #[test]
    fn parser_codex_mode_gate_marks_handled() {
        let mut parser = MirrorParser::new(MirrorAgent::Codex, PROJECT);
        parser.feed(format!("{}\n", codex_question_line()).as_bytes());
        let gate = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_q1","output":"request_user_input is unavailable in Default mode"}}"#;
        let msgs = parser.feed(format!("{gate}\n").as_bytes());
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].labels.is_empty());
        assert!(parser.answer_keys(0, "call_q1", 0, 0).is_none());
    }

    /// 别家工具(exec 等)的回执不清挂起,与 Claude 侧同语义。
    #[test]
    fn parser_codex_keeps_pending_on_unrelated_output() {
        let mut parser = MirrorParser::new(MirrorAgent::Codex, PROJECT);
        parser.feed(format!("{}\n", codex_question_line()).as_bytes());
        let unrelated = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_other","output":"ls done"}}"#;
        let msgs = parser.feed(format!("{unrelated}\n").as_bytes());
        assert!(msgs.is_empty(), "{msgs:?}");
        assert!(parser.answer_keys(0, "call_q1", 0, 0).is_some());
    }

    /// 系统注入的 user 行(# AGENTS.md / <turn_aborted>)不进镜像,
    /// 但仍算用户动作——挂起提问照清;真实用户文本正常产出。
    #[test]
    fn parser_codex_filters_injected_noise() {
        let mut parser = MirrorParser::new(MirrorAgent::Codex, PROJECT);
        let noise = format!(
            "{}\n{}\n",
            codex_user_line("# AGENTS.md instructions for D:\\Git\\mini-term\n\n<INSTRUCTIONS>…"),
            codex_user_line("<turn_aborted>\nThe user interrupted…\n</turn_aborted>")
        );
        assert!(parser.feed(noise.as_bytes()).is_empty(), "注入噪声不进镜像");

        // 被滤掉的噪声不消耗 seq:卡片取 seq 0
        parser.feed(format!("{}\n", codex_question_line()).as_bytes());
        assert!(parser.answer_keys(0, "call_q1", 0, 0).is_some());
        let msgs = parser.feed(
            format!(
                "{}\n",
                codex_user_line("<turn_aborted>\n打断标记\n</turn_aborted>")
            )
            .as_bytes(),
        );
        assert!(msgs.is_empty(), "{msgs:?}");
        assert!(
            parser.answer_keys(0, "call_q1", 0, 0).is_none(),
            "注入的打断标记也该清挂起"
        );

        let real = parser.feed(format!("{}\n", codex_user_line("真实输入")).as_bytes());
        assert_eq!(real.len(), 1);
        assert_eq!(real[0].content, "真实输入");
    }

    /// Grok 提问富化行(tool_call_update + variant 判别;形状取自真机 updates.jsonl)。
    /// ⚠️ tool_call 首行是流式草稿,内容可能与 TUI 渲染的整个不同,不作出卡依据。
    fn grok_question_line() -> String {
        r#"{"timestamp":1788249733,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"call-g1","kind":"other","title":"Ask: 接下来做什么？","rawInput":{"variant":"AskUserQuestion","questions":[{"question":"接下来做什么？","options":[{"label":"继续镜像工作","description":"继续处理改动"},{"label":"其他","description":"请说明"}],"multiSelect":null}]}}}}"#.to_string()
    }

    /// Grok 提问出卡 + 点选作答:结构化选项走 ↓×n+回车,自由输入兜底项走热键 z;
    /// completed 回执从 UserAnswered.message 扫出选中项做高亮对账。
    #[test]
    fn parser_grok_question_card_and_answered_labels() {
        let mut parser = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        let msgs = parser.feed(format!("{}\n", grok_question_line()).as_bytes());
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        let card = &msgs[0];
        assert_eq!(card.kind.as_deref(), Some("question"));
        assert_eq!(card.question_id.as_deref(), Some("call-g1"));
        // 2 个结构化选项 + 追加的「z. Type your answer here」自由输入兜底项
        assert_eq!(card.questions[0].options.len(), 3);
        assert_eq!(card.questions[0].options[2].label, "Type your answer here");

        let keys = parser.answer_keys(0, "call-g1", 0, 0).unwrap();
        assert_eq!(keys.keys, "\r");
        // 自由输入项不吃方向键(↓×N 会停在最后一个编号项误交):注入热键 z
        let free = parser.answer_keys(0, "call-g1", 0, 2).unwrap();
        assert_eq!(free.keys, "z");
        assert_eq!(free.label, "Type your answer here");

        let answered = r#"{"timestamp":1788249746,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"call-g1","status":"completed","rawOutput":{"type":"AskUserQuestion","UserAnswered":{"message":"User has answered your questions: \"接下来做什么？\"=\"继续镜像工作\". You can now continue."}}}}}"#;
        let marks = parser.feed(format!("{answered}\n").as_bytes());
        assert_eq!(marks.len(), 1, "{marks:?}");
        assert_eq!(marks[0].kind.as_deref(), Some("questionAnswered"));
        assert_eq!(marks[0].ref_seq, Some(0));
        assert_eq!(marks[0].labels, vec!["继续镜像工作".to_string()]);
        assert!(parser.answer_keys(0, "call-g1", 0, 0).is_none());
    }

    /// 首行即出卡(富化行要等提问了结才落盘,等它卡片永远晚到);
    /// 富化行到来时同 call_id 已挂起,不重复出卡;
    /// 无 UserAnswered 的 completed 回执按打断处理(labels 留空)。
    #[test]
    fn parser_grok_no_duplicate_card_and_declined_marks_handled() {
        let mut parser = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        let first = r#"{"timestamp":1788249699,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"call-g1","title":"ask_user_question","rawInput":{"questions":[{"question":"接下来做什么？","options":[{"label":"继续镜像工作","description":"继续处理改动"},{"label":"其他","description":"请说明"}]}]}}}}"#;
        let msgs = parser.feed(format!("{first}\n").as_bytes());
        assert_eq!(msgs.len(), 1, "首行即出卡: {msgs:?}");
        assert_eq!(msgs[0].kind.as_deref(), Some("question"));
        assert!(
            parser
                .feed(format!("{}\n", grok_question_line()).as_bytes())
                .is_empty(),
            "富化行不重复出卡"
        );

        let declined = r#"{"timestamp":1788249750,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"call-g1","status":"completed","rawOutput":{"type":"AskUserQuestion"}}}}"#;
        let marks = parser.feed(format!("{declined}\n").as_bytes());
        assert_eq!(marks.len(), 1);
        assert!(marks[0].labels.is_empty(), "拒答/打断不该伪装成有选中项");
        assert!(parser.answer_keys(0, "call-g1", 0, 0).is_none());
    }

    /// Grok 用户消息(分片攒出)成形即清挂起;正文消息照常产出。
    #[test]
    fn parser_grok_user_message_clears_pending() {
        let mut parser = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        parser.feed(format!("{}\n", grok_question_line()).as_bytes());
        assert!(parser.answer_keys(0, "call-g1", 0, 0).is_some());
        let chunk = r#"{"timestamp":1788249800,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"算了,先看代码"}}}}"#;
        let boundary = r#"{"timestamp":1788249801,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"ok"}}}}"#;
        let msgs = parser.feed(format!("{chunk}\n{boundary}\n").as_bytes());
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert_eq!(msgs[0].content, "算了,先看代码");
        assert!(
            parser.answer_keys(0, "call-g1", 0, 0).is_none(),
            "用户消息成形即清挂起"
        );
    }

    /// 作答校验的负路径:错 seq / 身份不符 / 越界选项 / 乱序题号 / 多选题一律拒绝。
    #[test]
    fn answer_keys_rejects_invalid_requests() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        parser.feed(format!("{}\n", question_line()).as_bytes());
        assert!(
            parser.answer_keys(0, "toolu_q1", 0, 0).is_none(),
            "seq 0 是文字消息不是提问"
        );
        assert!(
            parser.answer_keys(99, "toolu_q1", 0, 0).is_none(),
            "不存在的 seq"
        );
        assert!(
            parser.answer_keys(1, "toolu_stale", 0, 0).is_none(),
            "提问身份不符(换绑后 seq 碰撞的防线)"
        );
        // 下标 3 是追加的「Other」兜底项,合法;4 才越界
        assert!(
            parser.answer_keys(1, "toolu_q1", 0, 3).is_some(),
            "Other 兜底项可点选"
        );
        assert!(
            parser.answer_keys(1, "toolu_q1", 0, 4).is_none(),
            "选项越界"
        );
        assert!(
            parser.answer_keys(1, "toolu_q1", 1, 0).is_none(),
            "题号越界/乱序"
        );

        // 多选题只展示不可点选
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let multi = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_m","name":"AskUserQuestion","input":{"questions":[{"question":"启用哪些?","header":"","options":[{"label":"甲","description":""},{"label":"乙","description":""}],"multiSelect":true}]}}]}}"#;
        let msgs = parser.feed(format!("{multi}\n").as_bytes());
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind.as_deref(), Some("question"));
        assert!(
            parser.answer_keys(0, "toolu_m", 0, 0).is_none(),
            "多选题不可点选"
        );
    }

    #[test]
    fn parser_handles_partial_line_across_chunks() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let line = claude_line("user", "incremental boundary", "2026-07-24T10:00:00Z");
        let bytes = format!("{line}\n");
        let (head, tail) = bytes.as_bytes().split_at(bytes.len() / 2);

        // 第一块只含半行:不产出消息,也不丢字节
        let first = parser.feed(head);
        assert!(first.is_empty(), "半行不应产出消息");

        // 第二块补齐:恰好产出一条,无重复无丢失
        let second = parser.feed(tail);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].content, "incremental boundary");
        assert_eq!(second[0].seq, 0);

        // 后续消息 seq 连续
        let third = parser.feed(format!("{}\n", claude_line("assistant", "ok", "")).as_bytes());
        assert_eq!(third[0].seq, 1);
    }

    #[test]
    fn parser_codex_lines() {
        let mut parser = MirrorParser::new(MirrorAgent::Codex, PROJECT);
        let data = concat!(
            r#"{"type":"session_meta","payload":{"id":"x","cwd":"D:\\proj"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":"hello"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"role":"assistant","content":[{"type":"output_text","text":"world"}]}}"#,
            "\n",
        );
        let msgs = parser.feed(data.as_bytes());
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].source, "desktop");
        assert_eq!(msgs[1].source, "assistant");
        assert_eq!(msgs[1].content, "world");
    }
    #[test]
    fn parser_omp_messages_question_and_answer() {
        let mut parser = MirrorParser::new(MirrorAgent::Omp, PROJECT);
        let data = concat!(
            r#"{"type":"message","timestamp":"t0","message":{"role":"user","content":[{"type":"text","text":"help me"}]}}"#,
            "\n",
            r#"{"type":"message","timestamp":"t1","message":{"role":"assistant","content":[{"type":"text","text":"choose first"},{"type":"toolCall","id":"ask-1","name":"ask","arguments":{"questions":[{"id":"q1","question":"Which?","header":"Plan","options":[{"label":"A","description":"safe"},{"label":"B","description":"fast"}],"multi":false,"recommended":1}]}}]}}"#,
            "\n",
        );
        let msgs = parser.feed(data.as_bytes());
        assert_eq!(msgs.len(), 3, "{msgs:?}");
        assert_eq!(msgs[0].source, "desktop");
        assert_eq!(msgs[1].content, "choose first");
        assert_eq!(msgs[2].kind.as_deref(), Some("question"));
        assert_eq!(parser.answer_keys(2, "ask-1", 0, 1).unwrap().keys, "\r");

        // recommended=1,选 B 直接回车;选 A 先向上一次。
        assert_eq!(
            parser.answer_keys(2, "ask-1", 0, 0).unwrap().keys,
            "\x1b[A\r"
        );
        assert_eq!(
            parser.answer_keys(2, "ask-1", 0, 2).unwrap().label,
            "Other (type your own)"
        );

        let answered = r#"{"type":"message","timestamp":"t2","message":{"role":"toolResult","toolCallId":"ask-1","toolName":"ask","details":{"question":"Which?","selectedOptions":["B"],"multi":false}}}"#;
        let marks = parser.feed(format!("{answered}\n").as_bytes());
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].kind.as_deref(), Some("questionAnswered"));
        assert_eq!(marks[0].ref_seq, Some(2));
        assert_eq!(marks[0].labels, ["B"]);
    }

    /// pi:行形态取自本机 pi 1.4.0 记录。system 提示词、重试前的空回复、toolResult、
    /// context_edit 都不是对话;同形的 `ask` 工具调用只出工具行、不出提问卡片。
    #[test]
    fn parser_pi_text_and_tools_without_question_cards() {
        let mut parser = MirrorParser::new(MirrorAgent::Pi, PROJECT);
        let data = [
            r#"{"type":"session","version":3,"id":"01a17c02-730e-74db-ab0c-337bb007000f","timestamp":"2026-10-27T06:18:17.742Z","cwd":"D:\\Projects"}"#,
            r#"{"type":"message","id":"688d2d94","parentId":"387dc167","timestamp":"t0","message":{"role":"system","content":"","sections":{"preamble":"You are an expert coding assistant"}}}"#,
            r#"{"type":"message","id":"9823dbe4","parentId":"688d2d94","timestamp":"t1","message":{"role":"user","content":[{"type":"text","text":"分析协议"}],"timestamp":1793081964596}}"#,
            r#"{"type":"message","id":"46518644","parentId":"9823dbe4","timestamp":"t2","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"Connection error."}}"#,
            r#"{"type":"context_edit","id":"9accd2fb","parentId":"46518644","timestamp":"t3","targetId":"46518644","replacement":null}"#,
            r#"{"type":"message","id":"5627c0dc","parentId":"9accd2fb","timestamp":"t4","message":{"role":"assistant","content":[{"type":"text","text":"先看目录"},{"type":"toolCall","id":"call_00","name":"bash","arguments":{"command":"ls"}},{"type":"toolCall","id":"c2","name":"ask","arguments":{"questions":[{"id":"q1","question":"Which?","options":[{"label":"A"}]}]}}],"stopReason":"toolUse"}}"#,
            r#"{"type":"message","id":"cc9d6e1e","parentId":"5627c0dc","timestamp":"t5","message":{"role":"toolResult","toolCallId":"call_00","toolName":"bash","content":[{"type":"text","text":"a.txt"}],"isError":false}}"#,
        ]
        .join("\n")
            + "\n";
        let msgs = parser.feed(data.as_bytes());
        let summary: Vec<(&str, Option<&str>, &str)> = msgs
            .iter()
            .map(|m| (m.source.as_str(), m.kind.as_deref(), m.content.as_str()))
            .collect();
        assert_eq!(summary.len(), 4, "{summary:?}");
        assert_eq!(summary[0], ("desktop", None, "分析协议"));
        assert_eq!(summary[1], ("assistant", None, "先看目录"));
        assert_eq!(summary[2].1, Some("tool"));
        assert_eq!(summary[3].1, Some("tool"));
        assert!(msgs.iter().all(|m| m.kind.as_deref() != Some("question")));
    }

    /// agy:行形态取自本机 agy 1.5.12 ~ 1.5.22 的真实 transcript(ask_question 一问一答 +
    /// 跑命令 + 子代理回信 + Esc 打断,正文截短)。用户请求块、模型正文、非提问工具活动按步序出;
    /// `ask_question` 出提问卡片并由随后的 `GENERIC` 回执对账产出 `questionAnswered`。
    #[test]
    fn parser_agy_text_tools_and_question_card_lifecycle() {
        let mut parser = MirrorParser::new(MirrorAgent::Agy, r"D:\ws");
        let data = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-19T13:55:42Z","content":"<USER_REQUEST>\nAsk me: red or blue?\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-19T21:55:42+08:00.\n</ADDITIONAL_METADATA>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T13:55:42Z","model":"gemini-3.8-flash-high","thinking":"…","tool_calls":[{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["Red","Blue"],"question":"Which color do you prefer?"}]}}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-19T13:55:48Z","content":"Created At: 2026-11-19T21:55:48+08:00\nA1: Red"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T13:56:07Z","model":"gemini-3.8-flash-high","content":"You selected **Red**.","tool_calls":[{"name":"run_command","args":{"CommandLine":"echo perm-probe","toolSummary":"Run echo probe"}},{"name":"read_file","args":{"Path":"D:\\ws\\hello.txt"}}]}"#,
            r#"{"step_index":4,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-11-19T13:56:08Z","content":"<SYSTEM_MESSAGE>\n[Message] sender=a75384f0 content=probe file line 1\n</SYSTEM_MESSAGE>"}"#,
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T13:54:17Z","content":"1\n2\n3"}"#,
            r#"{"step_index":6,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","error":"The stream was interrupted. Please continue the task you were working on.","created_at":"2026-11-19T13:54:20Z","content":"Error: The stream was interrupted. Please continue the task you were working on."}"#,
        ]
        .join("\n")
            + "\n";
        let msgs = parser.feed(data.as_bytes());
        let summary: Vec<(&str, Option<&str>, &str)> = msgs
            .iter()
            .map(|m| (m.source.as_str(), m.kind.as_deref(), m.content.as_str()))
            .collect();
        assert_eq!(summary.len(), 7, "{summary:?}");
        assert_eq!(summary[0], ("desktop", None, "Ask me: red or blue?"));
        assert_eq!(summary[1].0, "assistant");
        assert_eq!(summary[1].1, Some("question"));
        assert_eq!(msgs[1].question_id.as_deref(), Some("agy:1:0"));
        assert_eq!(msgs[1].questions[0].options.len(), 3);
        assert_eq!(msgs[1].questions[0].options[2].label, "Other");
        assert_eq!(summary[2], ("desktop", Some("questionAnswered"), "Red"));
        assert_eq!(msgs[2].ref_seq, Some(1));
        assert_eq!(msgs[2].labels, vec!["Red".to_string()]);
        assert_eq!(summary[3], ("assistant", None, "You selected **Red**."));
        assert_eq!(
            summary[4],
            ("assistant", Some("tool"), "run_command echo perm-probe")
        );
        assert_eq!(
            summary[5],
            ("assistant", Some("tool"), "read_file hello.txt")
        );
        assert_eq!(summary[6], ("assistant", None, "1\n2\n3"));
        let seqs: Vec<u64> = msgs.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, [0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(msgs[0].timestamp, "2026-11-19T13:55:42Z");
        assert!(
            parser.answer_keys(1, "agy:1:0", 0, 0).is_none(),
            "已作答后不再挂起"
        );
    }

    /// agy 多题提问卡片:支持逐题 ↓×n + 回车(跟随 APP_CURSOR)、Other 兜底、多题 A1/A2 回执,
    /// 以及并发工具结果不误消挂起、Esc 打断(ERROR_MESSAGE)落成中性「已处理」。
    #[test]
    fn parser_agy_question_answer_keys_parallel_tools_and_interrupt() {
        let mut parser = MirrorParser::new(MirrorAgent::Agy, r"D:\ws");
        let plan = r#"{"step_index":10,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"t1","tool_calls":[{"name":"read_file","args":{"Path":"D:\\ws\\a.rs"}},{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["(Recommended) 方案一","方案二"],"question":"Q1?"},{"is_multi_select":false,"options":["A","B"],"question":"Q2?"}]}}]}"#;
        let msgs = parser.feed(format!("{plan}\n").as_bytes());
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert_eq!(msgs[0].kind.as_deref(), Some("tool"));
        assert_eq!(msgs[1].kind.as_deref(), Some("question"));
        assert_eq!(msgs[1].question_id.as_deref(), Some("agy:10:1"));
        assert_eq!(msgs[1].questions.len(), 2);
        assert_eq!(msgs[1].questions[0].options[2].label, "Other");

        // 并行 read_file 先回执:不该误消 ask_question 的挂起
        let other_result = r#"{"step_index":11,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"t2","content":"Created At: t2\nShowing lines 1-3"}"#;
        assert!(
            parser
                .feed(format!("{other_result}\n").as_bytes())
                .is_empty()
        );

        // 题 0:普通模式与 APP_CURSOR 模式分别编码 CSI / SS3,最后一题无多余 Submit CR
        let k0 = parser.answer_keys(1, "agy:10:1", 0, 1).unwrap();
        assert_eq!(k0.keys, "\x1b[B\r");
        assert_eq!(k0.label, "方案二");
        let k0_ss3 = parser
            .answer_keys_with_cursor(1, "agy:10:1", 0, 1, true)
            .unwrap();
        assert_eq!(k0_ss3.keys, "\x1bOB\r");
        parser.mark_answered(1);

        let k1 = parser.answer_keys(1, "agy:10:1", 1, 2).unwrap();
        assert_eq!(k1.keys, "\x1b[B\x1b[B\r");
        assert_eq!(k1.label, "Other");
        parser.mark_answered(1);

        // 真正作答回执到来
        let answered = r#"{"step_index":12,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"t3","content":"Created At: t3\nCompleted At: t3\nA1: 方案二\nA2: 自定义"}"#;
        let marks = parser.feed(format!("{answered}\n").as_bytes());
        assert_eq!(marks.len(), 1, "{marks:?}");
        assert_eq!(marks[0].kind.as_deref(), Some("questionAnswered"));
        assert_eq!(marks[0].ref_seq, Some(1));
        assert_eq!(
            marks[0].labels,
            vec!["方案二".to_string(), "自定义".to_string()]
        );
        assert!(parser.answer_keys(1, "agy:10:1", 0, 0).is_none());

        // 第二轮提问遭 Esc 打断(ERROR_MESSAGE)→ 落成中性「已处理」(labels 为空)
        let plan2 = r#"{"step_index":20,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"t4","tool_calls":[{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["Yes","No"],"question":"Continue?"}]}}]}"#;
        let q2 = parser.feed(format!("{plan2}\n").as_bytes());
        assert_eq!(q2.len(), 1);
        assert_eq!(q2[0].seq, 3);
        let abort = r#"{"step_index":21,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"t5","error":"The stream was interrupted.","content":"Error: The stream was interrupted."}"#;
        let marks2 = parser.feed(format!("{abort}\n").as_bytes());
        assert_eq!(marks2.len(), 1, "{marks2:?}");
        assert_eq!(marks2[0].kind.as_deref(), Some("questionAnswered"));
        assert_eq!(marks2[0].ref_seq, Some(3));
        assert!(marks2[0].labels.is_empty());
        assert!(parser.answer_keys(3, "agy:20:0", 0, 0).is_none());
    }

    /// agy 按 hook 身份定位:id 过不了白名单不碰盘;本机没有的会话不绑(空镜像)。
    #[test]
    fn agy_session_file_by_id_rejects_bad_or_missing_ids() {
        for bad in ["../x", "a/b", "", "a.b"] {
            assert!(resolve_session_file_by_id(PROJECT, Some("agy"), bad).is_none());
        }
        assert!(
            resolve_session_file_by_id(PROJECT, Some("agy"), "mt-test-no-such-agy-conversation")
                .is_none()
        );
    }

    #[test]
    fn parser_omp_ignores_synthetic_user_without_clearing_question() {
        let mut parser = MirrorParser::new(MirrorAgent::Omp, PROJECT);
        let ask = r#"{"type":"message","timestamp":"t1","message":{"role":"assistant","content":[{"type":"toolCall","id":"ask-synthetic","name":"ask","arguments":{"questions":[{"id":"q1","question":"Which?","options":[{"label":"A"}]}]}}]}}"#;
        parser.feed(format!("{ask}\n").as_bytes());
        let synthetic = r#"{"type":"message","timestamp":"t2","message":{"role":"user","synthetic":true,"content":[{"type":"text","text":"internal"}]}}"#;
        assert!(parser.feed(format!("{synthetic}\n").as_bytes()).is_empty());
        assert!(parser.answer_keys(0, "ask-synthetic", 0, 0).is_some());
    }

    /// 整组批量作答:agy 混合题(单选自定义 + 多选乱序去重)、回流逗号拼接拆回(含本身带逗号的选项)。
    #[test]
    fn answer_batch_plan_agy_mixed_custom_and_multi_label_split() {
        let mut parser = MirrorParser::new(MirrorAgent::Agy, r"D:\ws");
        let plan_line = r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"t1","tool_calls":[{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["A","B"],"question":"Q1?"},{"is_multi_select":true,"options":["甲, 含逗号","乙","丙"],"question":"Q2?"}]}}]}"#;
        let msgs = parser.feed(format!("{plan_line}\n").as_bytes());
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].seq, 0);

        let batch = parser
            .answer_batch_plan_with_cursor(
                0,
                "agy:3:0",
                &[
                    QuestionAnswerItem {
                        option_indices: vec![2], // Other
                        custom_text: Some("自定义\n回答\x1b[31m".into()),
                    },
                    QuestionAnswerItem {
                        option_indices: vec![2, 0, 2],
                        custom_text: None,
                    },
                ],
                false,
            )
            .unwrap();
        assert_eq!(
            batch.steps,
            vec![
                AnswerKeyStep::press("\x1b[B\x1b[B\r", AnswerStepPause::InputMode),
                // 文本单独一拍(不带回车),隔 Submit 档再单独写提交回车
                AnswerKeyStep {
                    keys: "自定义 回答[31m".into(),
                    kind: AnswerStepKind::Text,
                    pause: AnswerStepPause::Submit,
                },
                AnswerKeyStep::press("\r", AnswerStepPause::Step),
                AnswerKeyStep::press(" ", AnswerStepPause::Key),
                AnswerKeyStep::press("\x1b[B\x1b[B ", AnswerStepPause::Key),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );
        assert_eq!(batch.labels, vec!["自定义 回答[31m", "甲, 含逗号", "丙"]);

        // 多选回流含带逗号的选项名:精准按已知选项拆开,不误拆
        let generic = r#"{"step_index":4,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"t2","content":"Created At: t2\nA1: 自定义 回答\nA2: 甲, 含逗号, 丙"}"#;
        let marks = parser.feed(format!("{generic}\n").as_bytes());
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].labels, vec!["自定义 回答", "甲, 含逗号", "丙"]);
    }

    /// 整组批量作答:OMP(recommended 偏移 + 多选 Tab + 末尾 Submit 回车)与 Claude 多题多选(Tab + Submit)。
    #[test]
    fn answer_batch_plan_omp_and_claude_multi_select() {
        let mut omp = MirrorParser::new(MirrorAgent::Omp, PROJECT);
        let omp_line = r#"{"type":"message","timestamp":"t1","message":{"role":"assistant","content":[{"type":"toolCall","id":"ask-m","name":"ask","arguments":{"questions":[{"id":"q1","question":"Pick?","options":[{"label":"A"},{"label":"B"},{"label":"C"}],"multi":true,"recommended":1}]}}]}}"#;
        omp.feed(format!("{omp_line}\n").as_bytes());
        let omp_plan = omp
            .answer_batch_plan(
                0,
                "ask-m",
                &[QuestionAnswerItem {
                    option_indices: vec![0, 2],
                    custom_text: None,
                }],
            )
            .unwrap();
        // 初始高亮在 recommended=1:先向上到 0 空格,再向下两格到 2 空格,Tab 去 Submit,回车提交
        assert_eq!(
            omp_plan.steps,
            vec![
                AnswerKeyStep::press("\x1b[A ", AnswerStepPause::Key),
                AnswerKeyStep::press("\x1b[B\x1b[B ", AnswerStepPause::Key),
                AnswerKeyStep::press("\t", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );

        let mut claude = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let claude_line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_mix","name":"AskUserQuestion","input":{"questions":[{"question":"Q1","header":"H1","options":[{"label":"A","description":""},{"label":"B","description":""}],"multiSelect":false},{"question":"Q2","header":"H2","options":[{"label":"X","description":""},{"label":"Y","description":""}],"multiSelect":true}]}}]}}"#;
        claude.feed(format!("{claude_line}\n").as_bytes());
        let claude_plan = claude
            .answer_batch_plan(
                0,
                "toolu_mix",
                &[
                    QuestionAnswerItem {
                        option_indices: vec![1],
                        custom_text: None,
                    },
                    QuestionAnswerItem {
                        option_indices: vec![0, 1],
                        custom_text: None,
                    },
                ],
            )
            .unwrap();
        assert_eq!(
            claude_plan.steps,
            vec![
                AnswerKeyStep::press("\x1b[B\r", AnswerStepPause::Step),
                AnswerKeyStep::press(" ", AnswerStepPause::Key),
                AnswerKeyStep::press("\x1b[B ", AnswerStepPause::Key),
                AnswerKeyStep::press("\t", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );
    }

    /// 喂一条 Claude 的 AskUserQuestion 行(每题两个真实选项 A / B,另由解析器追加 Other),
    /// `multi[i]` 指明第 i 题是否多选。提问身份固定为 `toolu_x`,卡片 seq 为 0。
    fn claude_parser_with_questions(multi: &[bool]) -> MirrorParser {
        let questions: Vec<String> = multi
            .iter()
            .enumerate()
            .map(|(i, m)| {
                format!(
                    r#"{{"question":"Q{i}","header":"H{i}","options":[{{"label":"A","description":""}},{{"label":"B","description":""}}],"multiSelect":{m}}}"#
                )
            })
            .collect();
        let line = format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_x","name":"AskUserQuestion","input":{{"questions":[{}]}}}}]}}}}"#,
            questions.join(",")
        );
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let msgs = parser.feed(format!("{line}\n").as_bytes());
        assert_eq!(msgs.len(), 1, "应只产出一张提问卡片");
        parser
    }

    fn pick(indices: &[u32]) -> QuestionAnswerItem {
        QuestionAnswerItem {
            option_indices: indices.to_vec(),
            custom_text: None,
        }
    }

    /// Claude Code 2.1.333 真机实测(2026-12-03)钉下来的整组作答按键规则:
    /// - 多选列表里回车是切换勾选,收尾一律用 Tab(单题也一样)切到复核页;
    /// - 只要是多题、或单题多选,最后都停在「Review your answers」,要再补一个回车;
    /// - 只有单题单选是回车直接提交。
    #[test]
    fn answer_batch_plan_claude_review_page_rules() {
        // 单题多选:勾第 1、2 项 → Tab 进复核页 → 回车提交(不能拿回车收尾)
        let single_multi = claude_parser_with_questions(&[true]);
        assert_eq!(
            single_multi
                .answer_batch_plan(0, "toolu_x", &[pick(&[0, 1])])
                .unwrap()
                .steps,
            vec![
                AnswerKeyStep::press(" ", AnswerStepPause::Key),
                AnswerKeyStep::press("\x1b[B ", AnswerStepPause::Key),
                AnswerKeyStep::press("\t", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );

        // 两题都是单选:答完末题停在复核页,必须再补一个回车
        let two_single = claude_parser_with_questions(&[false, false]);
        assert_eq!(
            two_single
                .answer_batch_plan(0, "toolu_x", &[pick(&[1]), pick(&[0])])
                .unwrap()
                .steps,
            vec![
                AnswerKeyStep::press("\x1b[B\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );

        // 多选在前、单选在后:Tab 切到下一题,末题回车后同样落在复核页
        let multi_then_single = claude_parser_with_questions(&[true, false]);
        assert_eq!(
            multi_then_single
                .answer_batch_plan(0, "toolu_x", &[pick(&[1]), pick(&[1])])
                .unwrap()
                .steps,
            vec![
                AnswerKeyStep::press("\x1b[B ", AnswerStepPause::Key),
                AnswerKeyStep::press("\t", AnswerStepPause::Step),
                AnswerKeyStep::press("\x1b[B\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );

        // 单题单选:回车直接提交,没有复核页,不补键
        let single_single = claude_parser_with_questions(&[false]);
        assert_eq!(
            single_single
                .answer_batch_plan(0, "toolu_x", &[pick(&[1])])
                .unwrap()
                .steps,
            vec![AnswerKeyStep::press("\x1b[B\r", AnswerStepPause::None)]
        );
    }

    /// Claude Code 2.1.333 真机实测:Other 行光标移上去就是输入态,在空的 Other 行上按回车
    /// 会把整次提问拒掉——所以选 Other 只移动、不回车,文本写完再单独回车(随后自动进下一题)。
    #[test]
    fn answer_batch_plan_claude_other_moves_without_enter() {
        let parser = claude_parser_with_questions(&[false, false]);
        let plan = parser
            .answer_batch_plan(
                0,
                "toolu_x",
                &[
                    QuestionAnswerItem {
                        // 两个真实选项之后的尾项 = Other
                        option_indices: vec![2],
                        custom_text: Some("purple haze".into()),
                    },
                    pick(&[1]),
                ],
            )
            .unwrap();
        assert_eq!(
            plan.steps,
            vec![
                AnswerKeyStep::press("\x1b[B\x1b[B", AnswerStepPause::InputMode),
                AnswerKeyStep::text("purple haze"),
                AnswerKeyStep::press("\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\x1b[B\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );
        assert_eq!(plan.labels, vec!["purple haze", "B"]);
    }

    /// 旧的逐题点选路径同样按 Claude Code 2.1.333 的实测规则走:
    /// Other 只移动不回车;多题答完末题要多一个回车过复核页。
    #[test]
    fn answer_keys_claude_other_and_review_page() {
        let mut parser = claude_parser_with_questions(&[false, false]);
        // 第 1 题选 Other:只把光标移到 Other 行,文本由用户随后经指令输入框补上
        assert_eq!(
            parser.answer_keys(0, "toolu_x", 0, 2).unwrap().keys,
            "\x1b[B\x1b[B"
        );
        // 第 1 题选普通项:一个回车(自动进下一题)
        assert_eq!(
            parser.answer_keys(0, "toolu_x", 0, 1).unwrap().keys,
            "\x1b[B\r"
        );
        parser.mark_answered(0);
        // 末题选普通项:选中的回车 + 复核页的回车
        assert_eq!(parser.answer_keys(0, "toolu_x", 1, 0).unwrap().keys, "\r\r");
        // 末题选 Other:只移动;文本回车后停在复核页,那一下回车由用户在终端视图补
        assert_eq!(
            parser.answer_keys(0, "toolu_x", 1, 2).unwrap().keys,
            "\x1b[B\x1b[B"
        );

        // 单题单选:没有复核页,仍是一个回车
        let single = claude_parser_with_questions(&[false]);
        assert_eq!(
            single.answer_keys(0, "toolu_x", 0, 1).unwrap().keys,
            "\x1b[B\r"
        );
    }

    /// 整组批量作答边界拒绝:题数不齐、多选为空、越界下标、单选多下标、已有部分作答进度。
    #[test]
    fn answer_batch_plan_rejects_invalid_inputs() {
        let mut parser = MirrorParser::new(MirrorAgent::Agy, r"D:\ws");
        let plan_line = r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"t1","tool_calls":[{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["A","B"],"question":"Q1?"},{"is_multi_select":true,"options":["X","Y"],"question":"Q2?"}]}}]}"#;
        parser.feed(format!("{plan_line}\n").as_bytes());

        // 题数不足
        assert!(
            parser
                .answer_batch_plan(
                    0,
                    "agy:1:0",
                    &[QuestionAnswerItem {
                        option_indices: vec![0],
                        custom_text: None,
                    }]
                )
                .is_none()
        );
        // 多选为空
        assert!(
            parser
                .answer_batch_plan(
                    0,
                    "agy:1:0",
                    &[
                        QuestionAnswerItem {
                            option_indices: vec![0],
                            custom_text: None,
                        },
                        QuestionAnswerItem {
                            option_indices: vec![],
                            custom_text: None,
                        },
                    ]
                )
                .is_none()
        );
        // 单选给了两个下标
        assert!(
            parser
                .answer_batch_plan(
                    0,
                    "agy:1:0",
                    &[
                        QuestionAnswerItem {
                            option_indices: vec![0, 1],
                            custom_text: None,
                        },
                        QuestionAnswerItem {
                            option_indices: vec![0],
                            custom_text: None,
                        },
                    ]
                )
                .is_none()
        );
        // 多选越界(多选题未追加 Other,合法下标只有 0 / 1)
        assert!(
            parser
                .answer_batch_plan(
                    0,
                    "agy:1:0",
                    &[
                        QuestionAnswerItem {
                            option_indices: vec![0],
                            custom_text: None,
                        },
                        QuestionAnswerItem {
                            option_indices: vec![2],
                            custom_text: None,
                        },
                    ]
                )
                .is_none()
        );
        // 旧链路已经推进了部分进度后不再接受整组提交
        parser.mark_answered(0);
        assert!(
            parser
                .answer_batch_plan(
                    0,
                    "agy:1:0",
                    &[
                        QuestionAnswerItem {
                            option_indices: vec![0],
                            custom_text: None,
                        },
                        QuestionAnswerItem {
                            option_indices: vec![0],
                            custom_text: None,
                        },
                    ]
                )
                .is_none()
        );
    }

    fn single(option: u32, custom_text: Option<&str>) -> QuestionAnswerItem {
        QuestionAnswerItem {
            option_indices: vec![option],
            custom_text: custom_text.map(str::to_string),
        }
    }

    /// 选了会进输入态的兜底项却没有(清洗后)非空文本:不论是不是最后一题一律拒绝——
    /// TUI 会停在输入框里,后续按键(下一题 / OMP 收尾回车)全灌进去。
    #[test]
    fn answer_batch_plan_rejects_fallback_without_text() {
        let mut agy = MirrorParser::new(MirrorAgent::Agy, r"D:\ws");
        let plan_line = r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"t1","tool_calls":[{"name":"ask_question","args":{"questions":[{"is_multi_select":false,"options":["A","B"],"question":"Q1?"},{"is_multi_select":false,"options":["C","D"],"question":"Q2?"}]}}]}"#;
        agy.feed(format!("{plan_line}\n").as_bytes());
        // 非末题选 Other 没填
        assert!(
            agy.answer_batch_plan(0, "agy:5:0", &[single(2, None), single(0, None)])
                .is_none()
        );
        // 末题选 Other 没填 / 只填了空白与控制字符
        assert!(
            agy.answer_batch_plan(0, "agy:5:0", &[single(0, None), single(2, None)])
                .is_none()
        );
        assert!(
            agy.answer_batch_plan(
                0,
                "agy:5:0",
                &[single(0, None), single(2, Some(" \n\x1b "))]
            )
            .is_none()
        );
        // 填了就照常出计划:Other 打开输入态 → 文本 → 单独回车
        let plan = agy
            .answer_batch_plan(
                0,
                "agy:5:0",
                &[single(2, Some(" 先这样 ")), single(1, None)],
            )
            .unwrap();
        assert_eq!(
            plan.steps,
            vec![
                AnswerKeyStep::press("\x1b[B\x1b[B\r", AnswerStepPause::InputMode),
                AnswerKeyStep::text("先这样"),
                AnswerKeyStep::press("\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\x1b[B\r", AnswerStepPause::None),
            ]
        );
        assert_eq!(plan.labels, vec!["先这样", "D"]);

        // Grok 的「Type your answer here」同理:没文本拒绝,有文本走热键 z
        let mut grok = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        grok.feed(format!("{}\n", grok_question_line()).as_bytes());
        assert!(
            grok.answer_batch_plan(0, "call-g1", &[single(2, None)])
                .is_none()
        );
        let plan = grok
            .answer_batch_plan(0, "call-g1", &[single(2, Some("都要"))])
            .unwrap();
        assert_eq!(
            plan.steps,
            vec![
                AnswerKeyStep::press("z", AnswerStepPause::InputMode),
                AnswerKeyStep::text("都要"),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );
    }

    /// OMP 多题、最后一题是「Other + 文本」:文本回车后 OMP 落在 Submit 页,末尾仍补一个回车。
    #[test]
    fn answer_batch_plan_omp_last_other_with_text_still_submits() {
        let mut omp = MirrorParser::new(MirrorAgent::Omp, PROJECT);
        let line = r#"{"type":"message","timestamp":"t1","message":{"role":"assistant","content":[{"type":"toolCall","id":"ask-o","name":"ask","arguments":{"questions":[{"id":"q1","question":"One?","options":[{"label":"A"},{"label":"B"}]},{"id":"q2","question":"Two?","options":[{"label":"C"},{"label":"D"}]}]}}]}}"#;
        omp.feed(format!("{line}\n").as_bytes());
        let plan = omp
            .answer_batch_plan(0, "ask-o", &[single(0, None), single(2, Some("自己写"))])
            .unwrap();
        assert_eq!(
            plan.steps,
            vec![
                AnswerKeyStep::press("\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\x1b[B\x1b[B\r", AnswerStepPause::InputMode),
                AnswerKeyStep::text("自己写"),
                AnswerKeyStep::press("\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );
        assert_eq!(plan.labels, vec!["A", "自己写"]);
        // 末题 Other 没填:拒绝(不再出「停在输入态、不补 Submit 回车」的计划)
        assert!(
            omp.answer_batch_plan(0, "ask-o", &[single(0, None), single(2, None)])
                .is_none()
        );
    }

    /// Codex 的「None of the above」选中即提交、没有输入态:按普通选项处理,任何题位都能选,
    /// 永远不在它后面写文本;带了非空自定义文本(不论选的哪项)一律拒绝。
    #[test]
    fn answer_batch_plan_codex_none_of_the_above_is_plain_option() {
        let mut codex = MirrorParser::new(MirrorAgent::Codex, PROJECT);
        let line = r#"{"timestamp":"t1","type":"response_item","payload":{"type":"function_call","name":"request_user_input","arguments":"{\"questions\":[{\"header\":\"H1\",\"id\":\"q1\",\"question\":\"One?\",\"options\":[{\"label\":\"A\",\"description\":\"\"},{\"label\":\"B\",\"description\":\"\"}]},{\"header\":\"H2\",\"id\":\"q2\",\"question\":\"Two?\",\"options\":[{\"label\":\"C\",\"description\":\"\"},{\"label\":\"D\",\"description\":\"\"}]}]}","call_id":"call_q2"}}"#;
        codex.feed(format!("{line}\n").as_bytes());

        // 非末题选「None of the above」:↓×2 + 回车,直接进下一题
        let plan = codex
            .answer_batch_plan(0, "call_q2", &[single(2, None), single(0, None)])
            .unwrap();
        assert_eq!(
            plan.steps,
            vec![
                AnswerKeyStep::press("\x1b[B\x1b[B\r", AnswerStepPause::Step),
                AnswerKeyStep::press("\r", AnswerStepPause::None),
            ]
        );
        assert_eq!(plan.labels, vec!["None of the above", "C"]);
        assert!(plan.steps.iter().all(|s| s.kind == AnswerStepKind::Keys));

        // 带非空自定义文本:兜底项上、普通项上都拒绝
        assert!(
            codex
                .answer_batch_plan(0, "call_q2", &[single(0, None), single(2, Some("别的"))])
                .is_none()
        );
        assert!(
            codex
                .answer_batch_plan(0, "call_q2", &[single(1, Some("备注")), single(0, None)])
                .is_none()
        );
    }

    #[test]
    fn parser_omp_clamps_recommended_before_other() {
        let mut parser = MirrorParser::new(MirrorAgent::Omp, PROJECT);
        let ask = r#"{"type":"message","timestamp":"t1","message":{"role":"assistant","content":[{"type":"toolCall","id":"ask-clamp","name":"ask","arguments":{"questions":[{"id":"q1","question":"Which?","options":[{"label":"A"},{"label":"B"}],"recommended":99}]}}]}}"#;
        parser.feed(format!("{ask}\n").as_bytes());
        assert_eq!(parser.answer_keys(0, "ask-clamp", 0, 1).unwrap().keys, "\r");
        assert_eq!(
            parser.answer_keys(0, "ask-clamp", 0, 2).unwrap().keys,
            "\x1b[B\r"
        );
    }

    #[test]
    fn parser_omp_multi_question_submits_last_choice_but_not_other() {
        let mut parser = MirrorParser::new(MirrorAgent::Omp, PROJECT);
        let ask = r#"{"type":"message","timestamp":"t1","message":{"role":"assistant","content":[{"type":"toolCall","id":"ask-multi","name":"ask","arguments":{"questions":[{"id":"q1","question":"First?","options":[{"label":"A"}]},{"id":"q2","question":"Second?","options":[{"label":"B"}]}]}}]}}"#;
        parser.feed(format!("{ask}\n").as_bytes());
        parser.mark_answered(0);
        assert_eq!(
            parser.answer_keys(0, "ask-multi", 1, 0).unwrap().keys,
            "\r\r"
        );
        assert_eq!(
            parser.answer_keys(0, "ask-multi", 1, 1).unwrap().keys,
            "\x1b[B\r"
        );
    }

    fn make_messages(n: u64) -> Vec<MirrorMessage> {
        (0..n)
            .map(|i| MirrorMessage {
                seq: i,
                source: "desktop".into(),
                content: format!("m{i}"),
                timestamp: String::new(),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn history_slice_first_page_is_latest_50() {
        let msgs = make_messages(120);
        let (page, has_more) = history_slice(&msgs, None, MIRROR_PAGE_SIZE);
        assert_eq!(page.len(), 50);
        assert_eq!(page.first().unwrap().seq, 70);
        assert_eq!(page.last().unwrap().seq, 119);
        assert!(has_more);
    }

    #[test]
    fn history_slice_pages_backwards_until_exhausted() {
        let msgs = make_messages(120);
        let (page2, has_more2) = history_slice(&msgs, Some(70), MIRROR_PAGE_SIZE);
        assert_eq!(page2.first().unwrap().seq, 20);
        assert_eq!(page2.last().unwrap().seq, 69);
        assert!(has_more2);

        let (page3, has_more3) = history_slice(&msgs, Some(20), MIRROR_PAGE_SIZE);
        assert_eq!(page3.len(), 20);
        assert_eq!(page3.first().unwrap().seq, 0);
        assert!(!has_more3);
    }

    #[test]
    fn history_slice_short_history_has_no_more() {
        let msgs = make_messages(10);
        let (page, has_more) = history_slice(&msgs, None, MIRROR_PAGE_SIZE);
        assert_eq!(page.len(), 10);
        assert!(!has_more);

        let (empty, has_more) = history_slice(&msgs, Some(0), MIRROR_PAGE_SIZE);
        assert!(empty.is_empty());
        assert!(!has_more);
    }

    #[test]
    fn valid_session_id_rejects_path_traversal() {
        assert!(valid_session_id("0198c2f4-7e4a-7b3c-9d2e-1f0a2b3c4d5e"));
        assert!(valid_session_id("abc123"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id("../../etc/passwd"));
        assert!(!valid_session_id("a/b"));
        assert!(!valid_session_id("a\\b"));
        assert!(!valid_session_id("a.b"));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-mirror-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn claude_session_file_found_by_exact_name() {
        let d1 = temp_dir("claude-a");
        let d2 = temp_dir("claude-b");
        fs::write(d2.join("sid-42.jsonl"), b"{}\n").unwrap();

        let dirs = vec![d1.clone(), d2.clone()];
        // 命中:文件在第二个候选目录里
        assert_eq!(
            claude_session_file_in(&dirs, "sid-42"),
            Some(d2.join("sid-42.jsonl"))
        );
        // 未落盘:返回 None(镜像给空快照,不退回项目最新文件)
        assert!(claude_session_file_in(&dirs, "sid-other").is_none());

        fs::remove_dir_all(&d1).ok();
        fs::remove_dir_all(&d2).ok();
    }

    /// 会话中途进了 git worktree:transcript 被搬进 worktree 路径的兄弟桶,项目桶里没有 →
    /// 按 id 在全部桶里找到;项目桶里有时仍以项目桶为准。
    /// (非法 id 由 [`resolve_session_file_by_id`] 入口的白名单挡住,兜底层自己的白名单在 mt-ai 测)
    #[test]
    fn claude_session_file_falls_back_to_any_bucket_after_worktree_move() {
        let projects = temp_dir("claude-projects");
        let project_bucket = projects.join("D--proj");
        let worktree_bucket = projects.join("D--proj--claude-worktrees-x");
        fs::create_dir_all(&project_bucket).unwrap();
        fs::create_dir_all(&worktree_bucket).unwrap();
        fs::write(worktree_bucket.join("moved.jsonl"), b"{}\n").unwrap();
        fs::write(project_bucket.join("both.jsonl"), b"{}\n").unwrap();
        fs::write(worktree_bucket.join("both.jsonl"), b"{}\n").unwrap();

        let dirs = vec![project_bucket.clone()];
        assert_eq!(
            claude_session_file_with_fallback(&dirs, Some(&projects), "moved"),
            Some(worktree_bucket.join("moved.jsonl"))
        );
        assert_eq!(
            claude_session_file_with_fallback(&dirs, Some(&projects), "both"),
            Some(project_bucket.join("both.jsonl")),
            "项目桶优先"
        );
        assert!(claude_session_file_with_fallback(&dirs, Some(&projects), "absent").is_none());
        assert!(
            resolve_session_file_by_id("D:/proj", Some("claude"), "../D--proj/both").is_none(),
            "入口白名单挡掉路径穿越"
        );
        // 拿不到 home(projects_dir 为 None):只看项目桶
        assert!(claude_session_file_with_fallback(&dirs, None, "moved").is_none());

        fs::remove_dir_all(&projects).ok();
    }

    #[test]
    fn codex_session_file_found_by_meta_id() {
        let root = temp_dir("codex");
        let day = root.join("2026").join("07").join("25");
        fs::create_dir_all(&day).unwrap();
        let meta = |id: &str| {
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"D:\\\\proj\"}}}}\n"
            )
        };
        fs::write(day.join("rollout-1.jsonl"), meta("sid-first")).unwrap();
        fs::write(day.join("rollout-2.jsonl"), meta("sid-second")).unwrap();

        assert_eq!(
            codex_session_file_in(&root, "sid-first"),
            Some(day.join("rollout-1.jsonl"))
        );
        assert!(codex_session_file_in(&root, "sid-missing").is_none());

        fs::remove_dir_all(&root).ok();
    }

    /// 真实 Codex 记录头:`payload.timestamp` 是建会话时刻(早于首条消息落盘)。
    fn codex_meta_at(id: &str, cwd: &str, created: &str) -> String {
        let cwd = cwd.replace('\\', "\\\\");
        format!(
            "{{\"timestamp\":\"{created}\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"timestamp\":\"{created}\",\"cwd\":\"{cwd}\"}}}}\n"
        )
    }

    fn set_mtime(path: &Path, t: SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn ts(s: &str) -> SystemTime {
        parse_rfc3339(s).unwrap()
    }

    /// 按 id 定位先认文件名:恢复的旧会话 mtime 排不进最新 30 个也找得到;
    /// 名字对得上但头里的 id 对不上的不算。
    #[test]
    fn codex_session_file_found_by_name_beyond_scan_limit() {
        use std::time::{Duration, UNIX_EPOCH};
        let root = temp_dir("codex-by-name");
        let old_day = root.join("2026").join("01").join("01");
        let new_day = root.join("2026").join("11").join("21");
        let fake_day = root.join("2026").join("11").join("20");
        for d in [&old_day, &new_day, &fake_day] {
            fs::create_dir_all(d).unwrap();
        }
        let id = "01a0b285-5d07-72d3-b684-3e5a3c9a3d47";
        let target = old_day.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"));
        fs::write(
            &target,
            codex_meta_at(id, r"D:\proj", "2026-01-01T00:00:00Z"),
        )
        .unwrap();
        set_mtime(&target, UNIX_EPOCH + Duration::from_secs(1_000));
        // 名字冒充、头里不是这个 id
        let impostor = fake_day.join(format!("rollout-2026-11-20T00-00-00-{id}.jsonl"));
        fs::write(
            &impostor,
            codex_meta_at("someone-else", r"D:\proj", "2026-11-20T00:00:00Z"),
        )
        .unwrap();
        for i in 0..(CODEX_MAX_SCAN + 2) {
            let p = new_day.join(format!("rollout-2026-11-21T00-00-{i:02}-other-{i}.jsonl"));
            fs::write(
                &p,
                codex_meta_at(&format!("other-{i}"), r"D:\proj", "2026-11-21T00:00:00Z"),
            )
            .unwrap();
        }

        assert_eq!(codex_session_file_in(&root, id), Some(target));
        fs::remove_dir_all(&root).ok();
    }

    /// issue #103:同项目两个无 hook 的 Codex pane 各绑各的会话,与谁先发首条消息无关。
    #[test]
    fn codex_candidate_partitions_sessions_by_pane_start() {
        let root = temp_dir("codex-peers");
        let day = root.join("2026").join("11").join("21");
        fs::create_dir_all(&day).unwrap();
        let write = |name: &str, id: &str, cwd: &str, created: &str, first_write: &str| {
            let p = day.join(name);
            fs::write(&p, codex_meta_at(id, cwd, created)).unwrap();
            // 新版 Codex 在 Windows 上 mtime 停在首条消息落盘那一刻
            set_mtime(&p, ts(first_write));
            p
        };
        let t1 = ts("2026-11-21T03:00:00Z");
        let t2 = ts("2026-11-21T03:00:30Z");
        // 旧会话:早于两个 pane 启动
        write(
            "r-old.jsonl",
            "sid-old",
            r"D:\proj",
            "2026-11-21T02:00:00Z",
            "2026-11-21T02:00:10Z",
        );
        // pane-1 的会话:先建、但首条消息最晚才发 → mtime 全项目最新(原实现两个 pane 都绑它)
        let a = write(
            "r-a.jsonl",
            "sid-a",
            r"D:\proj",
            "2026-11-21T03:00:02Z",
            "2026-11-21T03:05:00Z",
        );
        let b = write(
            "r-b.jsonl",
            "sid-b",
            r"D:\proj",
            "2026-11-21T03:00:33Z",
            "2026-11-21T03:01:00Z",
        );
        // 别的项目同一时段的会话:不归任何一个
        write(
            "r-x.jsonl",
            "sid-x",
            r"D:\other",
            "2026-11-21T03:00:40Z",
            "2026-11-21T03:06:00Z",
        );

        let pane1 = CodexPeers {
            contested: true,
            next_start: Some(t2),
            claimed: vec![],
        };
        let pane2 = CodexPeers {
            contested: true,
            next_start: None,
            claimed: vec![],
        };
        let pick = |started, peers: &CodexPeers| {
            codex_candidate_in(&root, r"d:/proj/", Some(started), peers).map(|(p, _)| p)
        };
        assert_eq!(pick(t1, &pane1), Some(a.clone()));
        assert_eq!(pick(t2, &pane2), Some(b.clone()));

        // pane-2 里 /new 出的新会话归 pane-2(区间里取最新),pane-1 不受影响
        let b2 = write(
            "r-b2.jsonl",
            "sid-b2",
            r"D:\proj",
            "2026-11-21T03:02:00Z",
            "2026-11-21T03:02:05Z",
        );
        assert_eq!(pick(t2, &pane2), Some(b2.clone()));
        assert_eq!(pick(t1, &pane1), Some(a.clone()));

        // 被有 hook 身份的同伴认领的会话不绑
        let claimed = CodexPeers {
            claimed: vec!["sid-b2".into()],
            ..pane2.clone()
        };
        assert_eq!(pick(t2, &claimed), Some(b.clone()));

        // pane-1 的会话还没建:区间里没有就是空镜像,不去绑 pane-2 的
        let early = CodexPeers {
            next_start: Some(ts("2026-11-21T03:00:01Z")),
            ..pane1.clone()
        };
        assert_eq!(pick(t1, &early), None);

        // 只有一个 Codex pane:照旧取项目里 mtime 最新的,早于启动的不要
        let alone = CodexPeers::default();
        assert_eq!(pick(t1, &alone), Some(a.clone()));
        assert_eq!(pick(ts("2026-11-21T04:00:00Z"), &alone), None);
        // 独自一个也不绑别人认领的
        let alone_claimed = CodexPeers {
            claimed: vec!["sid-a".into()],
            ..CodexPeers::default()
        };
        assert_eq!(pick(t1, &alone_claimed), Some(b2));

        fs::remove_dir_all(&root).ok();
    }

    /// 启发式只找 pane 那家 agent 的记录;认不出才各家比新;opencode 一家都不找。
    #[test]
    fn agent_filter_follows_detected_agent() {
        assert_eq!(agent_filter(None), AgentFilter::Any);
        assert_eq!(agent_filter(Some("")), AgentFilter::Any);
        assert_eq!(
            agent_filter(Some("codex")),
            AgentFilter::Only(MirrorAgent::Codex)
        );
        assert_eq!(
            agent_filter(Some("claude-code")),
            AgentFilter::Only(MirrorAgent::Claude)
        );
        assert_eq!(
            agent_filter(Some("agy")),
            AgentFilter::Only(MirrorAgent::Agy)
        );
        assert_eq!(agent_filter(Some("opencode")), AgentFilter::Nothing);
        let peers = CodexPeers::default();
        let scope = HeuristicScope {
            agent: Some("opencode"),
            started: None,
            codex_peers: &peers,
        };
        assert_eq!(resolve_session_file(PROJECT, &scope), None);
    }

    #[test]
    fn fresh_since_filters_files_older_than_session_start() {
        use std::time::{Duration, UNIX_EPOCH};
        let old = UNIX_EPOCH + Duration::from_secs(1_000);
        let start = UNIX_EPOCH + Duration::from_secs(2_000);
        let new = UNIX_EPOCH + Duration::from_secs(3_000);
        let file = || PathBuf::from("s.jsonl");

        // 早于会话启动的旧文件不绑定(新会话首条消息前应显示空镜像)
        assert!(fresh_since(Some((file(), old)), Some(start)).is_none());
        // 会话启动后落盘的文件正常绑定;恰好等于锚点时刻也算本轮
        assert!(fresh_since(Some((file(), new)), Some(start)).is_some());
        assert!(fresh_since(Some((file(), start)), Some(start)).is_some());
        // 无锚点(无法确定启动时刻)不过滤,退回原行为
        assert!(fresh_since(Some((file(), old)), None).is_some());
        assert!(fresh_since(None, Some(start)).is_none());
    }

    fn append_bytes(path: &Path, bytes: &[u8]) {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn read_appended_detects_truncation() {
        let dir = temp_dir("truncate");
        let file = dir.join("s.jsonl");

        fs::write(&file, b"hello\n").unwrap();
        let mut cursor = TailCursor::default();
        assert_eq!(read_appended(&file, &mut cursor).unwrap(), b"hello\n");
        assert_eq!(cursor.offset(), 6);
        // 没有新内容:空,游标不动
        assert!(read_appended(&file, &mut cursor).unwrap().is_empty());
        assert_eq!(cursor.offset(), 6);

        // 追加后从游标续读
        append_bytes(&file, b"world\n");
        assert_eq!(read_appended(&file, &mut cursor).unwrap(), b"world\n");
        assert_eq!(cursor.offset(), 12);

        // 文件被截断(重写):返回 None 提示重新绑定,游标不动
        fs::write(&file, b"x\n").unwrap();
        assert!(read_appended(&file, &mut cursor).is_none());
        assert_eq!(cursor.offset(), 12);
        assert!(read_appended(&dir.join("missing"), &mut cursor).is_none());

        fs::remove_dir_all(&dir).ok();
    }

    /// 整份重写成**更长**的内容(agy 压缩上下文):长度判不出来,靠续读锚认出前文
    /// 被换掉;锚跨越多次短追加时同样对得上。
    #[test]
    fn read_appended_detects_longer_rewrite() {
        let dir = temp_dir("rewrite");
        let file = dir.join("s.jsonl");
        let line = |i: usize| format!("{{\"step_index\":{i},\"type\":\"USER_INPUT\"}}\n");

        fs::write(&file, line(0)).unwrap();
        let mut cursor = TailCursor::default();
        read_appended(&file, &mut cursor).unwrap();
        // 一字节一字节地追加:锚由多段短读拼成,仍与文件对得上
        for b in line(1).as_bytes() {
            append_bytes(&file, &[*b]);
            assert_eq!(read_appended(&file, &mut cursor).unwrap(), [*b]);
        }
        let before = cursor.clone();

        // 重写:新内容比旧偏移长,但偏移之前的原文变了
        let rewritten = format!("{}{}{}", line(7), line(8), line(9));
        assert!(rewritten.len() as u64 > before.offset());
        fs::write(&file, &rewritten).unwrap();
        assert!(read_appended(&file, &mut cursor).is_none());
        assert_eq!(cursor, before, "认出重写时游标不动");

        // 前文原样、只在后面追加(普通增长)照常续读
        fs::write(&file, format!("{}{}{}", line(0), line(1), line(2))).unwrap();
        assert_eq!(
            read_appended(&file, &mut cursor).unwrap(),
            line(2).as_bytes()
        );

        fs::remove_dir_all(&dir).ok();
    }

    /// 一段带中文(多字节)、CRLF、空行、工具调用与提问/作答的 Claude 记录。
    fn claude_transcript() -> String {
        format!(
            "{}\r\n\n{}\n{}\n{}\n{}\n{}\n",
            claude_line("user", "你好,帮我改个 bug", "2026-01-01T00:00:00Z"),
            claude_line("assistant", "好的 ✅ 马上看", "2026-01-01T00:00:01Z"),
            claude_tool_line(),
            question_line(),
            answer_line(),
            claude_line("assistant", "改完了", "2026-01-01T00:00:04Z"),
        )
    }

    /// assistant 行:一句说明 + 两个工具调用(Read 带中文路径、Bash 多行命令)。
    fn claude_tool_line() -> String {
        r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"先读代码。"},{"type":"tool_use","id":"toolu_r","name":"Read","input":{"file_path":"D:\\项目\\src\\main.rs"}},{"type":"tool_use","id":"toolu_b","name":"Bash","input":{"command":"cargo   build\ncargo test","description":"构建"}}]}}"#.to_string()
    }

    // ── 工具活动(kind = "tool")镜像 ──

    /// 同一行:文本 → 工具(按块序),seq 连续;工具消息带结构化字段与 content 兜底。
    #[test]
    fn parser_emits_tool_messages_after_text() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let msgs = parser.feed(format!("{}\n", claude_tool_line()).as_bytes());
        assert_eq!(msgs.len(), 3, "{msgs:?}");
        assert_eq!(msgs[0].content, "先读代码。");
        assert_eq!(msgs[0].kind, None);
        let read = &msgs[1];
        assert_eq!(read.seq, 1);
        assert_eq!(read.source, "assistant");
        assert_eq!(read.kind.as_deref(), Some("tool"));
        assert_eq!(read.tool_name.as_deref(), Some("Read"));
        assert_eq!(read.tool_target.as_deref(), Some(r"D:\项目\src\main.rs"));
        assert_eq!(read.content, r"Read D:\项目\src\main.rs");
        assert_eq!(read.timestamp, "2026-01-01T00:00:02Z");
        let bash = &msgs[2];
        assert_eq!(bash.seq, 2);
        // 目标只取首行并折叠空白
        assert_eq!(bash.tool_target.as_deref(), Some("cargo build"));
        assert_eq!(bash.content, "Bash cargo build");
        assert!(bash.questions.is_empty() && bash.question_id.is_none());

        // 无目标的工具:content 兜底只有工具名,tool_target 缺省
        let todo = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t","name":"TodoWrite","input":{"todos":[]}}]}}"#;
        let msgs = parser.feed(format!("{todo}\n").as_bytes());
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].seq, 3, "seq 接着走");
        assert_eq!(msgs[0].content, "TodoWrite");
        assert_eq!(msgs[0].tool_target, None);
    }

    /// 带项目根构造:路径类目标出相对路径(content 兜底同步),命令不动;
    /// 根的大小写与末尾分隔符不影响,同前缀的兄弟目录不算根之下。
    #[test]
    fn parser_shortens_tool_paths_under_project_root() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, r"d:\项目\");
        let msgs = parser.feed(format!("{}\n", claude_tool_line()).as_bytes());
        assert_eq!(msgs.len(), 3, "{msgs:?}");
        assert_eq!(msgs[1].tool_target.as_deref(), Some(r"src\main.rs"));
        assert_eq!(msgs[1].content, r"Read src\main.rs");
        assert_eq!(msgs[2].tool_target.as_deref(), Some("cargo build"));

        let sibling = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t","name":"Read","input":{"file_path":"D:\\项目2\\a.rs"}}]}}"#;
        let msgs = parser.feed(format!("{sibling}\n").as_bytes());
        assert_eq!(msgs[0].tool_target.as_deref(), Some(r"D:\项目2\a.rs"));

        let mut parser = MirrorParser::new(MirrorAgent::Grok, r"D:\proj");
        let line = r#"{"timestamp":1788251329,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"call-r","title":"read_file","rawInput":{"target_file":"D:\\proj\\src\\cart.js"},"_meta":{"x.ai/tool":{"name":"read_file"}}}}}"#;
        let msgs = parser.feed(format!("{line}\n").as_bytes());
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert_eq!(msgs[0].tool_target.as_deref(), Some(r"src\cart.js"));
        assert_eq!(msgs[0].content, r"read_file src\cart.js");
    }

    /// 提问与别家工具同行:文本 → 工具 → 提问卡片;AskUserQuestion 本身不出工具行。
    /// 工具消息不清挂起,之后单独的工具行同样不清——卡片照常可点选。
    #[test]
    fn parser_tool_messages_keep_question_pending() {
        let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"确认一下"},{"type":"tool_use","id":"toolu_g","name":"Grep","input":{"pattern":"fn main"}},{"type":"tool_use","id":"toolu_q1","name":"AskUserQuestion","input":{"questions":[{"question":"选哪个?","header":"","options":[{"label":"A","description":""},{"label":"B","description":""}],"multiSelect":false}]}}]}}"#;
        let msgs = parser.feed(format!("{line}\n").as_bytes());
        let kinds: Vec<Option<&str>> = msgs.iter().map(|m| m.kind.as_deref()).collect();
        assert_eq!(kinds, [None, Some("tool"), Some("question")], "{msgs:?}");
        assert_eq!(msgs[1].tool_name.as_deref(), Some("Grep"));
        assert_eq!(msgs[2].seq, 2);
        assert!(parser.answer_keys(2, "toolu_q1", 0, 1).is_some());

        let tool_only = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_x","name":"Bash","input":{"command":"ls"}}]}}"#;
        let msgs = parser.feed(format!("{tool_only}\n").as_bytes());
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind.as_deref(), Some("tool"));
        let keys = parser
            .answer_keys(2, "toolu_q1", 0, 1)
            .expect("工具消息不该清掉挂起提问");
        assert_eq!(keys.keys, "\x1b[B\r");
    }

    /// Codex:function_call 出工具行;request_user_input 只出卡片不出工具行。
    #[test]
    fn parser_codex_tool_messages() {
        let mut parser = MirrorParser::new(MirrorAgent::Codex, PROJECT);
        let data = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"先看状态"}]}}"#,
            "\n",
            r#"{"timestamp":"t1","type":"response_item","payload":{"type":"function_call","name":"shell_command","arguments":"{\"command\":\"git status\",\"workdir\":\"D:\\\\proj\"}","call_id":"call_s"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_s","output":"clean"}}"#,
            "\n",
        );
        let msgs = parser.feed(data.as_bytes());
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert_eq!(msgs[1].kind.as_deref(), Some("tool"));
        assert_eq!(msgs[1].tool_name.as_deref(), Some("shell_command"));
        assert_eq!(msgs[1].tool_target.as_deref(), Some("git status"));
        assert_eq!(msgs[1].timestamp, "t1");

        let msgs = parser.feed(format!("{}\n", codex_question_line()).as_bytes());
        assert_eq!(msgs.len(), 1, "提问不重复出工具行: {msgs:?}");
        assert_eq!(msgs[0].kind.as_deref(), Some("question"));
        assert!(parser.answer_keys(2, "call_q1", 0, 0).is_some());
    }

    /// Grok:tool_call 首行先冲出被它收尾的文本,再出工具行;富化行/终态行不重复出;
    /// ask_user_question 只出卡片。
    #[test]
    fn parser_grok_tool_messages() {
        let mut parser = MirrorParser::new(MirrorAgent::Grok, PROJECT);
        let data = concat!(
            r#"{"timestamp":1788251320,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"我看一下"}}}}"#,
            "\n",
            r#"{"timestamp":1788251329,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"call-r","title":"read_file","rawInput":{"target_file":"src/lib.rs"},"_meta":{"x.ai/tool":{"name":"read_file"}}}}}"#,
            "\n",
            r#"{"timestamp":1788251329,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"call-r","kind":"read","title":"Read src/lib.rs","rawInput":{"variant":"ReadFile","target_file":"src/lib.rs"},"_meta":{"x.ai/tool":{"name":"read_file"}}}}}"#,
            "\n",
            r#"{"timestamp":1788251330,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"call-r","status":"completed","content":[]}}}"#,
            "\n",
        );
        let msgs = parser.feed(data.as_bytes());
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert_eq!(msgs[0].content, "我看一下");
        assert_eq!(msgs[1].kind.as_deref(), Some("tool"));
        assert_eq!(msgs[1].tool_name.as_deref(), Some("read_file"));
        assert_eq!(msgs[1].tool_target.as_deref(), Some("src/lib.rs"));
        assert_eq!(msgs[1].seq, 1);

        let ask = r#"{"timestamp":1788251400,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"call-g1","title":"ask_user_question","rawInput":{"questions":[{"question":"继续吗？","options":[{"label":"继续","description":""}]}]},"_meta":{"x.ai/tool":{"name":"ask_user_question"}}}}}"#;
        let msgs = parser.feed(format!("{ask}\n").as_bytes());
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert_eq!(msgs[0].kind.as_deref(), Some("question"));
    }

    /// OMP:文本 → 工具 → ask 卡片(ask 本身不出工具行)。
    #[test]
    fn parser_omp_tool_messages() {
        let mut parser = MirrorParser::new(MirrorAgent::Omp, PROJECT);
        let line = r#"{"type":"message","timestamp":"t1","message":{"role":"assistant","content":[{"type":"text","text":"跑一下"},{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"bun test"}},{"type":"toolCall","id":"ask-1","name":"ask","arguments":{"questions":[{"id":"q1","question":"Which?","options":[{"label":"A"}]}]}}]}}"#;
        let msgs = parser.feed(format!("{line}\n").as_bytes());
        let kinds: Vec<Option<&str>> = msgs.iter().map(|m| m.kind.as_deref()).collect();
        assert_eq!(kinds, [None, Some("tool"), Some("question")], "{msgs:?}");
        assert_eq!(msgs[1].content, "bash bun test");
        assert!(parser.answer_keys(2, "ask-1", 0, 0).is_some());
    }

    fn make_mixed(kinds: &[bool]) -> Vec<MirrorMessage> {
        kinds
            .iter()
            .enumerate()
            .map(|(i, &is_tool)| MirrorMessage {
                seq: i as u64,
                source: "assistant".into(),
                content: format!("m{i}"),
                kind: is_tool.then(|| "tool".to_string()),
                ..Default::default()
            })
            .collect()
    }

    /// 工具消息不计入页长:每条文本后跟 3 条工具,首屏仍带够 50 条文本,
    /// 页首是文本、它前面的工具行归下一页;翻页锚点接得上。
    #[test]
    fn history_slice_does_not_count_tool_messages() {
        // 120 组「文本 + 3 工具」= 480 条
        let kinds: Vec<bool> = (0..480).map(|i| i % 4 != 0).collect();
        let msgs = make_mixed(&kinds);
        let (page, has_more) = history_slice(&msgs, None, MIRROR_PAGE_SIZE);
        assert!(has_more);
        assert_eq!(page.iter().filter(|m| m.kind.is_none()).count(), 50);
        assert_eq!(page.len(), 200);
        assert_eq!(page.first().unwrap().seq, 280);
        assert!(page.first().unwrap().kind.is_none(), "页首是文本");
        assert_eq!(page.last().unwrap().seq, 479);

        let (page2, _) = history_slice(&msgs, Some(280), MIRROR_PAGE_SIZE);
        assert_eq!(page2.last().unwrap().seq, 279, "翻页无缝衔接");
        assert_eq!(page2.first().unwrap().seq, 80);
        let (page3, has_more3) = history_slice(&msgs, Some(80), MIRROR_PAGE_SIZE);
        assert_eq!(page3.first().unwrap().seq, 0);
        assert!(!has_more3);
    }

    /// 连着几百次工具调用、中间没有文本:单页总条数封顶。
    #[test]
    fn history_slice_caps_long_tool_runs() {
        let mut kinds = vec![false];
        kinds.extend(std::iter::repeat_n(true, 1000));
        let msgs = make_mixed(&kinds);
        let (page, has_more) = history_slice(&msgs, None, MIRROR_PAGE_SIZE);
        assert_eq!(page.len(), MIRROR_PAGE_MAX_MESSAGES);
        assert_eq!(page.last().unwrap().seq, 1000);
        assert!(has_more);
    }

    /// 切块位置落在任何地方(含多字节字符中间、CRLF 中间)都与整块喂入逐条一致 ——
    /// 换绑改成分块读之后,这是「行为不变」的全部前提。
    #[test]
    fn feed_is_chunking_invariant() {
        let data = claude_transcript();
        let bytes = data.as_bytes();
        let whole = MirrorParser::new(MirrorAgent::Claude, PROJECT).feed(bytes);
        assert!(whole.len() >= 4, "样本至少要产出几条消息: {whole:?}");
        for size in 1..=bytes.len() {
            let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
            let mut got = Vec::new();
            for chunk in bytes.chunks(size) {
                got.extend(parser.feed(chunk));
            }
            assert_eq!(got, whole, "块大小 {size} 时结果与整块喂入不一致");
        }
    }

    /// 分块整份解析 = 原来的「整读 + 一次喂」;尾部没写完的半行留在解析器里,
    /// 偏移照样推到文件尾,之后的增量泵从那里接着读就能把它补全。
    #[test]
    fn parse_whole_file_matches_single_read_and_keeps_partial_line() {
        let dir = std::env::temp_dir().join(format!(
            "mt-mirror-parse-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.jsonl");
        let tail = claude_line("user", "还没写完的一行", "2026-01-01T00:00:05Z");
        let (head, rest) = tail.split_at(tail.len() / 2);
        let data = format!("{}{head}", claude_transcript());
        fs::write(&file, &data).unwrap();

        let bytes = fs::read(&file).unwrap();
        let expected = MirrorParser::new(MirrorAgent::Claude, PROJECT).feed(&bytes);
        let mut whole = TailCursor::default();
        assert_eq!(read_appended(&file, &mut whole).unwrap(), bytes);
        for chunk in [1, 7, 64, REBIND_CHUNK] {
            let mut parser = MirrorParser::new(MirrorAgent::Claude, PROJECT);
            let (msgs, cursor) = parse_whole_file_chunked(&file, &mut parser, chunk).unwrap();
            assert_eq!(msgs, expected, "块大小 {chunk}");
            assert_eq!(cursor, whole, "游标(偏移 + 锚)必须推到文件尾(含半行)");

            // 半行由之后的增量读补全
            let more = parser.feed(format!("{rest}\n").as_bytes());
            assert_eq!(more.len(), 1);
            assert_eq!(more[0].content, "还没写完的一行");
            assert_eq!(more[0].seq, expected.len() as u64, "seq 接着换绑时的编号走");
        }
        assert!(
            parse_whole_file(
                &dir.join("missing.jsonl"),
                &mut MirrorParser::new(MirrorAgent::Claude, PROJECT)
            )
            .is_none(),
            "打不开返回 None,调用方下一轮重试"
        );
        fs::remove_dir_all(&dir).ok();
    }
}
