# B2 交接进度（消息与正文渲染对齐 orca）

分支 `feat/gui-session-b2`（自 `cb6eee7f`），工作树 `D:\Git\mini-term-feat-gui-par`，未提交。
本轮大部分时间花在调研（R3 / R2 差距表、orca 源码、gpui-base TextView 能力边界），落地的只有纯逻辑层。

## 已完成

| 项 | R3 / R2 | 文件 | 说明 |
|---|---|---|---|
| 回合耗时格式改 orca 口径 | R3#7–#10（状态条 / 活动行数字） | `crates/mt-app-core/src/agent_session/presentation.rs` `format_turn_elapsed` | orca `formatNativeChatDuration`：`12s` / `1m 0s` / `1m 3s` / `1h 2m 0s`（秒位常在，计时跳动不抖宽）。测试 `turn_elapsed_formats_seconds_minutes_hours` 已同步 |
| 消息时间戳分档 | R3#27 | 新文件 `crates/mt-app-core/src/agent_session/message_format.rs` `classify_message_time` / `format_message_time_full` / `month_short_en` | 今天 `HH:MM`、昨天、今年 `Mar 3, HH:MM`、往年带年份；悬停全时间 `YYYY-MM-DD HH:MM:SS`（orca `native-chat-message-time.ts`）。**UI 未接** |
| 代码块语言友好名 | R3#16 | 同上 `code_fence_language_label` | orca `code-fence-language-label.ts` + `rich-markdown-code-block-languages.ts` 三张表逐条照搬；无标签返回 `None`（该类代码块不画头部、按钮悬停出现）。**UI 未接** |
| 复制换行 | R3#16 | 同上 `clipboard_line_endings` | Windows 上 ≤256KB 转 CRLF，已是 CRLF 不重复（orca `clipboard-line-endings.ts`）。**UI 未接** |
| 限流倒计时 | R3#10 | 同上 `retry_status_parts` + `model.rs` 新增 `RateLimitRetry` | 剩余秒向上取整、归零后只剩 retrying、`(attempt,max)`、`server_busy`。**驱动 / reducer / UI 未接**（见「回退」） |
| 回复摘录 | R3#29 | 同上 `reply_excerpt` / `reply_quote_first_line` | 500 字上限（orca `EXCERPT_MAX`）、气泡引用条只取首行。**UI 未接** |

新增单测（mt-app-core `message_format::tests`）：`消息时间按今天昨天今年往年分档`、`代码块语言名按orca归一`、`复制在windows上按crlf且大文本原样`、`限流倒计时向上取整且归零后只剩重试中`、`回复摘录最多500字且引用条只取首行`。

## 做到一半又回退的

- `DriverEvent::RateLimited` 加 `retry_at_ms` / `server_busy`、新增 `DriverEvent::Compacting`、`AgentThreadState.rate_limit_retry / compacting`：要同改 `mt-service` 的 claude.rs:524 / codex.rs:1300,1328、`store.rs:1145` 字面量、reducer 与 mt-app 测试 mod.rs:6618，时间不够，整项回退（`RateLimitRetry` 结构体保留，供纯逻辑用）。
- `ReplyQuote.message_id`（回复跳转落点环用）：5 处结构体字面量（mt-app mod.rs:340/1046/7029/7519、queue.rs:261）来不及改，回退。
- `NoticeKind::{ContextCompacted, ContextCleared, SendFailed}`：渲染未写，回退，免得留死变体。

## 没做（14 项里的 UI 部分全部未动）

1 流式 Markdown + 300ms 逐词淡入、2 操作行、3 用户消息、4 状态条 / 活动行、5 Markdown 样式、6 推理、7 时间戳接 UI、8 通知、9 分隔行、10 发送状态、11 右键菜单 / 回退确认、12 已发送附件、13 通用事件行、14 Markdown 拆分核验。

## 调研结论（下一步直接用）

- **流式正文（#1 #2 #47）**：把 `TimelineRow::MarkdownBlock` + `StreamingTail` 合成「每条 AssistantText 一行」，key 去掉长度（如 `md-{seq}-{id}`），用 `gpui_base::TextView::markdown(稳定 id, 全文)` + `.motion(TextViewMotion::default().with_stream_fade(300ms).with_stream_fade_stagger(10ms).with_stream_fade_easing(EaseOut))`；删掉 `timeline.rs` StreamingTail 分支那段按 `content.len()/24` 重启的透明度动画。`TextViewState::set_text` 把追加当 `push_str`（只淡入新词），替换类更新整体直出——所以 linkify 只在 `finished` 后做。拆成一行也顺带修好跨块引用链接定义 / 松散列表被切断（#47）。受影响测试：mt-app `mod.rs` 5918（行数 4）、6031–6058，timeline.rs 3774–3798、3904–3934。
- **Markdown 样式（#11–#18）**：改用 `gpui_base::TextViewStyle`（compat 版没有 link 色）：`with_link(tokens.link)`、`with_selection(tokens.selection_bg)`、`with_inline_code_style`（1px `inline_code_border`、圆角、1px/5px 内边距、≈0.857em）、`with_paragraph_gap(rems(0.625))`=10px、`with_table_cell` min_w 72px、`with_table` 0.93em。代码高亮走全局 `TextViewDefaults`，与现状一致。`interaction.rs:1282/2913` 仍用 compat 版 `session_markdown_style`，保持签名。
- **GPUI 限制（报告时写明接口）**：粗体字重写死 `FontWeight::BOLD`（gpui-base `text/node.rs` `mark_highlight` ≈2909），做不到 600；链接下划线无 offset（node.rs `link_underline` ≈3436）；`code_block_actions` 容器固定 `absolute().top_2().right_2().bg(code_background).rounded(md)`（node.rs 2715–2724），做不出整宽 30px 头部，若要做需 `markdown_block_parser` 拦 `mdast::Node::Code` + `markdown_block_renderer` 自绘头部与内嵌 TextView（会影响跨块选区与流式淡入，需评估）；代码块换行是整视图 `code_block.white_space`，按消息生效不是按块。
- **操作行（#3 #4 #35）**：orca `NativeChatAgentControls`：每回合一条，挂在最后一段正文下，运行中不显示；行 20px、左移 5px、gap 4px，按钮 24px 圆角 md、14px 图标、faint 色、悬停 accent 底；顺序 复制（✓1.5s）/ 回复 / 「Scroll this message to top」（滚的是这条消息到视口顶，`scroll_to_item(行号)`）/ 时间戳。旧回复的操作行 `absolute top-full h-4`、hover 才显 —— GPUI 里 group_hover 只认后代，需把操作行并进正文行渲染（绝对定位条自身再加 hover 保持可见）。
- **状态条（#7–#9）**：orca `NativeChatWorkingStatus`：min-h 24px、gap 4px、text-sm faint、tabular-nums、悬停 strong、14px `›` 在文字**后**、展开转 90°；无步数、无费用。B0 E2E 的「零步骤回合耗时行位置不一致」：统一在用户气泡后立刻出状态条（现在零步骤回合在回合尾补发，`timeline.rs` `project_rows_with_options` 第 4 步）。
- **活动行（#10）**：orca 文案 `Thinking` / `Working…` / `Stopping…` / `Waiting for {agent}…` / `Sending to {agent}…` / `Compacting context…` / `Rate limited · retrying in {duration} ({attempt}/{max})`（及 Server busy 变体），16px spinner，原始重试消息作悬停提示。Claude `api_retry` 有 `retry_delay_ms`，驱动侧算 `retry_at_ms` 即可。
- **Codex 鉴权卡重复（#43 B0 E2E）**：嫌疑在 `reducer.rs` `AuthExpired`（≈1136 推一张 AuthRequired 卡）与随后 `TurnCompleted{error.auth_required}`（≈1073 再推一张）——同回合已有 AuthRequired 通知时 TurnCompleted 应跳过。未改、未验证。
- **压缩分隔行（#24）**：claude.rs:493 把 `compact_boundary` / `compacting` 都当 Generic Info 通知；应拆成「压缩中」状态 + 「Context compacted」分隔行（orca `NativeChatCompactionRow`：两段 28px 渐隐短线 + 12px 图标 + xs faint 文字）。

## 当前验证

- `cargo test -p mt-app-core --lib agent_session`：108 passed / 0 failed。
- `cargo build -p mt-app`：通过（Finished dev）。
- `cargo test -p mt-app agent_session`：36 passed / 0 failed。
- 未跑：全量 `cargo test -p mt-app`、mt-service、mt-i18n、clippy（本轮没动 i18n 与 mt-service）。

## 下一步建议

按「流式单行 + gpui_base 样式」→「操作行并入正文行」→「状态条前移 + 活动行文案」→「鉴权卡去重」的顺序做，每步跑 `cargo test -p mt-app agent_session`；新文案进 `crates/mt-i18n/locales/*.ts` 后跑 `node crates/mt-i18n/tools/gen_from_ts.mjs` 并更新 `consistency.rs` 计数。
