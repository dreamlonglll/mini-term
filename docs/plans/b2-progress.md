# B2 进度（消息与正文渲染对齐 orca）

分支 `feat/gui-session-b2`，工作树 `D:\Git\mini-term-feat-gui-par`。14 项 UI 已全部落地，未做 E2E。

## 提交

| 提交 | 内容 |
|---|---|
| `707b6c2f` | 纯逻辑：回合耗时 orca 口径、消息时间分档、代码块语言友好名、复制 CRLF、限流倒计时、回复摘录 |
| `de6caba9` | 模型补回：`RateLimitRetry` 进状态（含原始消息）、`compacting`、`ReplyQuote.message_id`、`NoticeKind::{ContextCompacted, ContextCleared, SendFailed}`（未知值宽容反序列化）；Claude / Codex 驱动接限流与压缩；Codex 鉴权卡去重 |
| `bd0c1c2f` | `AgentSessionManager::discard_unsent_turn`：没发出去的回合撤回到输入框 |
| `6aae7845` | 文案 +27（2520 → 2547） |
| `5f672806` | UI：`message_rows.rs` 新文件 + `timeline.rs` 投影重写 + 回到此处确认框 |
| `c8d3f0b2` | 删 `mt-app-core::stream_md`（整段一行后无调用方） |

## 与 orca 的已知差异

- 代码块头：gpui-base `code_block_actions` 容器写死 `absolute().top_2().right_2()`（`gpui-base-0.10.0/src/text/node.rs:2715-2724`），做不出整宽 30px 头部；现为右上角浮条（语言名 + 换行 + 复制），代码块上内边距 34px 让位。
- 粗体字重写死 `FontWeight::BOLD`（node.rs:2910），链接下划线无 offset（node.rs:3436）；代码块换行是整视图样式，按消息生效。
- 状态条保留了悬停才显的「回合 diff」「回滚本回合文件」两个按钮（orca 没有，B3 / 既有功能不删）。
- 回到此处勾选框下的说明沿用 mini-term 真实口径（只恢复编辑工具改过的文件），不照抄 orca 的「连手动修改一起撤销」。
- 通用事件行没接运行中 / 失败徽标（目前只有 Info 级通知走这条骨架，没有对应数据源）。
- `ContextCleared` 只由 Claude 的 `clear` / `context_cleared` / `session_cleared` system 子类型产生，未经真机核实。
- 粘贴文本文件卡只在 composer 没把粘贴内联进消息时出现（正常长粘贴会被序列化进正文）。
- 回合进行中的 `RateLimited` 通知卡收起，由活动行说；回合结束后才作为历史出现。

## 验证（`c8d3f0b2`）

- `cargo test -p mt-app-core --lib agent_session`：112 passed
- `cargo test -p mt-service --lib agent_session`：45 passed；`--test agent_session_smoke`：17 passed / 1 ignored
- `cargo test -p mt-app --bin mini-term agent_session`：42 passed；全量 `--bin mini-term`：1347 passed / 4 ignored
- `cargo test -p mt-i18n`：全过
- `cargo clippy -p mt-app -p mt-app-core -p mt-service --all-targets`：与基线逐条一致，无新增
