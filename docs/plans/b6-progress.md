# B6 进度（消息导航 rail、会话内查找、子代理 sheet、后台任务名册对齐 orca）

分支 `feat/gui-session-b6`（自 `a47415d4`），工作树 `D:\Git\mini-term-feat-gui-par`。按批次纪律没有起 GUI，没有做 E2E，
也没有跑 claude / codex / agy CLI。范围只含与 AI CLI 交互相关的部分。URL 登录卡、用量 / 配额卡、Opened PR 卡、MCP 托盘、
CLI 安装引导和终端联动都不在本批。

## 已完成

### 1. 消息导航 rail（R5#3）

- 纯逻辑放在 `mt-app-core::agent_session::transcript_nav`，带 14 个单测：
  - 刻度容量 `rail_tick_capacity`：取列表区高的 70%，钳在 3..=20；
  - 刻度挑选 `select_rail_ticks`：保留当前项和悬停项；
  - 键位 `rail_key_step`：↑ / ↓ / Home / End；
  - 预览截断（200 字，空白合并），助手回复只取正文；
  - 列表筛选：大小写折叠，命中处标记；
  - 当前项判定 `active_rail_item`：贴底时取最后一条；
  - 面板高度：最多占 60%。
- 视图在 `crates\mt-app\src\agent_session\rail.rs`：
  - 每条用户消息对应一道横刻度，悬停出 288px 预览卡，关闭延时 100ms；
  - 消息多于刻度容量时，悬停 200ms 打开长会话列表面板（300px 宽，行高 28，带筛选框），离开后 150ms 关闭；
  - 键盘操作：刻度栏获焦后 ↑ / ↓ / Home / End 移动并预览，Enter / Space 跳转，Alt+↓ 打开列表；列表内 ↑ / ↓ 选择、
    Enter 跳转，Esc 先清筛选词再关列表，焦点回到刻度栏；
  - 点击刻度后，落点在滚动结束前保持为当前项。
- 全史大纲：服务层新增 `AgentSessionStore::user_message_outline` 和 `AgentSessionManager::rail_outline`，
  列出尚未载入页的用户消息，每条附本回合最后一段主线回复的预览。跳到未载入的消息时，按页顺序加载直到它出现，
  加载出错就放弃这次跳转。

### 2. 会话内查找（R5#4）

- 键位：跟随全局「终端内查找」动作（`crate::TerminalSearch`，默认 Ctrl/Cmd+F，用户改过的键也认）。由聊天根节点
  `on_action` 接住。
  - ⚠ 修掉一个真 bug：gpui 先分发键位动作、后分发 `on_key_down`。原先在 key_down 里判断 Ctrl+F，结果在实际应用里
    这个按键被 Workspace 的终端查找吞掉了，聊天的查找条打不开。
- 计数按出现次数，不按行。大小写和引号做 Unicode 折叠，算法照搬 orca 的 `locale-lowercase-index`，带偏移映射。
- Markdown 正文按渲染后的文字区间高亮：查找打开期间，正文改用自管的 `TextViewState`，再调
  `set_range_highlights` / `reveal_range`。工作日志、系统通知这类非 Markdown 行整行着色。
- 按键：Enter / Shift+Enter 上下跳，首尾相接。Esc 关闭，焦点还给打开前的地方。查询词保留到下次打开。
- 跳到命中时，会自动展开折叠的工作日志条目、用户长消息和通知详情。

### 3. 子代理全屏 sheet（R4#42）

- 打开方式：子代理行上的 ↗ 按钮（提示「Open 名称」，点击不会连带展开或收起这一行），或名册里的子代理行。
- 版面（`crates\mt-app\src\agent_session\subagent_sheet.rs`）：
  - 从窗格底部滑上来，动画 220ms；
  - 高度是窗格的 80%，不低于 320；窗格本身不到 400 时铺满；
  - 顶部圆角 14，背后是 35% 黑色遮罩；
  - 点遮罩、点 ✕ 或按 Esc 关闭。切换器开着时，Esc 先收切换器。关闭后焦点还给打开前的地方。
- 头部：
  - 状态徽标（运行中转圈，失败显示红 ✕）；
  - 名称：会话里不止一个子代理时，点名称出切换器，列出全部子代理及状态；
  - 角色标签；
  - 副行「状态 · 耗时 · 模型 · tokens」；
  - Stop：只在子代理还在跑、且已知 `task_id` 时出现，点后显示「Stopping…」；
  - ✕；
  - 主 agent 有挂起的交互时，多一条「主 agent 在等你处理」横幅，带「回到对话」按钮。
- 正文：
  - Prompt：取 Task 调用 input 里的 `prompt`，超过 3 行时折叠，可以展开或收起；
  - 子代理自己的时间线：取 `parent_tool_use_id` 等于 Task id 的条目，去掉归属后当作一条主线回合，走同一套行渲染；
    去掉回合状态条、活动行、diff 汇总和回复操作行。行 key 用独立的 seq 偏移，展开状态不会和主时间线串；
  - 结尾（`mt-app-core::subagent_ending`）：完成时显示 Result；如果回答和子代理自己最后一段正文开头一致，就不重复。
    失败时显示 Failed 和错误。被停时写「子代理已被停止」。还在跑且一步都没有时写「暂无步骤」。
- sheet 盖着聊天时，Ctrl+F 不开查找，因为查找搜的是主时间线。
- 服务层：`ClaudeProcess::stop_task`，即 `control_request { subtype: "stop_task", task_id }`，与 orca 一致；
  `AgentSessionManager::stop_task`，下发失败时落一条警告。子代理的 `task_id` 从任务帧获取，记进
  `SubagentMeta.task_id`。该字段缺省不写，旧版本读到时会忽略，前向兼容。

### 4. 后台任务名册（R4#43）

- 模型（`mt-app-core::agent_session::background_tasks`）：
  - `BackgroundTask` 和 `AgentThreadState::background_tasks`，只存在内存里、不落盘，schema 不变；
  - 归并事件 `DriverEvent::BackgroundTaskUpdated`：按 `task_id` 合并，已结束的任务不会被迟到的「运行中」改回去；
  - 新回合开始时清掉已结束的任务，进程退出时把还在跑的记为「已停止」。
- Claude 解析：`task_started` 的 `task_type` 不是子代理类时进名册。分类照 orca 的
  `classifyClaudeBackgroundTaskKind`：`local_bash` / `shell` 是命令，`monitor` 是监视器，`local_workflow` 是工作流。
  之后的 `task_progress` / `task_notification` / `task_updated` 只带 `task_id`，凭记下的表认领。
- 名册卡（`crates\mt-app\src\agent_session\roster.rs`）放在输入框上方，与任务清单卡同一种样式：
  - 头部计数：子代理和命令分开数；只有命令时说「后台命令」。状态只报最要紧的一种，顺序是失败、等你、运行中；
  - 展开后分「子代理 / 后台任务」两组，每行是徽标、名称、种类或角色、状态、耗时、Stop；
  - 子代理行点开它的 sheet；能停的不止一个时，底部有「全部停止」；
  - 名册里的子代理只列还在跑的（运行中或等待批准）。已结束的子代理在时间线上看。

## 部分完成

- **查找只搜可见行**：折叠回合里的工作过程不搜；没有 orca 的整史宿主搜索，也没有「Chat search incomplete」提示。
  能搜到的范围是已载入页里显示出来的行。
- **非 Markdown 行整行着色**：工作日志、通知只做整行底色，不做文字区间高亮。
- **rail 跳转落点**：未载入消息靠按页顺序加载，落点直接用 `scroll_to_item`，没有 orca 的折叠落点细节。
  点贴底附近的刻度时，当前项可能回落到按滚动位置算出的那一条。预览卡高度是估算值。
- **sheet 正文不自动跟随**：打开还在跑的子代理时会滚到底，之后有新内容不会自动跟随。sheet 里的编辑 diff 行不在主时间线的
  diff 缓存里，只显示行头。
- **名册**：没有 orca worker dock 的悬停弹出、命令输出预览对话框、「Clear」和远端 / 其它会话行。只有 Claude 能单独停，
  Codex / agy 没有对应协议。

## 未做及原因

- **R5#30 历史窗口与「回到实时」**：需要服务层按 seq 取任意历史切片，还要给时间线加窗口模式（离开实时尾部时冻结、
  回到实时时重排）。与本批四项同等规模，留给下一批。服务层可以复用 `user_message_outline` 已有的按 seq 查询写法。

## 有意偏离 orca

- 查找的键位跟随用户在 mini-term 里配置的「终端内查找」键，而不是写死 Ctrl/Cmd+F。这样不与终端或全局键位冲突。
- 子代理 sheet 的切换器是头部下方的简单列表，不分组，也不带 orca 的 handoff / history 记录。
- 名册是一张简化卡，不是 orca 的 worker dock（多卡片栈、悬停面板、键盘焦点环）。
- 后台任务不落盘。重启后 CLI 进程已经不在，留着也没有意义。

## GPUI 限制

- gpui 先分发键位动作、后分发 `on_key_down`。凡是和全局键位同键的会话内快捷键，都必须在聊天根节点用 `on_action` 接，
  不能只在 key_down 里判断。
- 对显隐不能用 hover 切换（`group_hover(|s| s.hidden())` 会导致 prepaint panic）。rail 和名册的悬停都改用状态加条件渲染，
  或用透明度。
- Input / Textarea 的动作（MoveUp / MoveDown / Enter / Escape）会先于冒泡阶段的 key_down 被消费。rail 列表和查找条
  都用 `capture_action` 接。

## 提交

| 提交 | 内容 |
|------|------|
| `28134043` | 消息导航 rail（横刻度、预览卡、长会话列表、键盘、全史大纲） |
| `77ffe1f4` | 会话内逐字查找（按次计数、文字区间高亮、键位不再被终端查找吞掉） |
| `82199f29` | 后台任务名册与子代理停止的模型与服务层 |
| `15660379` | 子代理全屏 sheet 与后台任务名册 UI |
| 本文档提交 | B6 进度与交接 |

## 验证数字（本批收尾）

- `cargo test -p mt-app-core`：602 通过（B5 收尾时 581）。
- `cargo test -p mt-service`：lib 215 通过；`agent_session_smoke` 18 通过、1 忽略；`headless_service_smoke` 2 通过；
  `agent_session_real_e2e` 5 忽略。
- `cargo test -p mt-i18n`：全部通过；每语言 2653 条（本批 +39）。
- `cargo test -p mt-app`：1362 通过、1 失败、4 忽略。失败的是已知偶发用例
  `file_tree::tests::端到端_冲突弹窗点击跳过_保留两者_覆盖三种按钮全流程`，单独重跑通过，按偶发计。合计 1363 例通过，
  本批新增 3 个视图测试和 1 个名册单测。
- `cargo clippy -p mt-app --all-targets`：103 条 warning，与基线持平。
- `cargo build -p mt-app`：通过。唯一一条 warning 是 `timeline::project_rows` 只在测试中使用，基线就有。

## 给 E2E 的验收清单

1. 有几十条用户消息的长会话：右侧出现横刻度；悬停出预览卡；消息超过刻度容量时悬停出列表，可筛选、可用键盘选、按 Enter 跳；
   跳到尚未载入的早期消息时，会逐页加载并落在该消息上。
2. 焦点在输入框时按 Ctrl+F 打开聊天的查找条，而不是终端查找。在聊天外的终端里按 Ctrl+F 仍然是终端查找。
   命中的文字有区间高亮；Enter / Shift+Enter 跳转；Esc 关闭后焦点回到输入框。
3. 让 Claude 派两个以上的子代理（含一个 `run_in_background`）：
   - 子代理行有 ↗；
   - 点 ↗ 后 sheet 从底部滑上，内容是 Prompt、子代理自己的工具 / 正文，以及结束后的 Result；
   - 名称下拉可以切换子代理；
   - 运行中点 Stop，子代理随后显示「已停止」；
   - 点遮罩或按 Esc 关闭；sheet 开着时 Ctrl+F 不会打开查找。
4. 让 Claude 用 `run_in_background` 跑一个长命令（如 `sleep 60`）：
   - 输入框上方出现「1 个后台命令 · 1 个运行中」；
   - 展开后能看到命令说明和耗时，点 Stop 后状态变为已停止；
   - 下一回合开始时，已结束的行消失。
5. 主 agent 弹出审批时打开 sheet：头部出现「主 agent 在等你处理」，点「回到对话」关闭 sheet，回到审批卡。
