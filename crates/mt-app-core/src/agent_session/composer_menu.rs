//! 参考 T3 Code 的 Composer 触发器、`/` 与 `$` 技能补全打分排序、去重及多 Provider Skill 派发纯逻辑。
//!
//! 对标 T3 Code：
//! - `packages/shared/src/composerTrigger.ts`：任意位置 `/` 与 `$` 触发检测、路径词排除（`/src/a.ts`）、
//!   货币金额排除（`$5` / `$9.99` / `$10k`）、范围替换与尾随空格吞并；
//! - `packages/client-runtime/src/providerSkills.ts`：`is_skill_user_invocable`、同名去重、
//!   `skills_for_slash_menu`、`slash_commands_for_slash_menu`（消除 Claude 把 skill 同时报进
//!   `init.commands` 的重复）、来源分类（`app/repo/project/personal/system/other`）、`/reload-skills` 识别；
//! - `packages/shared/src/searchRanking.ts` + `apps/web/src/providerSkillSearch.ts` +
//!   `apps/web/src/components/chat/composerSlashCommandSearch.ts`：位置过滤（仅行首显示 Provider 命令，
//!   任意位置保留 Skill 与 `/model`）、`/skill` / `/skill:<q>` / `/sk` 查询、多层级打分与子序列模糊匹配；
//! - `apps/server/src/provider/Drivers/ClaudeSkillDispatch.ts` + `CodexAdapterV2.ts`：
//!   将用户输入任意位置中的 `$skill` 转换为 Claude Code 原生展开所需的末段 `/name` block（含
//!   `disable-model-invocation: true` 回退路径指引）以及 Codex 规范化 `$name`。

use std::collections::{HashMap, HashSet};

use super::model::{SkillOption, SlashCommandOption};

/// Composer 当前光标下的补全触发类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerTriggerKind {
    File,
    SlashCommand,
    Skill,
}

/// 命中的补全触发词及其在原字符串中的 UTF-8 字节区间 `[range_start, range_end)`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerTrigger {
    pub kind: ComposerTriggerKind,
    pub query: String,
    pub range_start: usize,
    pub range_end: usize,
}

impl ComposerTrigger {
    pub fn at_prompt_start(&self) -> bool {
        self.range_start == 0
    }

    /// Esc 关闭菜单时记下的键：只看触发类型与 token 起点（orca `use-native-chat-picker-dismissal`）——
    /// 在已关掉的 token 里接着打字仍保持关闭，删掉这个 token（触发消失）后才会重新弹出。
    pub fn cache_key(&self) -> String {
        let tag = match self.kind {
            ComposerTriggerKind::File => "file",
            ComposerTriggerKind::SlashCommand => "slash",
            ComposerTriggerKind::Skill => "skill",
        };
        format!("{tag}:{}", self.range_start)
    }
}

/// 技能来源分类（对齐 t3code `ProviderSkillSourceKind`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillSourceKind {
    App,
    Repo,
    Project,
    Personal,
    System,
    Other,
}

/// 客户端内置斜杠命令（不走 Provider 文本，直接触发客户端操作）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinSlashCommand {
    Model,
    Effort,
    Plan,
    Default,
    /// `/fork`：从最新一条可分叉的回复分叉（宿主执行）。
    Fork,
    /// `/goal`：进入 Goal 模式（R5#7）。Codex 是宿主命令；Claude 等只在 agent 自带 `/goal` 时
    /// 出现，替掉 agent 那一行（orca `structuredAgentSessionPickEntersGoalMode`）。
    Goal,
    /// `/side 问题`：在旁边分叉出的会话里问个题外问题（R1#46）。选中只补全成 `/side `，发送才执行。
    Side,
    /// `/btw 问题`：同 `/side`。
    Btw,
}

impl BuiltinSlashCommand {
    pub const ALL: [Self; 8] = [
        Self::Model,
        Self::Effort,
        Self::Plan,
        Self::Default,
        Self::Fork,
        Self::Goal,
        Self::Side,
        Self::Btw,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Effort => "effort",
            Self::Plan => "plan",
            Self::Default => "default",
            Self::Fork => "fork",
            Self::Goal => "goal",
            Self::Side => "side",
            Self::Btw => "btw",
        }
    }

    /// 菜单里 token 后的参数提示（orca `argumentHint`）。
    pub const fn argument_hint(self) -> &'static str {
        match self {
            Self::Model => "[model]",
            Self::Effort => "[level]",
            Self::Side | Self::Btw => "<question>",
            Self::Plan | Self::Default | Self::Fork | Self::Goal => "",
        }
    }

    /// 切模式 / 分叉的命令只在句首有意义（句中选到它也只是补全文本，不会执行）。
    pub const fn requires_prompt_start(self) -> bool {
        match self {
            Self::Model | Self::Effort => false,
            Self::Plan | Self::Default | Self::Fork | Self::Goal | Self::Side | Self::Btw => true,
        }
    }

    /// 选中只补全成文本、等发送时才执行的命令（`/side`、`/btw` 后面要写问题）。
    pub const fn completes_only(self) -> bool {
        matches!(self, Self::Side | Self::Btw)
    }
}

/// `/` 菜单中参与位置过滤、打分与排序的条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlashMenuItem {
    Builtin {
        command: BuiltinSlashCommand,
        description: String,
    },
    ProviderCommand(SlashCommandOption),
    Skill(SkillOption),
}

// ─── 1. 触发词检测与防误触发 ────────────────────────────────────────

fn clamp_char_boundary(text: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// 词内第二个 `/` 或 `\` 让整个词成为路径（如 `/src/main.rs`、`/usr/bin`），即使光标停在前面。
pub fn is_path_word(text: &str, word_start: usize, cursor: usize) -> bool {
    let start = clamp_char_boundary(text, word_start);
    let mut word_end = clamp_char_boundary(text, cursor);
    for (rel, ch) in text[word_end..].char_indices() {
        if ch.is_whitespace() {
            word_end += rel;
            return after_first_char_has_sep(&text[start..word_end]);
        }
    }
    after_first_char_has_sep(&text[start..])
}

fn after_first_char_has_sep(word: &str) -> bool {
    let mut chars = word.chars();
    let _ = chars.next();
    chars.as_str().contains(['/', '\\'])
}

/// `$5`、`€9.99`、`$10k`、`($5)` 等金额写法不触发 skill 菜单（对齐 t3code `isCurrencyAmountQuery`）。
pub fn is_currency_amount_query(query: &str) -> bool {
    if query.is_empty() {
        return false;
    }
    let bytes = query.as_bytes();
    let mut i = 0;
    if bytes[i] == b'.' {
        i += 1;
    }
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return false;
    }
    while i < bytes.len() && (bytes[i].is_ascii_digit() || matches!(bytes[i], b',' | b'.' | b'_')) {
        i += 1;
    }
    if i < bytes.len() {
        if matches!(
            bytes[i],
            b'k' | b'K' | b'm' | b'M' | b'b' | b'B' | b't' | b'T'
        ) {
            i += 1;
        } else if matches!(bytes[i], b'e' | b'E') {
            let exp_start = i + 1;
            let mut j = exp_start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > exp_start {
                i = j;
            }
        }
    }
    while i < bytes.len() && matches!(bytes[i], b'.' | b',' | b';' | b':' | b'!' | b'?' | b')') {
        i += 1;
    }
    i == bytes.len()
}

/// `$HOME`、`$PATH`、`$CARGO_TARGET_DIR` 等全大写环境变量写法不触发 skill 菜单（§5.6）。
pub fn is_env_var_query(query: &str) -> bool {
    if query.len() < 2 {
        return false;
    }
    let bytes = query.as_bytes();
    if !(bytes[0].is_ascii_uppercase() || bytes[0] == b'_') {
        return false;
    }
    let has_upper = bytes.iter().any(|b| b.is_ascii_uppercase());
    has_upper
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

/// 识别常见货币符号（Unicode `\p{Sc}` 子集，含 `$` / `€` / `£` / `¥` / `₩` / `₹` / `₽` / `¢` / `¤`）。
pub fn is_currency_symbol(ch: char) -> bool {
    matches!(
        ch,
        '$' | '¢'
            | '£'
            | '¤'
            | '¥'
            | '€'
            | '₩'
            | '₹'
            | '₽'
            | '₺'
            | '₴'
            | '₦'
            | '₱'
            | '฿'
            | '₫'
            | '₪'
            | '₡'
            | '₵'
            | '₸'
            | '₿'
            | '＄'
            | '￥'
    )
}

/// 在光标 `cursor_byte` 处检测 `@文件`、`/命令或技能` 或 `$技能` 触发词。
///
/// 对齐 orca `native-chat-picker-triggers.ts`：
/// - `/` 不局限于行首，任意空白后均可触发（句中命令只补全、不派发）；
/// - 排除路径词（`/src/a.ts`）；
/// - `$` 只在技能前缀是 `$` 的 agent（Codex，`skill_dollar == true`）上触发，且只认 `$` 一个符号；
///   排除金额（`$9.99` / `$10k`）、全大写环境变量（`$HOME`）与 `$(`。
pub fn detect_composer_trigger(
    text: &str,
    cursor_byte: usize,
    skill_dollar: bool,
) -> Option<ComposerTrigger> {
    let cursor = clamp_char_boundary(text, cursor_byte);
    let prefix = &text[..cursor];
    let token_start = prefix
        .rfind(|c: char| c.is_whitespace())
        .map(|ws_start| {
            let ch = prefix[ws_start..].chars().next().unwrap();
            ws_start + ch.len_utf8()
        })
        .unwrap_or(0);
    if token_start >= cursor {
        return None;
    }
    let token = &text[token_start..cursor];
    let head = token.chars().next()?;
    let rest = &token[head.len_utf8()..];

    if head == '/' {
        if is_path_word(text, token_start, cursor) {
            return None;
        }
        return Some(ComposerTrigger {
            kind: ComposerTriggerKind::SlashCommand,
            query: rest.to_string(),
            range_start: token_start,
            range_end: cursor,
        });
    }
    if head == '$' {
        if !skill_dollar
            || is_currency_amount_query(rest)
            || is_env_var_query(rest)
            || rest.starts_with('(')
            || rest.starts_with('{')
        {
            return None;
        }
        return Some(ComposerTrigger {
            kind: ComposerTriggerKind::Skill,
            query: rest.to_string(),
            range_start: token_start,
            range_end: cursor,
        });
    }
    if head == '@' {
        return Some(ComposerTrigger {
            kind: ComposerTriggerKind::File,
            query: rest.to_string(),
            range_start: token_start,
            range_end: cursor,
        });
    }
    None
}

/// 若替换串以空格结尾且原文本紧随 `range_end` 已经是空格，吞并该空格避免出现双空格。
pub fn extend_replacement_range_for_trailing_space(
    text: &str,
    range_end: usize,
    replacement: &str,
) -> usize {
    let end = clamp_char_boundary(text, range_end);
    if replacement.ends_with(' ') && text[end..].starts_with(' ') {
        end + 1
    } else {
        end
    }
}

/// 替换 `[range_start, range_end)` 为 `replacement`，返回 `(新文本, 新光标字节偏移)`。
pub fn replace_text_range(
    text: &str,
    range_start: usize,
    range_end: usize,
    replacement: &str,
) -> (String, usize) {
    let start = clamp_char_boundary(text, range_start);
    let end = clamp_char_boundary(text, range_end).max(start);
    let mut out = String::with_capacity(text.len() - (end - start) + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(replacement);
    out.push_str(&text[end..]);
    (out, start + replacement.len())
}

// ─── 2. Skill 可见性、去重、来源分类与热重载识别 ────────────────────

/// 与 t3code `isProviderSkillUserInvocable` 同口径。
pub fn is_skill_user_invocable(skill: &SkillOption) -> bool {
    skill.enabled && skill.user_invocable
}

/// 按小写 `name` 去重（保留先出现的更高优先级条目）。
pub fn dedupe_skills_by_name(skills: &[SkillOption]) -> Vec<SkillOption> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(skills.len());
    for skill in skills {
        let key = skill.name.trim().to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            out.push(skill.clone());
        }
    }
    out
}

/// 获取在 `/` 菜单中展示的技能列表（对齐 `getProviderSkillsForSlashMenu`）。
pub fn skills_for_slash_menu(
    skills: &[SkillOption],
    show_skills_in_slash_menu: bool,
) -> Vec<SkillOption> {
    if !show_skills_in_slash_menu {
        return Vec::new();
    }
    let visible: Vec<SkillOption> = skills
        .iter()
        .filter(|s| is_skill_user_invocable(s))
        .cloned()
        .collect();
    dedupe_skills_by_name(&visible)
}

/// 剔除与用户可调用 skill 同名的 Provider 原生命令（对齐 `getProviderSlashCommandsForSlashMenu`），
/// 并给出空查询时的展示顺序。
///
/// - Claude Code 会把每个 `user-invocable` skill 同时列进 `init.commands`，不剔除会导致 `/` 菜单重复两行；
/// - 与客户端内置命令同名的（`/model`）也剔除，客户端那一行直接开选择器；
/// - CLI 自带命令按名字排在前面，其余保持 CLI 上报顺序：Claude 把几十个技能型命令排在 `clear` /
///   `compact` 之前，不重排的话只敲 `/` 时这些常用命令落在菜单截断线之外。
pub fn slash_commands_for_slash_menu(
    commands: &[SlashCommandOption],
    skills: &[SkillOption],
) -> Vec<SlashCommandOption> {
    let mut hidden: HashSet<String> = skills
        .iter()
        .filter(|s| is_skill_user_invocable(s))
        .map(|s| s.name.trim().to_ascii_lowercase())
        .collect();
    hidden.extend(
        BuiltinSlashCommand::ALL
            .iter()
            .filter(|c| **c != BuiltinSlashCommand::Goal)
            .map(|c| c.name().to_string()),
    );
    let mut seen_cmds = HashSet::new();
    let (mut builtin, rest): (Vec<_>, Vec<_>) = commands
        .iter()
        .filter(|cmd| {
            let key = cmd.name.trim().to_ascii_lowercase();
            // agent 自带的 `/goal` 换成宿主那一行（进 Goal 模式）；同名的自定义命令照常列出
            let replaced_goal = cmd.builtin && key == BuiltinSlashCommand::Goal.name();
            !key.is_empty() && !hidden.contains(&key) && !replaced_goal && seen_cmds.insert(key)
        })
        .cloned()
        .partition(|cmd| cmd.builtin);
    builtin.sort_by_cached_key(|cmd| cmd.name.to_ascii_lowercase());
    builtin.extend(rest);
    builtin
}

/// 归类技能来源（对齐 `resolveProviderSkillSourceKind`）。
pub fn resolve_skill_source_kind(skill: &SkillOption) -> SkillSourceKind {
    if let Some(path) = skill.path.as_deref() {
        let normalized = path.replace('\\', "/");
        if normalized.contains("/.codex/plugins/") || normalized.contains("/.agents/plugins/") {
            return SkillSourceKind::App;
        }
    }
    match skill.scope.trim().to_ascii_lowercase().as_str() {
        "app" | "plugin" => SkillSourceKind::App,
        "repo" | "repository" => SkillSourceKind::Repo,
        "project" | "workspace" | "local" => SkillSourceKind::Project,
        "user" | "personal" => SkillSourceKind::Personal,
        "system" | "builtin" => SkillSourceKind::System,
        _ => SkillSourceKind::Other,
    }
}

/// 判断用户刚发送的文本是否是重载技能/插件命令（对齐 `isSkillReloadCommand`）。
pub fn is_skill_reload_command(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    trimmed.eq_ignore_ascii_case("/reload-skills")
        || trimmed.eq_ignore_ascii_case("/reload-plugins")
}

/// `/compact [说明]`：是压缩命令时返回附带的说明（没有为空串），否则 `None`。
/// 照 Claude CLI 的斜杠命令口径（orca `claudeDispatchInvokesSlashCommand`）：开头有空白不算、
/// 命令名区分大小写、与说明之间要隔空白（`/compactly` 不算）。
pub fn compact_command_instructions(prompt: &str) -> Option<&str> {
    let rest = prompt.strip_prefix("/compact")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

/// 用户消息是不是 `/compact` 压缩命令（可带说明）。
pub fn is_compact_command(prompt: &str) -> bool {
    compact_command_instructions(prompt).is_some()
}

// ─── 3. 位置过滤与多层级打分排序 ───────────────────────────────────

/// 按光标是否在消息开头过滤 `/` 菜单候选（orca `native-chat-composer-autocomplete.ts:81-102`）：
/// - 行首：保留全部（宿主命令 + agent 命令 + Skills）；
/// - 句中：agent 命令与 Skills 照列（命令只补全、不派发），只藏掉必须在句首执行的宿主命令。
pub fn slash_items_for_prompt_position(
    items: Vec<SlashMenuItem>,
    is_at_prompt_start: bool,
) -> Vec<SlashMenuItem> {
    if is_at_prompt_start {
        return items;
    }
    items
        .into_iter()
        .filter(|item| match item {
            SlashMenuItem::Skill(_) | SlashMenuItem::ProviderCommand(_) => true,
            SlashMenuItem::Builtin { command, .. } => !command.requires_prompt_start(),
        })
        .collect()
}

struct QueryScoreSpec<'a> {
    value: &'a str,
    query: &'a str,
    exact_base: i64,
    prefix_base: Option<i64>,
    boundary_base: Option<i64>,
    includes_base: Option<i64>,
    fuzzy_base: Option<i64>,
    boundary_markers: &'a [char],
}

const DEFAULT_BOUNDARIES: &[char] = &[' ', '-', '_', '/'];
const IDENT_BOUNDARIES: &[char] = &['-', '_', '/'];

fn length_penalty(value: &str, query: &str) -> i64 {
    let v_len = value.chars().count();
    let q_len = query.chars().count();
    v_len.saturating_sub(q_len).min(64) as i64
}

fn find_boundary_match_char_index(value: &str, query: &str, markers: &[char]) -> Option<i64> {
    let mut best: Option<usize> = None;
    for &marker in markers {
        let mut needle = String::with_capacity(marker.len_utf8() + query.len());
        needle.push(marker);
        needle.push_str(query);
        if let Some(byte_idx) = value.find(&needle) {
            let char_idx = value[..byte_idx].chars().count() + 1;
            if best.is_none_or(|b| char_idx < b) {
                best = Some(char_idx);
            }
        }
    }
    best.map(|i| i as i64)
}

/// 顺序子序列模糊打分（越低越好；对齐 t3code `scoreSubsequenceMatch`）。
fn score_subsequence_match(value: &str, query: &str) -> Option<i64> {
    let q_chars: Vec<char> = query.chars().collect();
    if q_chars.is_empty() {
        return Some(0);
    }
    let v_chars: Vec<char> = value.chars().collect();
    let mut qi = 0usize;
    let mut first_idx: Option<usize> = None;
    let mut prev_idx: Option<usize> = None;
    let mut gap_penalty = 0i64;

    for (vi, &vc) in v_chars.iter().enumerate() {
        if vc != q_chars[qi] {
            continue;
        }
        if first_idx.is_none() {
            first_idx = Some(vi);
        }
        if let Some(prev) = prev_idx {
            gap_penalty += (vi - prev - 1) as i64;
        }
        prev_idx = Some(vi);
        qi += 1;
        if qi == q_chars.len() {
            let first = first_idx.unwrap_or(0);
            let span_penalty = (vi - first + 1 - q_chars.len()) as i64;
            let len_penalty = v_chars.len().saturating_sub(q_chars.len()).min(64) as i64;
            return Some((first as i64) * 2 + gap_penalty * 3 + span_penalty + len_penalty);
        }
    }
    None
}

fn score_query_match(spec: QueryScoreSpec<'_>) -> Option<i64> {
    if spec.value.is_empty() || spec.query.is_empty() {
        return None;
    }
    let penalty = length_penalty(spec.value, spec.query);
    if spec.value == spec.query {
        return Some(spec.exact_base);
    }
    if let Some(base) = spec.prefix_base
        && spec.value.starts_with(spec.query)
    {
        return Some(base + penalty);
    }
    if let Some(base) = spec.boundary_base
        && let Some(b_idx) =
            find_boundary_match_char_index(spec.value, spec.query, spec.boundary_markers)
    {
        return Some(base + b_idx * 2 + penalty);
    }
    if let Some(base) = spec.includes_base
        && let Some(byte_idx) = spec.value.find(spec.query)
    {
        let char_idx = spec.value[..byte_idx].chars().count() as i64;
        return Some(base + char_idx * 2 + penalty);
    }
    if let Some(base) = spec.fuzzy_base
        && let Some(fuzzy) = score_subsequence_match(spec.value, spec.query)
    {
        return Some(base + fuzzy);
    }
    None
}

/// 只靠描述命中的分数：排在一切名字 / 别名命中（含子序列模糊）之后。
///
/// 口径对齐 orca `shared/native-chat/input/composer/native-chat-picker-items.ts` 的 `getMatchRank`：
/// 名字分 0–3 档（精确 / 前缀 / 包含 / 子序列），名字没命中时描述只做子串包含、排第 4 档；
/// `$` 菜单不比对描述（`buildNativeChatPickerItems` 的 `trigger === '/'`），scope 一律不比对。
/// B4 曾给描述前缀 / 词界分 20–36，比名字的模糊命中（100+）还靠前（E2E：`/comp` 把描述里带
/// 「compaction」的技能顶到前面）。
const DESCRIPTION_MATCH_SCORE: i64 = 1_000_000;

/// 名字没命中时按描述子串兜底（见 [`DESCRIPTION_MATCH_SCORE`]）。
fn description_match(descriptions: &[&str], query_lower: &str) -> Option<i64> {
    descriptions
        .iter()
        .any(|d| !d.is_empty() && d.to_lowercase().contains(query_lower))
        .then_some(DESCRIPTION_MATCH_SCORE)
}

/// 单条 Skill 的查询打分（越低越好；名字档对齐 t3code `scoreProviderSkill`）。
/// `match_descriptions`：`/` 菜单为 true（名字没命中时按描述子串兜底），`$` 菜单为 false。
pub fn score_skill(
    skill: &SkillOption,
    query_lower: &str,
    match_descriptions: bool,
) -> Option<i64> {
    let name = skill.name.to_lowercase();
    let label = skill.display_label().to_lowercase();

    let by_name = [
        score_query_match(QueryScoreSpec {
            value: &name,
            query: query_lower,
            exact_base: 0,
            prefix_base: Some(2),
            boundary_base: Some(4),
            includes_base: Some(6),
            fuzzy_base: Some(100),
            boundary_markers: IDENT_BOUNDARIES,
        }),
        score_query_match(QueryScoreSpec {
            value: &label,
            query: query_lower,
            exact_base: 1,
            prefix_base: Some(3),
            boundary_base: Some(5),
            includes_base: Some(7),
            fuzzy_base: Some(110),
            boundary_markers: DEFAULT_BOUNDARIES,
        }),
    ]
    .into_iter()
    .flatten()
    .min();
    if by_name.is_some() || !match_descriptions {
        return by_name;
    }
    description_match(
        &[
            skill.short_description.as_deref().unwrap_or(""),
            &skill.description,
        ],
        query_lower,
    )
}

fn score_slash_menu_item(item: &SlashMenuItem, query_lower: &str) -> Option<i64> {
    match item {
        SlashMenuItem::Skill(skill) => {
            if query_lower == "skill" {
                return Some(0);
            }
            let skill_query = query_lower.strip_prefix("skill:").unwrap_or(query_lower);
            if skill_query.is_empty() {
                return Some(0);
            }
            if let Some(score) = score_skill(skill, skill_query, true) {
                return Some(score);
            }
            // 输入 `/sk` 等 `"skill"` 前缀时把 skills 兜底带出排在命令之后
            if "skill".starts_with(query_lower) {
                return Some(i64::MAX);
            }
            None
        }
        SlashMenuItem::Builtin {
            command,
            description,
        } => score_query_match(QueryScoreSpec {
            value: command.name(),
            query: query_lower,
            exact_base: 0,
            prefix_base: Some(2),
            boundary_base: Some(4),
            includes_base: Some(6),
            fuzzy_base: Some(100),
            boundary_markers: IDENT_BOUNDARIES,
        })
        .or_else(|| description_match(&[description], query_lower)),
        SlashMenuItem::ProviderCommand(cmd) => {
            let primary = cmd.name.to_lowercase();
            // 别名与主名同档，只差 1 分：`/new` 精确命中别名时 `/clear` 排第一，
            // 但比不过另一条主名正好叫 `new` 的命令
            let alias_score = cmd
                .aliases
                .iter()
                .filter_map(|alias| {
                    score_query_match(QueryScoreSpec {
                        value: &alias.to_lowercase(),
                        query: query_lower,
                        exact_base: 1,
                        prefix_base: Some(3),
                        boundary_base: Some(5),
                        includes_base: Some(7),
                        fuzzy_base: Some(101),
                        boundary_markers: IDENT_BOUNDARIES,
                    })
                })
                .min();
            [
                score_query_match(QueryScoreSpec {
                    value: &primary,
                    query: query_lower,
                    exact_base: 0,
                    prefix_base: Some(2),
                    boundary_base: Some(4),
                    includes_base: Some(6),
                    fuzzy_base: Some(100),
                    boundary_markers: IDENT_BOUNDARIES,
                }),
                alias_score,
            ]
            .into_iter()
            .flatten()
            .min()
            .or_else(|| description_match(&[&cmd.description], query_lower))
        }
    }
}

fn slash_tie_breaker(item: &SlashMenuItem) -> (u8, String) {
    match item {
        SlashMenuItem::Builtin { command, .. } => (0, command.name().to_string()),
        SlashMenuItem::ProviderCommand(cmd) => {
            (if cmd.builtin { 1 } else { 2 }, cmd.name.to_lowercase())
        }
        SlashMenuItem::Skill(skill) => (3, skill.name.to_lowercase()),
    }
}

/// `/` 菜单排序结果：命令块在前、技能块在后（各自按分数排），`best` 是全局分数最好的那一项
/// 的下标（Enter 高亮跳到它，orca `native-chat-picker-items.ts:146-151,262-279`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashMenuRanking {
    pub items: Vec<SlashMenuItem>,
    pub best: usize,
}

/// 在 `/` 菜单候选中打分过滤，并按「命令块 → 技能块」两段排序。
pub fn rank_slash_menu_items(items: Vec<SlashMenuItem>, query: &str) -> SlashMenuRanking {
    let normalized = query.trim().trim_start_matches('/').to_lowercase();
    let is_skill = |item: &SlashMenuItem| matches!(item, SlashMenuItem::Skill(_));
    if normalized.is_empty() {
        let (commands, skills): (Vec<_>, Vec<_>) = items.into_iter().partition(|i| !is_skill(i));
        let mut items = commands;
        items.extend(skills);
        return SlashMenuRanking { items, best: 0 };
    }
    let mut ranked: Vec<(i64, (u8, String), SlashMenuItem)> = items
        .into_iter()
        .filter_map(|item| {
            let score = score_slash_menu_item(&item, &normalized)?;
            let tb = slash_tie_breaker(&item);
            Some((score, tb, item))
        })
        .collect();
    ranked.sort_by(|a, b| {
        is_skill(&a.2)
            .cmp(&is_skill(&b.2))
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    let best = ranked
        .iter()
        .enumerate()
        .min_by(|(ia, a), (ib, b)| a.0.cmp(&b.0).then_with(|| ia.cmp(ib)))
        .map(|(i, _)| i)
        .unwrap_or(0);
    SlashMenuRanking {
        items: ranked.into_iter().map(|(_, _, item)| item).collect(),
        best,
    }
}

/// 在 `/` 菜单候选中打分过滤与排序（只要列表，见 [`rank_slash_menu_items`]）。
pub fn search_slash_menu_items(items: Vec<SlashMenuItem>, query: &str) -> Vec<SlashMenuItem> {
    rank_slash_menu_items(items, query).items
}

/// 在 `$` 技能菜单中过滤排序用户可调用 Skills（对齐 `searchProviderSkills`）。
pub fn search_skill_items(skills: &[SkillOption], query: &str) -> Vec<SkillOption> {
    let visible = skills_for_slash_menu(skills, true);
    let normalized = query
        .trim()
        .trim_start_matches(is_currency_symbol)
        .to_lowercase();
    if normalized.is_empty() {
        return visible;
    }
    let mut ranked: Vec<(i64, String, SkillOption)> = visible
        .into_iter()
        .filter_map(|skill| {
            // `$` 只比对名字：`$CODEX_HOME` 这类 shell 变量不该按描述命中技能（orca 同）
            let score = score_skill(&skill, &normalized, false)?;
            let tb = format!("{}\0{}", skill.display_label().to_lowercase(), skill.name);
            Some((score, tb, skill))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().map(|(_, _, skill)| skill).collect()
}

// ─── 4. `$skill` 行内引用提取、Claude 派发规划与 Codex 规范化 ───────

#[derive(Clone, Debug, PartialEq, Eq)]
struct SkillMentionSpan {
    /// 符号（如 `$`）起始字节偏移
    start: usize,
    /// 技能名结束字节偏移
    end: usize,
    name: String,
}

fn is_skill_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, ':' | '_' | '-')
}

/// 扫描文本中全部合法的 `$skill` / 货币符 skill mention（对齐 t3code `SKILL_MENTION_PATTERN`）。
///
/// 规则：
/// - 必须位于文本开头或空白字符之后；
/// - 以货币符号起头，名称首字符为 ASCII 字母或数字，后续为 `[A-Za-z0-9:_-]`，且至少含一个 ASCII 字母；
/// - 必须位于文本末尾或紧跟空白字符；
/// - 排除 `$5`、`$10k` 等纯金额写法。
fn find_skill_mention_spans(text: &str) -> Vec<SkillMentionSpan> {
    let mut out = Vec::new();
    let mut prev_is_ws_or_start = true;

    for (idx, ch) in text.char_indices() {
        if prev_is_ws_or_start && is_currency_symbol(ch) {
            let name_start = idx + ch.len_utf8();
            let rest = &text[name_start..];
            let name_len = rest
                .char_indices()
                .take_while(|(_, c)| is_skill_name_char(*c))
                .last()
                .map(|(i, c)| i + c.len_utf8())
                .unwrap_or(0);
            let name_end = name_start + name_len;
            let name = &text[name_start..name_end];
            let trailing_ok = text[name_end..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
            let starts_alnum = name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
            let has_letter = name.chars().any(|c| c.is_ascii_alphabetic());

            if !name.is_empty()
                && trailing_ok
                && starts_alnum
                && has_letter
                && !is_currency_amount_query(name)
                && !(ch == '$' && is_env_var_query(name))
            {
                out.push(SkillMentionSpan {
                    start: idx,
                    end: name_end,
                    name: name.to_string(),
                });
            }
        }
        prev_is_ws_or_start = ch.is_whitespace();
    }
    out
}

/// Claude Code 的 skill 派发规划结果（对齐 t3code `ClaudeSkillDispatch`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeSkillDispatch {
    /// 当 skill 不在消息最开头时，保存完整原始消息（已把 `$name` 换成 `/name`，并对非末尾的
    /// `disable-model-invocation: true` 技能附上路径提示）；若 skill 位于消息开头则为 `None`。
    pub leading_text: Option<String>,
    /// 以最后一个 `/name` 起头并携带其后全部参数文本的末段内容块（Claude 仅展开末段 `/name` 块）。
    pub command_text: String,
}

/// 将用户输入的 `$skill` 提及规划为 Claude Code stream-json 原生可展开的文本块布局。
///
/// 对齐 t3code `ClaudeSkillDispatch.ts::planClaudeSkillDispatch`：
/// Claude Code 仅在 user message 的最后一个 text block 以 `/name` 开头时触发 skill 原生展开；
/// 若用户在一句话中间提及 `$skill` 或串联多个 `$skill`，保留完整前导上下文作为前一个 text block，
/// 并将最后一个 skill 作为末尾 `/name ...` block；若前面出现 `disable-model-invocation: true`
/// 的 skill，为其追加原始 `SKILL.md` 路径提示。
pub fn plan_claude_skill_dispatch(
    prompt: &str,
    skills: &[SkillOption],
) -> Option<ClaudeSkillDispatch> {
    if skills.is_empty() {
        return None;
    }
    let by_name: HashMap<String, &SkillOption> = skills
        .iter()
        .filter(|s| is_skill_user_invocable(s))
        .map(|s| (s.name.to_ascii_lowercase(), s))
        .collect();

    let mentions: Vec<(SkillMentionSpan, &SkillOption)> = find_skill_mention_spans(prompt)
        .into_iter()
        .filter_map(|span| {
            let skill = *by_name.get(&span.name.to_ascii_lowercase())?;
            Some((span, skill))
        })
        .collect();

    let (last_span, last_skill) = mentions.last()?;

    let mut annotated: HashSet<String> = HashSet::new();
    annotated.insert(last_skill.name.to_ascii_lowercase());

    let mut prompt_with_slashes = String::with_capacity(prompt.len() + 64);
    let mut cursor = 0usize;
    for (span, skill) in &mentions {
        prompt_with_slashes.push_str(&prompt[cursor..span.start]);
        prompt_with_slashes.push('/');
        prompt_with_slashes.push_str(&skill.name);
        let key = skill.name.to_ascii_lowercase();
        if skill.user_invocation_only
            && !annotated.contains(&key)
            && let Some(path) = skill.path.as_deref().filter(|p| !p.is_empty())
        {
            prompt_with_slashes
                .push_str(" [The user invoked this skill. Follow the instructions at: ");
            prompt_with_slashes.push_str(path);
            prompt_with_slashes.push(']');
            annotated.insert(key);
        }
        cursor = span.end;
    }
    prompt_with_slashes.push_str(&prompt[cursor..]);
    let prompt_with_slashes = prompt_with_slashes.trim_end().to_string();

    let leading_text = if prompt[..last_span.start].trim().is_empty() {
        None
    } else {
        Some(prompt_with_slashes)
    };
    let command_text = format!("/{}{}", last_skill.name, &prompt[last_span.end..])
        .trim_end()
        .to_string();

    Some(ClaudeSkillDispatch {
        leading_text,
        command_text,
    })
}

/// 将任意货币符号起头的合法 skill mention（如 `¥review` / `€tdd`）规范化为 Codex 识别的 `$name`。
pub fn normalize_codex_skill_mentions(text: &str) -> String {
    let spans = find_skill_mention_spans(text);
    if spans.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for span in spans {
        out.push_str(&text[cursor..span.start]);
        out.push('$');
        out.push_str(&span.name);
        cursor = span.end;
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, desc: &str, scope: &str) -> SkillOption {
        SkillOption {
            name: name.to_string(),
            display_name: None,
            description: desc.to_string(),
            short_description: None,
            path: Some(format!("/repo/.agents/skills/{name}/SKILL.md")),
            scope: scope.to_string(),
            enabled: true,
            user_invocable: true,
            user_invocation_only: false,
        }
    }

    #[test]
    fn compact_command_follows_cli_slash_rules() {
        assert_eq!(compact_command_instructions("/compact"), Some(""));
        assert_eq!(compact_command_instructions("/compact  "), Some(""));
        assert_eq!(
            compact_command_instructions("/compact keep the API notes\n"),
            Some("keep the API notes")
        );
        assert_eq!(
            compact_command_instructions("/compact\n保留结论"),
            Some("保留结论")
        );
        for text in [
            "/compactly",
            "/Compact",
            " /compact",
            "please /compact",
            "/comp",
            "",
        ] {
            assert!(!is_compact_command(text), "{text:?}");
        }
    }

    #[test]
    fn trigger_detects_slash_anywhere_and_ignores_paths_and_currency() {
        // 行首 `/`
        let t = detect_composer_trigger("/sk", 3, false).unwrap();
        assert_eq!(t.kind, ComposerTriggerKind::SlashCommand);
        assert_eq!(t.query, "sk");
        assert!(t.at_prompt_start());

        // 句中 `/` 同样触发（用于带出 skills）
        let s = "先看下代码再 /rev";
        let t = detect_composer_trigger(s, s.len(), false).unwrap();
        assert_eq!(t.kind, ComposerTriggerKind::SlashCommand);
        assert_eq!(t.query, "rev");
        assert!(!t.at_prompt_start());

        // 路径词不触发（即使光标在第一个斜杠后）
        assert_eq!(detect_composer_trigger("/src/main.rs", 4, false), None);
        assert_eq!(detect_composer_trigger("open /usr/bin", 9, false), None);

        // `$` 触发 skill，货币金额不触发
        let t = detect_composer_trigger("use $tdd", 8, true).unwrap();
        assert_eq!(t.kind, ComposerTriggerKind::Skill);
        assert_eq!(t.query, "tdd");
        assert_eq!(detect_composer_trigger("costs $5", 8, true), None);
        assert_eq!(detect_composer_trigger("budget $9.99", 12, true), None);
        assert_eq!(detect_composer_trigger("about $10k", 10, true), None);
        // 只认 `$`：别的货币符号不触发
        assert_eq!(
            detect_composer_trigger("price ¥abc", "price ¥abc".len(), true),
            None
        );
        assert_eq!(detect_composer_trigger("run $(pwd)", 7, true), None);
        // 技能前缀不是 `$` 的 agent 不触发
        assert_eq!(detect_composer_trigger("use $tdd", 8, false), None);

        // `$HOME` / `$PATH` 等全大写环境变量不触发 skill 菜单（§5.6）
        assert_eq!(detect_composer_trigger("echo $HOME", 10, true), None);
        assert_eq!(
            detect_composer_trigger("check $CARGO_TARGET_DIR", 23, true),
            None
        );
        assert_eq!(
            detect_composer_trigger("use $A", 6, true).map(|t| t.kind),
            Some(ComposerTriggerKind::Skill)
        );
    }

    #[test]
    fn dedupes_provider_commands_that_mirror_user_invocable_skills() {
        let cmds = vec![
            SlashCommandOption {
                name: "compact".into(),
                description: "Compact context".into(),
                ..Default::default()
            },
            SlashCommandOption {
                name: "code-review".into(),
                description: "Duplicate from Claude init".into(),
                ..Default::default()
            },
        ];
        let mut hidden = skill("internal", "Hidden skill", "project");
        hidden.user_invocable = false;
        let skills = vec![skill("code-review", "Review diff", "project"), hidden];

        let filtered_cmds = slash_commands_for_slash_menu(&cmds, &skills);
        assert_eq!(filtered_cmds.len(), 1);
        assert_eq!(filtered_cmds[0].name, "compact");

        let menu_skills = skills_for_slash_menu(&skills, true);
        assert_eq!(menu_skills.len(), 1);
        assert_eq!(menu_skills[0].name, "code-review");
        assert!(skills_for_slash_menu(&skills, false).is_empty());
    }

    #[test]
    fn slash_search_supports_skill_prefix_boundary_fuzzy_and_prompt_position() {
        let items = vec![
            SlashMenuItem::Builtin {
                command: BuiltinSlashCommand::Model,
                description: "Switch model".into(),
            },
            SlashMenuItem::ProviderCommand(SlashCommandOption {
                name: "compact".into(),
                description: "Compact context".into(),
                ..Default::default()
            }),
            SlashMenuItem::Skill(skill("mini-term-release", "Release workflow", "project")),
            SlashMenuItem::Skill(skill("code-review", "Review code changes", "user")),
        ];

        // 非行首：agent 命令与 Skill 照列（只补全），/model 保留
        let mid = slash_items_for_prompt_position(items.clone(), false);
        assert_eq!(mid.len(), 4);
        // 必须句首执行的宿主命令（/plan）句中藏掉
        let with_plan = vec![SlashMenuItem::Builtin {
            command: BuiltinSlashCommand::Plan,
            description: String::new(),
        }];
        assert!(slash_items_for_prompt_position(with_plan.clone(), false).is_empty());
        assert_eq!(slash_items_for_prompt_position(with_plan, true).len(), 1);

        // `/skill` 置顶全部 skills
        let res = search_slash_menu_items(items.clone(), "skill");
        assert_eq!(res.len(), 2);
        assert!(res.iter().all(|it| matches!(it, SlashMenuItem::Skill(_))));

        // `/skill:rel` 命中词边界 mini-term-release
        let res = search_slash_menu_items(items.clone(), "skill:rel");
        assert_eq!(res.len(), 1);
        match &res[0] {
            SlashMenuItem::Skill(s) => assert_eq!(s.name, "mini-term-release"),
            other => panic!("expected skill, got {other:?}"),
        }

        // `/sk` 把 skill 兜底带出
        let res = search_slash_menu_items(items.clone(), "sk");
        assert_eq!(res.len(), 2);

        // `/mtr` 模糊子序列命中 mini-term-release
        let res = search_slash_menu_items(items, "mtr");
        assert_eq!(res.len(), 1);
        match &res[0] {
            SlashMenuItem::Skill(s) => assert_eq!(s.name, "mini-term-release"),
            other => panic!("expected skill, got {other:?}"),
        }
    }

    #[test]
    fn 描述只做子串兜底且排在名字命中之后_美元菜单不比对描述() {
        let handoff = skill("handoff", "Prepare a handoff before compaction", "user");
        let coupon = skill("co-map", "Unrelated", "project");
        let items = vec![
            SlashMenuItem::Skill(handoff.clone()),
            SlashMenuItem::Skill(coupon.clone()),
        ];
        // `/comp`：co-map 只是名字子序列模糊命中，也要排在只靠描述命中的 handoff 前面（orca 第 3 档 < 第 4 档）
        let ranking = rank_slash_menu_items(items, "comp");
        let names: Vec<&str> = ranking
            .items
            .iter()
            .map(|it| match it {
                SlashMenuItem::Skill(s) => s.name.as_str(),
                other => panic!("expected skill, got {other:?}"),
            })
            .collect();
        assert_eq!(names, ["co-map", "handoff"]);
        assert_eq!(ranking.best, 0);

        // 命令同样：名字没命中才看描述
        let ranked = search_slash_menu_items(
            vec![
                SlashMenuItem::ProviderCommand(SlashCommandOption {
                    name: "summarize".into(),
                    description: "Compact the conversation".into(),
                    ..Default::default()
                }),
                SlashMenuItem::ProviderCommand(SlashCommandOption {
                    name: "compact".into(),
                    description: "Shrink context".into(),
                    ..Default::default()
                }),
            ],
            "compact",
        );
        let names: Vec<String> = ranked
            .iter()
            .map(|it| match it {
                SlashMenuItem::ProviderCommand(c) => c.name.clone(),
                other => panic!("expected command, got {other:?}"),
            })
            .collect();
        assert_eq!(names, ["compact", "summarize"]);

        // `$` 只比对名字；scope 两个菜单都不比对
        let skills = vec![handoff, coupon];
        assert!(search_skill_items(&skills, "compaction").is_empty());
        assert_eq!(search_skill_items(&skills, "hand").len(), 1);
        assert!(
            search_slash_menu_items(
                vec![SlashMenuItem::Skill(skill("x", "", "project"))],
                "project"
            )
            .is_empty()
        );
    }

    fn cmd(name: &str, builtin: bool, aliases: &[&str]) -> SlashCommandOption {
        SlashCommandOption {
            name: name.into(),
            description: format!("{name} command"),
            builtin,
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            argument_hint: String::new(),
        }
    }

    #[test]
    fn slash_ranking_keeps_commands_before_skills_and_marks_global_best() {
        let items = vec![
            SlashMenuItem::ProviderCommand(cmd("review-pr", false, &[])),
            SlashMenuItem::Skill(skill("review", "Review code", "project")),
            SlashMenuItem::Skill(skill("tdd", "Tests first", "user")),
            SlashMenuItem::ProviderCommand(cmd("compact", true, &[])),
        ];
        // 空查询：命令块在前、技能块在后，高亮第一项
        let r = rank_slash_menu_items(items.clone(), "");
        assert!(matches!(r.items[0], SlashMenuItem::ProviderCommand(_)));
        assert!(matches!(r.items[1], SlashMenuItem::ProviderCommand(_)));
        assert!(matches!(r.items[2], SlashMenuItem::Skill(_)));
        assert_eq!(r.best, 0);
        // `review`：技能精确命中分数更好，但仍排在命令块后面；高亮跳到它
        let r = rank_slash_menu_items(items, "review");
        assert_eq!(r.items.len(), 2);
        assert!(matches!(r.items[0], SlashMenuItem::ProviderCommand(_)));
        match &r.items[r.best] {
            SlashMenuItem::Skill(s) => assert_eq!(s.name, "review"),
            other => panic!("expected skill best, got {other:?}"),
        }
    }

    #[test]
    fn dismissal_key_ignores_the_query() {
        let a = detect_composer_trigger("/re", 3, false).unwrap();
        let b = detect_composer_trigger("/rev", 4, false).unwrap();
        assert_eq!(
            a.cache_key(),
            b.cache_key(),
            "在关掉的 token 里接着打字仍算同一个"
        );
        let c = detect_composer_trigger("x /rev", 6, false).unwrap();
        assert_ne!(a.cache_key(), c.cache_key());
    }

    #[test]
    fn cli_builtins_lead_the_empty_query_menu_and_client_model_wins() {
        // Claude `initialize.commands` 的实测顺序：技能型命令在前，CLI 自带命令在后
        let cmds = vec![
            cmd("caveman:caveman", false, &[]),
            cmd("tdd", false, &[]),
            cmd("simplify", true, &[]),
            cmd("compact", true, &[]),
            cmd("clear", true, &["reset", "new"]),
            cmd("model", true, &[]),
        ];
        let names: Vec<String> = slash_commands_for_slash_menu(&cmds, &[])
            .into_iter()
            .map(|c| c.name)
            .collect();
        // 自带命令按名字在前、`model` 让给客户端那一行，技能型命令保持 CLI 顺序在后
        assert_eq!(
            names,
            ["clear", "compact", "simplify", "caveman:caveman", "tdd"]
        );

        // agent 自带的 `/goal` 让给宿主那一行（进 Goal 模式）；同名的自定义命令照常列出
        let names = |cmds: Vec<SlashCommandOption>| -> Vec<String> {
            slash_commands_for_slash_menu(&cmds, &[])
                .into_iter()
                .map(|c| c.name)
                .collect()
        };
        assert!(names(vec![cmd("goal", true, &[])]).is_empty());
        assert_eq!(names(vec![cmd("goal", false, &[])]), ["goal"]);
        // `/side`、`/btw` 换成宿主的侧聊（orca 的行替掉 agent 自己的）
        assert!(names(vec![cmd("btw", true, &[]), cmd("side", false, &[])]).is_empty());
        assert!(
            BuiltinSlashCommand::Btw.completes_only()
                && !BuiltinSlashCommand::Fork.completes_only()
        );
    }

    #[test]
    fn slash_search_matches_command_aliases() {
        let items: Vec<SlashMenuItem> = [
            cmd("clear", true, &["reset", "new"]),
            cmd("usage", true, &["cost", "stats"]),
            cmd("newsletter", false, &[]),
        ]
        .into_iter()
        .map(SlashMenuItem::ProviderCommand)
        .collect();

        let first = |q: &str| match &search_slash_menu_items(items.clone(), q)[0] {
            SlashMenuItem::ProviderCommand(c) => c.name.clone(),
            other => panic!("expected command, got {other:?}"),
        };
        // `/new` 精确命中 clear 的别名，排在仅前缀命中的 newsletter 前面
        assert_eq!(first("new"), "clear");
        assert_eq!(first("/reset"), "clear");
        assert_eq!(first("cost"), "usage");
        // 主名精确命中压过别名
        assert_eq!(first("newsletter"), "newsletter");
    }

    #[test]
    fn claude_skill_dispatch_handles_leading_mid_and_user_only_multi_skills() {
        let mut deploy = skill("deploy", "Deploy service", "project");
        deploy.user_invocation_only = true;
        deploy.path = Some("/repo/.claude/skills/deploy/SKILL.md".into());
        let review = skill("code-review", "Review code", "user");
        let skills = vec![deploy, review];

        // 1. 开头单个 skill：不拆 leading_text，直接变成 `/code-review ...`
        let d1 = plan_claude_skill_dispatch("$code-review check auth.rs", &skills).unwrap();
        assert_eq!(d1.leading_text, None);
        assert_eq!(d1.command_text, "/code-review check auth.rs");

        // 2. 句中多 skill 且首个是 disable-model-invocation：前段附带路径提示，末尾 skill 独立成块
        let d2 =
            plan_claude_skill_dispatch("先用 $deploy 发布然后用 $code-review 复查一下", &skills)
                .unwrap();
        assert_eq!(
            d2.leading_text.as_deref(),
            Some(
                "先用 /deploy [The user invoked this skill. Follow the instructions at: /repo/.claude/skills/deploy/SKILL.md] 发布然后用 /code-review 复查一下"
            )
        );
        assert_eq!(d2.command_text, "/code-review 复查一下");

        // 3. 普通金额或未知 `$unknown` 不触发改写
        assert_eq!(
            plan_claude_skill_dispatch("预算 $500 帮我看下 $unknown", &skills),
            None
        );
    }

    #[test]
    fn codex_normalizes_non_dollar_currency_skill_mentions() {
        assert_eq!(
            normalize_codex_skill_mentions("请用 ¥code-review 检查 $5 预算"),
            "请用 $code-review 检查 $5 预算"
        );
    }
}
