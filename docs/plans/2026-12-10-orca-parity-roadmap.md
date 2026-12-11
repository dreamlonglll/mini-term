# GUI 会话对齐 orca：全量差距与实施路线（2026-12-10）

> **来由**：用户 12-10 要求「GUI 效果完全复刻 orca 的 GUI 操作，除了和终端联动」。
> **基线**：`feat/gui-session` @ `59a9f5da`。
> **对照源**：stablyai/orca @ `326470a4`（MIT，只读）。
> **前置**：[2026-12-09-native-chat-ui-plan.md](./2026-12-09-native-chat-ui-plan.md)（M0–M6 已在 `2adf1df8` 落地，本文接着它往下做）。

## 0. 范围

**口径（用户 12-10 定）**：只做「和 AI CLI 交互」的那部分界面操作，即看 agent 的输出、给 agent 输入、回应 agent 的审批与提问、控制 agent 的运行。账户、用量、登录、外部服务、外链之类的外置功能一律不做。

**做**：消息与正文渲染（含 Mermaid / KaTeX、图片与画廊）、工具行与运行摘要、diff、任务清单、子代理行内状态与全屏 sheet、后台任务名册（含停止）、审批卡、提问卡、输入框全套（补全、pill、发送语义、排队、草稿、粘贴、附件）、模型 / effort / 权限 / Fast 等会话选项、宿主斜杠命令、提示建议、侧聊 `/side`、Goal、Fork 与回到此处、时间线容器（贴底、分页、NEW 分隔线、消息导航 rail、会话内查找）、面板骨架、配色与外观设置、与 CLI 交互相关的通知（进程退出、上下文满、模型不可用、压缩失败等）。上下文环保持现状。

**不做**

- 终端联动：在终端中继续、终端 Chat 视图、Chat / 终端切换快捷键、Terminal 问题卡、Hand off、右键 Quick commands（复用终端快捷命令）。
- 外置功能（用户 12-10 拍板）：
  - 账户与登录：未登录提示条与登录动作（R5#6）、agy 登录与认证方式（R5#23）、URL 登录请求卡（R4#23）、Claude 托管账户登录。
  - CLI 维护：CLI 安装引导（R5#5）、CLI 需更新提示（R5#22）。
  - 用量：额度用尽卡与自动继续（R4#46 R4#47）、Codex 账户用量对话框（R4#49）、上下文环与详情浮卡的进一步对齐（R4#44 R4#45）。
  - 外部服务与外链：Opened PR 卡与 CI 结果行（R4#37 R3#50）、网页 / GitHub 链接悬停预览与 `#123` 自动链接（R3#38 R3#39）、HTML 代码块预览（R3#19）、MCP 状态托盘（R4#50）。
  - 其它：语音输入（R1#55）、会话中切换 agent（R1#47）、工作区信息脚注（R1#49）、顶栏 Split Right（R5#33）。
- orca 后端特有：Bots、Slack / Linear / Google 连接器、自动化、Workers、paired server、slack-mirror、telemetry、远程主机授权、Orca memory、导入计划卡、`::orca-visual` 可视化块、orca 自己的 `/resume`。
- 平台做不到：拼写检查（gpui 无系统拼写接口）。

B0 里两项是修现有的错，照修：额度错误误挂 SignIn 按钮、agy「更新 CLI」命令错误（查不到可靠命令就去掉该动作）。

**其余「待确认」项的默认口径**：跟 orca 默认行为走；IME 组字时的 Enter 与 Markdown 拆块问题先实机验证再修。

## 1. 审计报告

5 份逐项对照报告在 [orca-parity/](./orca-parity/)，下文用 `R<n>#<行>` 引用：

| 编号 | 区域 | 有差异 | 缺失 | 待确认 |
|---|---|---|---|---|
| R1 | [输入框核心](./orca-parity/1-composer-core.md) | 33 | 18 | 6 |
| R2 | [草稿、粘贴、附件、排队](./orca-parity/2-drafts-attachments-queue.md) | 24 | 4 | 8 |
| R3 | [消息与正文渲染](./orca-parity/3-messages-render.md) | 27 | 17 | 6 |
| R4 | [工具、交互卡、用量](./orca-parity/4-tools-prompts-usage.md) | 35 | 12 | 3 |
| R5 | [面板骨架、视口、会话状态](./orca-parity/5-pane-viewport-session.md) | 19 | 11 | 6 |
| | 合计 229 | 138 | 62 | 29 |

报告里的 mini-term 行号是 `ee07ff36` + 未提交改动时的位置，动手前以代码为准。

## 2. 批次

按「先修错、再定骨架、再逐区对齐、最后上大件」排。批次之间串行（都要改 `agent_session/mod.rs`，并行会互相打断编译）。

### B0 功能性缺陷（不是样式，是错的）

| 项 | 内容 |
|---|---|
| R4#5 | Codex / agy 拒绝时理由被丢：按 orca 先拒绝、再把理由作为下一条用户消息发送 |
| R4 驱动表 | Claude 子代理的 TextDelta / Thinking 没带 parent，混进主回复（`claude.rs` 子代理分支） |
| R2#1 R2#18 | 粘贴截图存在 `%TEMP%` 且 24h 清理，隔天草稿与历史气泡丢图：改存数据目录下的保留目录 |
| R2#2 | 文字 + 位图同在剪贴板时丢文字：两样都要 |
| R2#7 R1#50 | 排队编辑竞态：编辑中的那条不得被自动发出、按 id 定位而非下标、编辑时不清回复引用 |
| R5#1 | 自己发送后不滚到最新 |
| R5#22 | agy 的「更新 CLI」命令是 `agy --version` |
| R4#46 | 额度用尽错误挂了 SignIn 动作 |
| R1#10 | Effort 滑块按键挂在不可聚焦元素上，键盘用不了 |
| R4#24 | 回合中断时运行中工具记成 Denied，被拒审批也算「interrupted」：补 Interrupted 状态 |

### B1 面板骨架与视觉 token

R5#2 顶栏（24px 透明叠加条、只留右侧图标）、R5#9 dock 分级收缩（时间线最小 clamp(80px, 40%, 260px)）、R5#10 贴底 4px / 回到最新 48px、R5#12–#17 外观菜单 / 设置项 / 字号阶梯与间距缩放 / 配色 token、R5#18–#20 空态 / 加载 / 错误态、R5#24 聊天字号快捷键、R5#27 R1#37 打字转入输入框、R5#28 键盘滚动、R5#29 内容列内边距、R5#11 R5#25 R5#26 pane 右键菜单 / 复制会话 ID / Copy Context、R4#1 R1#39 交互卡顶替输入框。

### B2 消息与正文

R3#1–#18（流式尾段 Markdown、逐词淡入、每回合一个操作行、用户气泡 Markdown 与悬停 meta、回合状态条、活动行、Markdown 各元素、代码块头部）、R3#22 R3#26–#32 R3#35（推理块、时间戳、折叠、引用回复、右键、回到此处确认框）、R3#42–#44（发送状态行、通知行样式与类型；只做与 CLI 交互相关的通知类型）、R2#4 R2#5 R2#13 R2#23（已发附件卡、文本附件预览、发送失败表现）、R3#24 R3#25（压缩 / 清空分隔行）、R3#49 通用事件行。

### B3 工具、子代理行、交互卡

R4#2–#21（审批卡两档、按钮与焦点、带理由拒绝页脚、Esc / strip 语义、计划审批卡、提问卡全套、等待输入行与回执）、R4#24–#36（运行摘要、工具行、动词规则、exit 码、展开内容、diff 行与回合汇总）、R4#38–#41（任务清单与 dock、子代理行内汇总）、R4#48 中断后继续、R4#27 运行中看过的图片、R4 驱动表中提问 preview / isOther / 子代理元数据。

### B4 输入框

R1#1–#36、R1#38 R1#41 R1#43 R1#44 R1#48 R1#50 R1#51（发送 / 停止合一与 Ctrl 改形、控件行与收缩、模型弹层与 effort、Fast 等会话选项、权限四档与 Plan 独立、pill、补全菜单全套、提示条、隐藏字符、宿主斜杠命令、glow）、R2#3 R2#6 R2#8–#17 R2#20–#22 R2#24–#28（长粘贴 pill、Add to chat 浮钮、排队卡全套、拖拽遮罩与附件）、R1#52 Interrupt & send、R1#56 新会话首条消息、R1#57 IME。

### B5 大件一：分叉、图片、历史

Fork 全套（R2#19 R3#33 R3#34）、Markdown 图片 / 远程图片闸 / 画廊与批注（R3#20 R3#21 R3#23 R3#46 R2#24）、NEW 分隔线（R5#8）、历史分页与历史窗口（R5#21 R5#30）、Mermaid（R3#40，复用 `file_viewer/mermaid.rs`）、文件路径链接（R3#36 R3#37）。

### B6 大件二：导航、查找、子代理、后台任务

消息导航 rail（R5#3）、会话内逐字查找（R5#4）、子代理全屏 sheet（R4#42）、后台任务名册（R4#43）。

### B7 大件三：编辑器与扩展渲染

Goal（R5#7 R1#45）、输入框实时 Markdown 与行键（R1#40 R1#41）、提示建议（R1#42）、侧聊 `/side`（R1#46）、KaTeX（R3#41）、异步提问卡（R4#22）。

### B8 收尾

文案全部进 `crates/mt-i18n/locales/` 并重跑生成器；`AGENTS.md` 与 `docs/features*.md` 更新；测试计数。

### B0 E2E 顺带发现、归入后续批次的问题（12-10）

| 现象 | 归入 |
|---|---|
| 重启后模型 pill 显示原始 id（`claude-sonnet-5-5`），effort 不显示，发一条消息后才恢复 | B4 模型 pill |
| 排队消息不持久化，进程崩溃时排队里的消息（含拒绝理由）丢失 | B4 排队卡（R2#34） |
| 编辑排队消息时点这条的 × 会静默丢掉编辑内容 | B4 排队卡原地编辑（R2#7） |
| 零步骤回合的「耗时 · 费用」行跑到回复下方、没有折叠箭头，与有步骤的回合不一致 | B2 回合状态条（R3#9） |
| Codex 鉴权错误卡重复两张 | B2 通知行（R3#43） |
| 子代理回合在最终回复下面又出一张子代理卡，与展开的工具行内容重复 | B3 子代理行（R4#41） |
| 顶栏累计费用重启后从头算 | B1 顶栏改版后不再显示费用 |
| 面板矮于约 180px 且只有输入框时守不住时间线最小高度（输入框 92px 不收缩、会被截掉） | B4 输入框行数封顶档 |
| 面板高恰在 192px 时空态图标被顶出可视区、副标题被输入框盖住 | B4 收尾 |
| 重启后从底部第一次 PageUp 按估算行高跳过超过一屏 | B5 历史与虚拟化 |

### B3 E2E 顺带发现、归入后续批次的问题（12-10 晚）

| 现象 | 归入 |
|---|---|
| Codex 审批卡选项固定四项，没按请求的 `availableDecisions` 过滤（orca `codexApprovalOptions` 只列请求声明的决定） | B4 会话选项前补（需给 `ToolApproval` 加字段） |
| 回合状态条 / 摘要里的金额是会话累计费用而非单回合；orca 状态条不显示费用 | B2 回合状态条 |
| 重启后激活的是第一个 GUI 会话页签，不是退出前最后用的那个 | B5 历史 |
| 设置页暗色下「宽度」分段按钮文字挤在一起 | B8 收尾 |
| 回合改动汇总卡会列出 CLI 写到项目外的文件（Plan 模式的 `~/.claude/plans/*.md`） | B5 前核对 orca 口径 |

### 合并版 E2E 顺带发现、归入后续批次的问题（12-10，`babba2b2`）

已修：矮窗口审批卡页脚被裁（钉住部件被卡体裁掉也算放不下、继续升到 dock 整体滚动）、推理块「思考了 Xs」（Claude / Codex / agy 都记时长并随记录落盘）、推理块与工具输出等内滚框滚到边界再交给时间线、「回到此处」确认框排版、代码高亮配色（Base 层高亮表没随主题同步 + 亮色语义色对比度不足）、紧贴中文的路径链接、agy 审批卡标题友好名、未唤醒 Claude 会话的模型家族名、落点环圈进悬停操作行、行内代码跟「代码文字大小」走。没修的：

| 现象 | 归入 |
|---|---|
| 无语言代码块的复制 / 换行按钮按整条消息悬停显隐，不是悬停代码块本身：gpui-base `text/node.rs` 的代码块容器不挂 `group`、操作条是它的子元素，宿主拿不到「悬停代码块」这个状态 | gpui-base 开放代码块 group / hover 钩子后再接（记档，不强改） |
| 重启后未唤醒会话的 effort 仍不显示（模型名已按 orca 静态目录显示家族名 Fable / Opus / Sonnet / Haiku） | B4 模型 pill |
| 本次修复前落盘的推理块、Codex 历史回放与 Claude 子代理整块到达的思考没有时长，标题是「思考过程」 —— 与 orca 同口径（只在流式看到开头时记时长），不补 | 不处理 |

## 3. 每批的规矩

- 先读对应报告的行，动手前到代码里核实现状。
- 纯逻辑放 `mt-app-core` 并配单测；mt-app 不加 `tests/`；不跑 `cargo fmt`。
- 验证：`cargo test -p mt-app-core -p mt-service` 与 `cargo test -p mt-app agent_session`；dev 实例在跑时不要 `cargo build -p mt-app`（用 `cargo check` / `cargo test`）。
- 文案先进 `crates/mt-i18n/locales/*.ts`，再跑 `node crates/mt-i18n/tools/gen_from_ts.mjs`。
- 每批结束重启 dev 给用户试，用户认可后一批一提交。

## 4. 完成情况（12-11）

以 `feat/gui-session-b8`（= B7 + 合入的 B4 修复 / B5 / B6，再加本批 B8）为准；各批细节见 `b2-progress.md`、`b4-progress.md`～`b7-progress.md`，B0 / B1 / B3 没有单独的进度文档（结论在各批提交说明与记忆页里）。「GPUI 限制」= gpui / gpui-component / gpui-base 0.10 没有对应接口；「驱动无数据」= CLI 协议里没有或驱动层还没接；「工作量」= 可做、排期给了别的项。

### 逐批

| 批 | 已完成 | 部分完成 | 未做（原因） |
|---|---|---|---|
| B0 功能缺陷 | 十项全修：排队编辑按 id + 编辑租约、只有进时间线的发送才滚到底、`Interrupted` 状态（落盘 `failed`+`endedAs`）、Claude 子代理按 `parent_tool_use_id` 分流、Codex / agy 拒绝理由作下一条消息、额度错误不挂 SignIn、agy 升级命令、粘贴文件进数据目录 `agent-session-pastes`、文字 + 位图都要、Effort 滑块可聚焦 | — | — |
| B1 骨架与 token | 11 项：24px 透明顶栏、dock 分级收缩、贴底 4px / 回到最新 48px、外观菜单与设置页、字号阶梯与配色混比、空态 / 加载 / 错误态、聊天字号快捷键、打字转入、键盘滚动、pane 右键菜单 / 复制会话 ID / 复制上下文、交互卡顶替输入框；自写 `ChatScrollerState` 取代 `MessageScroller` | 对比度用 5 一格的步进器（orca 是 1 步长滑块）；dock 收缩逐帧升档，有 1–5 帧过渡（orca 同帧完成） | — |
| B2 消息与正文 | 14 项：流式尾段 Markdown、每回合一个操作行、用户气泡 Markdown 与悬停 meta、回合状态条、活动行、推理块与时长、时间戳、折叠、引用回复、回到此处确认框、发送状态 / 失败行、通知行类型、压缩 / 清空分隔行、限流重试活动行 | 代码块头只能做右上浮条（gpui-base `code_block_actions` 定位写死，GPUI 限制）；通用事件行没有运行中 / 失败徽标（驱动无数据）；`ContextCleared` 未经真机核实 | — |
| B3 工具与交互卡 | 审批卡两档与理由页脚、计划审批卡、提问卡全套、等待输入行与回执、运行摘要与动词规则、工具行与 exit 码、diff 行与回合汇总（`chatShowTurnDiffs`）、任务清单与 dock、子代理行内汇总、中断后继续、看过的图片、Claude `TaskCreate` / `TaskUpdate` 任务清单 | 提问卡标题 / 页脚钉住（orca 整卡滚，有意偏离） | 提问附件 R4#20、卡片高度动画、命令语法高亮（工作量） |
| B4 输入框 | 发送 / 停止合一与 Ctrl 改形、Interrupt & send、控件行分级收缩、模型弹层与 effort 滑块、权限四档与 Plan 独立、补全菜单全套、宿主斜杠命令、提示条、隐藏字符、回复条、排队卡全套（原地编辑、拖动重排、跨重启保留）、行内 pill、长粘贴只给路径、附件筛选、拖放遮罩、IME、新会话首条消息、Codex `availableDecisions`；E2E 修复 11 项（含悬停即崩、Claude 跳过权限参数） | R1#32 / R2#26 ↑↓ 按逻辑行判（视觉行不公开，GPUI 限制）；R1#36 挡发原因只有缺图；R1#43 宿主命令只做 model / effort / plan / default（B5 / B7 又补了 fork / goal / side / btw）；R2#6 Add to chat 只在右键菜单（正文没有选区事件，GPUI 限制）；R2#9 / R2#11 / R2#16 / R2#28 排队卡与图片 chip 细节（R2#21 已在 B9 补上） | R1#11 Fast / serviceTier（驱动无数据）；R1#26 `@` 工作区索引、R2#17 粘贴等待态 / HEIC、R2#24 图片标注（工作量）；R1#44 选项写入回执与回滚、R2#12 / R2#13 单条排队失败重试（服务层无接口）。R1#18 图片 chip、R1#24 技能目录刷新 / 失败重试已在 B9 补上 |
| B5 分叉 / 图片 / 历史 | Fork 全套（原生 + portable、checkpoint 复制、Forked from 分隔线、`/fork`）、历史分页加载条、PageUp 分帧、NEW 分隔线、重启还原激活页签、文件路径链接（行列号、目录、推理正文、Markdown 相对链接）、正文图片与网络图片闸卡、图片查看器画廊 / 复制 / 下载、Mermaid | R3#37 链接操作菜单、R3#22 缺图标签、R3#20 流式中图片（三项在 B6b 补，见下） | R5#30 历史窗口与回到实时（B6b 补）；R3#23 第二阶段批注（工作量，约 orca 4000 行）；R3#46 助手回复里的图片块（驱动无数据）；回到底部后裁剪历史（工作量） |
| B6 导航 / 查找 / 子代理 / 后台任务 | 消息导航 rail（含全史大纲）、会话内逐字查找（键位跟随「在当前终端中查找」）、子代理全屏 sheet（Claude `stop_task`）、后台任务名册 | 查找只搜已载入且显示出来的行（整段历史查找在 B6b）；非 Markdown 行整行着色；sheet 不自动跟随（B6b 已修）；名册是简化卡，只有 Claude 能单独停（Codex / agy 驱动无数据） | — |
| B7 编辑器与扩展渲染 | Markdown 行键、Goal 与 Goal 模式（Codex 宿主管 / Claude、agy 走自带 `/goal`）、Codex 异步提问卡、`/side` `/btw` 侧聊、提示建议（Claude / Codex）、数学公式（`latex-rust`） | 侧聊是普通分屏格，没有 orca 的侧聊放置记忆；数学不认 `\(…\)` / `\[…\]`（工作量） | R1#40 输入框实时 Markdown（GPUI 限制：`AutoGrow` 输入框没有区间样式接口，方案写在 `b7-progress.md`） |
| B8 收尾 | i18n 收口（`Turn #{seq} Diff`、重启收尾提示、服务层写死中文的时间线提示，+16 条 → 2703）；AGENTS.md「GUI AI 会话」一节与 crate 表；`docs/features*.md` 独立小节与 README 一行；设置页「宽度」「运行中按 Enter」分段按钮修挤；测试计数 59 目标 / 4901 例 | i18n 仍有未挪的文案（见下） | — |
| B9 遗留补齐（12-11，`feat/gui-session-b9`） | R1#24 技能加载状态（每次打开 `/` `$` 重扫、加载中 / 失败 + Retry / 「Checking for new skills…」、三种空文案）；R2#21 排队卡行数上限与放不下时自动折叠（顺带改正：不封顶时不截 6 行、只有提问卡封 3 行、矮面板门槛随字号、新条目滚到可见、状态复位）；R1#18 / R2#33 输入框「Image #N」chip（各入口插入、删图同步删 chip 并重排、`[Image #k]` 序列化与各处去标记、退回输入框还原成 chip）。隐藏桌面 E2E 两路通过（chip 22 项、技能与排队 11 项），顺带修了 E2E 发现的两条旧缺陷：点缩略图 × 同时弹看图浮层、连接失败后挂着「正在发送」，复测通过，见 `b9-e2e-fixes.md` | chip 按图片路径认图（附件没有 id）；删图 / 重新附加时整体替换输入框内容，撤销历史被清空；输入法组字时附图不插 chip；排队卡原地编辑仍是纯文本框（显示 `[Image #k]` 原文）；排队卡自动折叠沿用 B1 逐帧升档；列表焦点是整块的；编辑中允许折起列表（B4 原为编辑时常开）。各项细节见 `b9-skills-loading.md`、`b9-queue-collapse.md`、`b9-image-chip.md` | 「Skills can't be listed in SSH chats」（SSH 远程项目不能开 GUI 会话，不适用） |

### E2E 记档表的去向

- B0 E2E 十行：模型 pill / effort、排队持久化、编辑时 × 丢内容、矮面板与空态（B4）；零步骤回合状态条、Codex 鉴权卡重复（B2）；子代理重复卡（B3）；顶栏费用（B1 顶栏改版后不显示）；PageUp 跳屏（B5）—— 均已修。
- B3 E2E 五行：`availableDecisions`（B4）、状态条金额（B2 之后状态条不显示费用）、重启激活页签（B5）、宽度按钮（B8）已修；回合汇总卡列项目外文件核对后与 orca 一致，不改。
- 合并版 E2E：无语言代码块的按钮按整条消息悬停（gpui-base 代码块不挂 group，GPUI 限制，记档）；旧数据推理块无时长（与 orca 同口径，不处理）。

### 进行中 / 遗留到以后

- **B6b（`feat/gui-session-b6b`）已于 12-11 合入（`40063c6a`）**，随 v1.14.22-pre 发布：R5#30 只读历史窗口与回到实时 + 整段历史查找、R3#37 链接动作菜单、R3#22 / R3#20 缺图与流式图片、R1#9 旧模型折叠、R1#51 输入卡闪一次、R1#48 / R2#25 草稿未保存图标与重试、rail 点刻度落点与 sheet 贴底跟随。细节以 `b6b-progress.md` 为准。
- **B7 合入后补的一项**：提示建议只给正显示着的会话生成（`bf6882e6`，照 orca `suggestionReaders`）。
- **i18n 剩余**（落盘数据或协议文本，挪进字典要么改 core 依赖、要么让旧库里的文字跟着语言变，留给以后）：`mt-app-core` 归约器落盘的 `{agent} 进程异常退出 (exit=N)` / `进程意外终止`、`N goal checks`、`Request for X cancelled` / `Plan review cancelled` / `Question cancelled`、`Rate limited · Retry …`（活动行实际走 `rate_limit_retry`，此句只是兜底）、默认标题 `{agent} 会话`；`mt-service` 的审批回执 `Allowed / Denied / Cancelled turn at …`（`timeline.rs` 靠前缀嗅探 Denied，改文案要连判定一起改）、Codex / Claude / agy 审批请求的原始 `title`（`请求执行命令` 等，卡片标题由 `approval_title` 另算，只在通知等处可见）、`transport.rs` 的「无法启动 {program}」。
- **大件**：图片标注（R3#23 二阶段）、助手图片块（R3#46）、输入框实时 Markdown（R1#40，等上游给 `AutoGrow` 开 `InputHighlighter`）、Codex / agy 的单独停止子代理与后台任务、Fast / serviceTier 选项、技能目录按需刷新。
- **记档不修**：弹层没有碰撞检测 / 翻转、按钮不可聚焦（模型 pill / 排队把手的键盘操作）、代码块悬停组——都等 GPUI 侧接口。
