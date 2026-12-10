# 原生聊天界面（对标 orca native chat）实施计划

> **文档状态**：已拍板，执行中（拍板记录见 §10）
> **日期**：2026-12-09
> **基线**：分支 `feat/gui-session` @ `76c3b0da`
> **对标实现**：[stablyai/orca](https://github.com/stablyai/orca) @ `326470a4`（MIT），只读源码对照。下文 `NC/` = `src/renderer/src/components/native-chat/`，`SH/` = `src/shared/native-chat/`，均相对 orca 仓库根。
> **前置文档**：[2026-12-09-gui-session-tab-design.md](./2026-12-09-gui-session-tab-design.md)（结构化 GUI 会话设计；挂载点已被实现改为终端区 `SplitNode::Leaf`）

---

## 0. 一句话

把本分支已有的结构化 GUI 会话（Claude / Codex / Antigravity）的界面，按 orca 原生聊天的信息架构、视觉规范和交互细节重做一遍，并顺手修掉会影响界面质量的服务层问题。界面尽量直接用 gpui-component 0.10 自带的聊天组件，少手写。

## 1. 范围

### 1.1 做

- orca 原生聊天的**布局与视觉**：居中内容列、配色推导公式、字号阶梯、用户气泡、无气泡的助手正文、回合状态条。
- **时间线**：工具行与运行摘要、diff 卡与回合汇总、任务清单、子代理行内状态、通知条、贴底与回到最新、历史分页、会话内查找、消息导航。
- **交互卡**：审批卡（含带理由拒绝、计划审批）、提问卡（分步、数字键、自由输入）。
- **输入框**：行内引用 pill、补全菜单分组与状态、发送 / 停止合一、排队卡、按会话保存草稿、附件缩略图、拖拽遮罩、控件行布局。
- 支撑上述界面的**驱动数据补齐**与**服务层修复**。

### 1.2 不做（已拍板）

- 「在终端中继续」（结构化会话 → 终端）。
- 新增全局快捷键（含 Chat / 终端切换键）。面板内部的按键交互（Enter 发送、Esc、审批卡数字键、Ctrl+F 查找）属于 orca 界面本身，保留。
- 结构化会话进程的空闲回收。

### 1.3 不做（orca 产品特有，与 mini-term 无关）

Bots、连接器（Slack / Linear / Google）、自动化、远程主机授权、Workers、配对服务器、Goal 芯片、语音输入、pane 顶栏的 Hand off / Split Right（mini-term 用自己的页签与分屏）、模型菜单里的「切换 agent」。

---

## 2. 现状差距总览

| 区域 | orca | mini-term 现状 | 差距 |
|---|---|---|---|
| 布局 | 46rem 居中列，配色由前景 / 背景按比例混合推导，正文 13px / 行高 20px | 固定 `CONTENT_MAX_W` 780，`SurfaceTone` 手调色（`agent_session/icons.rs`） | 中 |
| 时间线容器 | 虚拟化 + 估高 + 锚定 + 贴底跟随 + 回到最新 | `gpui::list` + `measure_all`；行数变化整表重测，行数不变只测末行 | 大 |
| 消息 | 用户气泡可折叠、悬停 meta；助手正文无气泡，每条回复下有操作行 | 用户气泡无折叠；操作集中在回合尾 | 中 |
| 工具 | 类别图标 + 动词三态 + exit / 耗时 + 输出展开；连续调用合成一句摘要，默认折叠 | 7 类分类 + 状态徽标；WorkLog「N steps」，运行中默认展开 | 中 |
| diff | 文件卡（增 / 改 / 删 / 改名、复制、高亮）+ 回合汇总卡 | `+N/−M` 内联预览；回合 diff 弹层 | 中 |
| 交互卡 | 默认项获焦 + ↵、带理由拒绝、提交锁定、计划审批卡；提问分步 + 数字键 + 自动跳题 | 五个按钮平铺；提问全部平铺 | 中 |
| 通知 | 约 50 种类型，三档，带一键动作，过时变灰 | 4 档配色，只有认证失效带动作 | 中 |
| 输入框 | 行内 pill、分组菜单、发送 / 停止合一、排队卡可编辑重排、草稿持久化 | 纯文本 + 附件条；Stop 独立；排队只能删；无草稿 | 大 |
| 驱动数据 | — | 缺 exit 码 / 耗时、Claude TodoWrite→Plan、子代理归属、限流 / 重试事件、上下文窗口、diff 类型与旧路径 | 中 |

---

## 3. 技术底座：直接用组件库

gpui-component / gpui-base **0.10.0**（`Cargo.lock` 已锁定）自带一套聊天组件，mini-term 目前都没有用上。逐项对应：

| orca 能力 | 组件 | 说明 |
|---|---|---|
| 虚拟列表、贴底跟随、回到最新按钮、按区间重测 | `gpui_component::message_scroller::{MessageScroller, MessageScrollerState}` | 有 `splice` / `append` / `prepend` / `remeasure_items(range)` / `scroll_to_item` / `is_following_tail` / `jump_button`，替换现有 `gpui::list` |
| 用户 / 助手消息布局 | `message::{Message, MessageGroup}`、`bubble::{Bubble, BubbleVariant}` | 用户气泡用 `Bubble`，助手正文用 `BubbleVariant` 的无底变体或直接 `Message` |
| 输入框行内 pill | gpui-base `TextareaState` 的 `InlineToken`（`input/base/inline_tokens.rs`）+ `Textarea::token / on_token_click / on_token_hover` | 原子行内单元，退格整体删除，撤销重做带 token，可自定义渲染。**不需要自写富文本编辑器** |
| 附件缩略图 | `attachment::{Attachment, AttachmentStatus, AttachmentMedia}` | 自带待处理 / 上传中 / 失败 / 完成状态、进度、移除、重试 |
| 提问表单 | `questionnaire`（行为在 gpui-base：答案、校验、导航、焦点、快捷键；皮肤在 gpui-component） | 选项、自由输入、多题导航现成；按 orca 视觉换皮肤 |
| diff 展示 | `diff`（只读、虚拟化的 patch 展示） | 用于 diff 卡与回合汇总 |
| 「思考中」动效 | `shimmer::ShimmerText` | 活动行文案 |

**要求**：M0 先做一个小原型，确认这几个组件在亮 / 暗主题、透明背景（终端区单层背景）下的表现，以及 `MessageScroller` 与流式尾行高度变化配合是否稳定，再大面积使用。

---

## 4. 视觉规范（设计 token）

### 4.1 配色：沿用 orca 的混色公式，源色取 mini-term 主题

orca 所有聊天颜色都由「源前景 fg」与「源背景 bg」按比例混合得到（orca `src/renderer/src/assets/main.css` 约 1112 行起）。mini-term 直接拿当前主题的前景 / 背景作源色，就能与终端主题一致：

| token | 亮色 | 暗色 |
|---|---|---|
| canvas（fg 混进 bg 的比例） | 0% | 5% |
| 正文 / 强调文字（fg 占比） | 88% / 98% | 同 |
| 用户气泡底 / 边 | 4% / 7% | 7% / 6% |
| 代码块底 / 边 | 2% / 7% | 3.5% / 7% |
| 行内代码底 / 边 | 4% / 9% | 6% / 8% |
| 链接 | 主题蓝混 70% | 同 |
| 查找高亮 / 当前项 | 黄 50% / 橙 60% | 同 |

落地：新建 `agent_session/theme.rs`，`ChatTokens::from_theme(fg, bg, is_dark)` 一次算好，替换 `icons.rs` 里的 `SurfaceTone`。终端区透明背景下 canvas 不透明度保底（orca 是 ≥80%）。

### 4.2 尺寸与字体

| 项 | 值 |
|---|---|
| 内容列最大宽 | 46rem（736px）；外观设置可选 Wide 960px / Full |
| 列内间距 | 行间 16px；同一回合连续 agent 行收成 8px；列上 40px、下 32px 留白 |
| 正文 | 13px，行高 20px（可调 12–28）；UI 字号 14px；xs 12px；2xs 11px；代码 12px |
| Markdown 标题 | h1 / h2 / h3 = 1.29 / 1.14 / 1.07em，加粗 600；表格 0.93em，单元格最小宽 72px |
| 圆角 | 基准 10px；气泡 rounded-xl、代码块 rounded-lg、按钮 rounded-md（具体 px 以原型对照为准） |
| 输入卡 | rounded-xl、恒定边框（fg 11% / 暗色 9%）、内边距 6px、聚焦不变色 |

### 4.3 外观设置

聊天面板右上角 ⚙ 菜单与全局设置页同时提供：字号 +/−/重置（显示 px）、宽度 Comfortable / Wide / Full。持久化为 `config.db` 新设置键（遵守前向兼容规则：新增键即可，以后下线要进 `RETIRED_KEYS`）。

---

## 5. 功能规格

每项标注：**复杂度** S / M / L；**依赖** 指需要先补的驱动数据（§6）。

### 5.1 布局与时间线容器

| 功能 | orca 行为 | 实现 | 复杂度 |
|---|---|---|---|
| 面板骨架 | 顶栏 → 时间线（`flex-1`）→ 底部 dock（任务清单 / 交互卡 / 排队卡 / 输入框），dock 可收缩 | 重排 `AgentSessionView::render`；dock 区按内容自适应、必要时自滚 | M |
| 时间线容器 | 虚拟化、贴底跟随（用户上滚才脱离，离底 4px 内恢复）、离底 >48px 出现 32px 圆形「回到最新」 | 换 `MessageScroller`；行投影改为按 key 求最小变化区间，只 `splice` / `remeasure_items` 该区间 | M |
| 空态 / 加载 | 居中图标 + 标题 + 提示；加载 spinner 延迟 250ms 淡入 | 已有空态，补延迟加载态 | S |
| 历史分页 | 首屏 300 行、每页 200 行，距顶 600px 预取，200ms 后才显示「加载更早消息」，失败可重试 | `prepend` 后用 `logical_scroll_top` 校正偏移；`agent_sessions.db` 按回合分页读 | M |
| NEW 分隔线 | 离开期间到达的第一行前插「NEW」细线；回来时滚到它；一输入就消失 | 视图记录离开时的回合 / 条目位置 | M |

### 5.2 消息

| 功能 | orca 行为 | 实现 | 复杂度 |
|---|---|---|---|
| 用户气泡 | 右对齐、最大宽 80%、内边距 14/10、带边框；超过 8 行或 600 字折叠到 176px，底部渐隐，「显示全文 / 收起」 | `Bubble`；折叠只看文本，首帧可定高 | S |
| 用户行悬停 meta | 悬停 / 聚焦时气泡下淡入「复制 / 回复 / 时间」，占行间空隙不占高度 | `group_hover`；列表会裁越界内容，行底预留 20px | S |
| 助手正文 | 无气泡整宽散文；每条回复下 20px 操作行：复制（✓ 1.5s）、回复、时间；最新一条常显，旧的悬停显示 | 从回合尾 `TurnFooter` 拆出到每条 `AssistantText` 下 | M |
| 回合状态条 | 「Working for 12s」→「Worked for 1m 3s」/「Interrupted after」/「Failed after」，数字等宽；回合结束后把工作过程折叠，点 › 展开（答案 = 最后一段正文） | 回合级折叠状态；计时每秒刷新只重绘该行 | M |
| 活动行 | 「Thinking / Working… / Compacting context… / Rate limited · retrying / Waiting for …」 | `ShimmerText`；文案来自运行状态与通知 | S |
| 推理块 | 🧠「Thought for Xs」，可折叠 | 已有 Thinking 行，改样式与文案 | S |
| Markdown | 标题阶梯、表格、行内代码带边框底色、GFM 任务列表、单个 `~` 不当删除线 | 调 `TextViewStyle`（`session_markdown_style`）；核对表格支持 | S |
| 代码块 | 30px 头部：语言名 + 换行开关 + 复制；无语言时按钮悬停才在右上出现 | 在现有 `CodeCopyFeedback` 基础上补头部与换行开关 | S |
| 文件路径链接 | 自动识别路径，文件存在才加下划线；点击在 mini-term 文件预览中打开 | 复用 `workbench_area::open_file`；存在性检查后台批量做并缓存 | M |
| 流式淡入 | 新词 300ms 颜色淡入，新块淡入 | 只对流式尾段做透明度动画，冻结块不动 | M |
| 引用回复 | 点「回复」→ 输入框出现引用 chip；发出后用户气泡顶部显示一行紧凑引用 | `ComposerSubmission` 加 `reply_to`；渲染进气泡头 | M |
| 选中文字引用 | 选区稳定 500ms 后弹「Add to chat」，在输入框追加 `> 行` 引用 | 依赖 `TextView` 选区读取 API（待核实，不支持则降级为右键菜单项） | M |
| 右键菜单 | Add to chat、复制链接 / 路径、复制代码、复制消息、回复、在聊天中查找、回到此处 | 复用 `crate::menu` | S |
| 回到此处（Rewind） | 「Rewind to here?」：丢弃本条及之后，原文回填输入框；可选「同时回滚工作区文件」 | 由现有按回合 git 回滚改为按用户消息：截断时间线 + 驱动侧 fork / 回退 + 原文回填；文件回滚依赖 §7 P0-6 | M |

### 5.3 工具、diff、任务、子代理

| 功能 | orca 行为 | 实现 | 复杂度 | 依赖 |
|---|---|---|---|---|
| 单个工具行 | 14px 类别图标（读 / 搜 / 列目录 / 命令 / 编辑 / 网页 / MCP / 子代理 / 计划 / 其他）；动词三态 Reading→Read→Tried to read；目标可点开；MCP 显示 `server / tool`；右侧 `exit N`（非 0 红）、耗时、chevron（展开转 90°）；展开：完整命令（高亮）、输出（最高 256px 可滚，>4000 字截断 + 「显示完整输出」） | `ToolCategory` 补 `ListFiles` / `Web` / `Todo`，WebFetch 不再归 Search；动词按 `ToolStatus` 取 | M | D1 |
| 运行摘要 | 连续调用合成一句：「Read 3 files, searched 2 times, and ran a command」（按类别首次出现顺序）；运行中进行时 + pulse + 末尾灰字显示最新调用；结束 ✓ +「· 1 failed, 2 interrupted」；**默认折叠**，展开为带左竖线的缩进列表 | 摘要句做成 `mt-app-core` 纯函数（中英文案各一套，进 i18n）；pulse 用 `with_animation` | M | — |
| 编辑 diff 卡 | 新增 / 修改 / 删除图标与文案；改名显示旧名删除线 → 新名；`+N −M`；「Diff truncated」；悬停「复制 diff」；展开高亮 diff | gpui-component `diff` | M | D2 |
| 回合 diff 汇总 | 回合尾一张卡「N changed files +A −R」，必要时「Partial diff」；每文件一行，可展开；>20 个「Show N more」 | Codex 用原生 `turn/diff/updated`，其余由编辑类工具 diff 聚合（不再用前后快照求差，避免并行改动混入） | M | D2 |
| 任务清单 | 行内「Tasks 3/5」只列相对上一版的变化（Added / Started / Completed），点「Full task list」展开；五种状态图标，进行中加粗、完成加删除线；输入框上方可折叠 dock（最高 160px） | reducer 保留上一版 Plan 求差 | M | D3 |
| 子代理行内状态 | Bot 图标 + 名称；运行中 spinner，失败红 ✕；多个时汇总「3 subagents · 2 working +1 failed · 12s · 34k tokens」；展开逐个看当前动作 / 结果 | 先把 Task 行的描述与结果展示好，汇总行依赖子代理归属 | M | D4 |

### 5.4 交互卡

| 功能 | orca 行为 | 实现 | 复杂度 | 依赖 |
|---|---|---|---|---|
| 审批卡 | Allow / Allow for this session / Deny；首项实心主按钮、默认获焦、带 ↵ 提示；底部「Or tell X what to do instead…」，输入后只剩「Deny and send」，Esc 清空；在卡上打字自动进入该输入框；X 取消回合；提交中全部禁用、被选项转圈；长命令先 3 行 + Details；显示 Reason / Needs access to；答完在时间线留一行记录 | 重写 `interaction.rs`；`key_context` + action；`Deny{reason}` 已有 | M | D5 |
| 计划审批卡 | ExitPlanMode：Approve plan / Keep planning；批准后恢复原权限模式；理由框按钮为「Send and keep planning」 | Claude 驱动把 ExitPlanMode 的 `can_use_tool` 单独映射成计划审批 | M | — |
| 多个待处理 | 一次只显示第一个，答完换下一个；可折叠成输入框上方一条 strip | 现有「+N more」改为 strip | S | — |
| 与草稿冲突 | 卡片顶替正在输入的草稿时不抢焦点、打字不跳进理由框；按键自动重复不触发按钮；理由发送失败退回输入框草稿 | 记录「卡出现时输入框是否有焦点 / 内容」 | S | — |
| 提问卡 | 头部：问号图标、问题、「1 of 3」、‹ ›、已答 ✓、X；选项瓦片：数字徽标（选中变 ✓）、绿色 Recommended、描述、可选预览代码块；单选选中 200ms 后自动下一题，多选手动确认；「Type your answer」自由输入；Back / Skip→Next / Submit ↵；整卡可折叠 | 基于 `questionnaire`（行为现成）换 orca 皮肤；自动跳题 200ms | M | — |
| 提问卡键盘 | 1–9 选项；↑↓ 在选项与输入框间循环；←→ 换题；已选单选行按 Enter 确认；忽略自动重复与输入法组字 | `questionnaire` 快捷键模式 + 补齐差异 | S | — |

### 5.5 通知条与状态

| 功能 | orca 行为 | 实现 | 复杂度 | 依赖 |
|---|---|---|---|---|
| 通知分类 | warning / error / notice 三档，带边框卡片，Details 内为 provider 原文；类型如未登录、进程退出、限流重试（「Retry 2 of 10. Last error…」）、额度用尽、上下文满、模型不可用、会话未恢复、压缩失败 | `NoticeLevel` 扩展为 `NoticeKind` + 可选 `NoticeAction` | M | D6 |
| 一键动作 | Sign in / Retry / Update CLI / Continue（续上被中断的回合）；之后有成功回合时旧错误变灰、去掉按钮 | 动作分派到 manager；变灰由「之后是否有 Completed 回合」推导 | S | — |
| 停止 | 按 Stop 立即显示 Stopping 并锁定；Esc 依次：关菜单 → 取消回复 → 打断；停止过程中发的消息进队列 | `AgentRunStatus` 加 `Stopping` 中间态 | S | — |
| 上下文环 | 输入框右侧 16px 圆环，占用 ≥90% 变红；悬停 150ms 打开详情（used / window、进度条、分项） | canvas 画弧 | S | D7 |

### 5.6 输入框

布局（自上而下）：排队卡 → 补全菜单（浮层，宽度同输入卡，最高 18rem）→ 提示条 → 输入卡 `[回复条][图片行][编辑区][控件行]`。控件行左：附件、权限模式、Plan 芯片；右：模型 · effort、上下文环、发送 / 停止圆钮（32px）。

| 功能 | orca 行为 | 实现 | 复杂度 |
|---|---|---|---|
| 编辑区 | 1 行起增高，8 行后滚动；占位文案随状态变（默认「Ask anything, @ to mention files, / for commands」） | `auto_grow(1, 8)`；占位按状态切换 | S |
| 行内 pill | `@文件`、技能、长粘贴文本、图片引用都是不可编辑的原子徽标，选中时描边，退格整体删除 | `InlineToken`；发送时把 token 序列化回驱动需要的文本 / mention / 附件 | M |
| 补全菜单 | 分组标题（Commands / Skills / Recent / Files，2xs 大写半粗）；`@` 结合最近打开排序、取前 20、支持目录（`/` 结尾 + 文件夹图标）、文件名在前路径在后；「Loading files…」/ 加载失败 / 「No matching files」；技能行显示来源；句首 `/` 执行命令，句中只补全；`$` 排除 `$HOME` 等环境变量 | 在 `composer_menu` 基础上加分组、状态、目录项、最近使用（存设置） | M |
| 菜单键盘 | ↑↓ 循环；Enter / Tab 选中；Esc 关闭且同一触发位置不再弹出；文件加载中 Enter 被吞不发送；鼠标真正移动才改高亮 | 补「加载中吞 Enter」与「鼠标真移动」判断 | S |
| 发送语义 | Enter 发送；Shift+Enter 换行；运行中 Enter = 排队、Ctrl+Enter = 插话（可配置互换）；Ctrl+Shift+Enter 把队首插话发出 | 现在 Enter / Ctrl+Enter 都是普通发送，拆开语义 | M |
| 发送 / 停止合一 | 运行中且输入框为空时圆钮变 Stop（方块图标），有内容时仍是发送；双击防误触 | 合并现有独立红色 Stop 按钮 | S |
| ↑ 取回 | 输入为空、光标在首行时 ↑ 回溯已发消息、↓ 往回；一改动即退出；连续重复算一条 | 从时间线用户消息推导，不另存 | S |
| 排队卡 | 输入卡上方折叠卡「N queued」；每行 Edit / Delete / Steer（Send now）；拖动手柄或在手柄上 ↑↓ 重排；行内编辑复用输入框（Save / Cancel）；发送失败「Couldn't send」+ Retry；暂停时 Clear all / Resume | manager 增加 `edit_queued` / `reorder_queued` / `send_queued_now`；回合失败后队列暂停 | L |
| 草稿 | 按会话保存，防抖 250ms 落盘；文本、pill、图片一起存；图片丢失提示重新附加；发送途中新输入的内容保留 | `AppStore` 内 `HashMap<AgentSessionId, ComposerDraft>`，落 `agent_sessions.db` 新表 | M |
| 粘贴 | 富文本只取纯文本；≥32KB 文本变「Pasted text」pill（可点开预览）；图片先出占位再保存；复制的文件转附件；超限提示 | 已有文件 / 位图 / 图片路径处理；补长文本 → 临时文件 + pill | M |
| 附件 | 56px 方形缩略图，× 在右上角，多图左下角 `#n` 编号；上传中半透明 + 进度，失败红框 + Retry；点击放大查看 | `Attachment` 组件；放大用 Dialog | M |
| 拖拽 | 拖入时整个面板显示虚线遮罩「拖放以附加到此会话」 | 已有拖拽接收，补遮罩 | S |
| 控件行 | 左右分列；空间不够时先隐藏文字只留图标，再按优先级收进「…」 | 按宽度分档渲染 | M |
| 模型 · effort | 一个 pill「模型 · effort」，点开 popover：可搜索模型列表、分档 effort 滑块（←→ / Home / End、拖拽）；未生效前先显示新值；不可用给原因；必要时标「applies to next message」 | 合并现有两个下拉为一个 popover；滑块自绘 | M |
| 权限模式 | 图标按钮 + 下拉：Ask for approval / Accept edits / Approve for me / Full access（警告色），每项一句描述；plan 中显示「Plan」；tooltip「X 对下一条消息生效，当前是 Y」 | 现有 `show_mode_menu` 补图标、描述、警告色 | S |

---

## 6. 驱动数据补齐

界面依赖的数据，驱动层要先补（`crates/mt-service/src/agent_session/{claude,codex,agy}.rs`，模型在 `mt-app-core::agent_session::model`）：

| 编号 | 缺口 | 用于 |
|---|---|---|
| D1 | 工具 exit 码与耗时（现 `duration_ms: None`）；WebFetch 等网页类工具独立分类；列目录类工具独立分类 | 工具行 |
| D2 | `InlineFileDiff` 增加变更类型（新增 / 修改 / 删除 / 改名）与旧路径 | diff 卡、回合汇总 |
| D3 | Claude `TodoWrite` 转成 `PlanUpdated`（Codex / agy 已发） | 任务清单 |
| D4 | Claude 子代理归属：解析 `parent_tool_use_id`（已传 `--forward-subagent-text`） | 子代理行内状态 |
| D5 | 审批的 `decision_reason` / 被拦路径；ExitPlanMode 单独识别 | 审批卡、计划审批卡 |
| D6 | 限流 / 重试事件（Claude `rate_limit_event`、重试提示；Codex `account/rateLimits/updated` 与错误文本）；核查 Claude 非 `result` 分支是否有被丢弃的信息 | 通知条、活动行 |
| D7 | 上下文窗口大小与已用量（各协议字段名待核实） | 上下文环 |

---

## 7. 服务层修复（影响界面质量）

| 编号 | 问题 | 方案 |
|---|---|---|
| P0-1 | `AgentSessionContentChanged` 不带会话 id，任一会话流式输出时**所有**会话视图（含隐藏）30Hz 复制完整状态并重算全部行（`agent_session/mod.rs:156-169`、`:254`） | 保持 `StoreEvent` 无载荷约定：`SessionSlot` 加 `revision`，视图比对后无变化即跳过；隐藏视图只标脏，激活时刷新（orca 隐藏视图直接不保留，`RETAINED_HIDDEN_CHAT_VIEWS = 0`） |
| P0-2 | 每个离散事件在 tokio 线程同步把整段会话**所有回合**重写进 SQLite（`manager.rs:1312`、`store.rs:168`） | reducer 返回脏条目；表结构加条目级 `agent_items`（平滑补表迁移）；专用写线程按会话 300ms 合并；回合结束 / 审批 / 进程退出立即落盘 |
| P0-3 | 首条消息要等握手（Codex 冷启动约 3.5s）与 checkpoint 扫描后才显示气泡（`manager.rs:502-533`） | 乐观回合提到最前，状态「连接中」；握手与 checkpoint 并发；失败把回合标失败、保留原文可重发 |
| P0-4 | 重启后进行中回合、运行中工具原样恢复 | 加载时进行中→已中断、运行中 / 待审批工具→失败，插一条「上次中断 · 继续」通知（对应 §5.5 Continue 动作） |
| P0-5 | Codex 每条 delta 单独加锁归约（`codex.rs:1044`） | pump 中 `try_recv` 取尽积压，同条目合并后再归约 |
| P0-6 | checkpoint 回滚改写用户暂存区（未设 `update_index(false)`）、>16MB 文件回滚被覆盖成 HEAD、会删掉前后快照间所有新增文件、`refs/miniterm/checkpoints/*` 永不清理（`mt-project/src/git/checkpoint.rs`） | `update_index(false)`；跳过的大文件记录并在回滚时排除；删除范围收窄到本回合编辑类工具触及的路径；同目录有其他活跃会话时拒绝；引用改指 commit，每会话上限 30，关闭 / 删除会话时清理，启动时扫孤儿（参考 orca `src/main/native-chat/checkpoints/`）。**§5.2「回到此处」的文件回滚依赖本项** |

---

## 8. 里程碑

每个里程碑可独立合入，均需通过 `cargo test --workspace` 与 `node --test tests/layers.test.cjs`。工期为单人粗估。

| 里程碑 | 内容 | 验收 | 粗估 |
|---|---|---|---|
| **M0 地基** | §3 组件原型；P0-1 / P0-2 / P0-3 / P0-5；时间线换 `MessageScroller` + 最小区间 splice | 5 个会话、1 个流式输出时其余视图刷新计数为 0；500 回合会话单次工具事件的写盘量与回合数无关；首条消息气泡 100ms 内出现；中间工具卡状态变化不再被裁剪 | 1.5 周 |
| **M1 视觉与消息** | §4 设计 token 与外观设置；§5.1 骨架 / 空态；§5.2 用户气泡、助手正文与操作行、回合状态条与折叠、活动行、推理块、Markdown 与代码块 | 与本机 Orca 打开同一类会话并排截图，布局、字号、配色、间距一致（亮 / 暗各一套） | 1.5 周 |
| **M2 工具与 diff** | D1–D4；§5.3 全部 | Claude / Codex / agy 各跑一个「读 + 搜 + 改 + 跑命令 + 子代理」的回合，工具摘要句、diff 卡、回合汇总、任务清单展示正确 | 1.5 周 |
| **M3 交互卡与通知** | D5 / D6；§5.4、§5.5；P0-4 | 审批卡 / 计划审批卡 / 提问卡纯键盘可完成；带理由拒绝送达 agent；限流、进程退出、认证失效、上次中断各有对应通知与动作 | 1.5 周 |
| **M4 输入框** | D7；§5.6 全部 | pill 增删 / 撤销正确并能正确发送；排队卡编辑 / 重排 / 立即发送；切换会话与重启后草稿恢复；32KB 粘贴转附件 | 2.5 周 |
| **M5 第二档** | §5.1 历史分页、NEW 分隔线；§5.2 引用回复、选中文字引用、右键菜单、回到此处、流式淡入、文件路径链接；P0-6；会话内查找（面板内 Ctrl+F）与消息导航 rail | 回到此处能截断对话、回填原文，并在勾选时安全回滚文件（暂存区不变、大文件与用户新建文件不受影响） | 2 周 |
| **M6 收尾** | 文案全部进 `crates/mt-i18n/locales/agentSession.ts` 并重跑 `gen_from_ts.mjs`；`AGENTS.md`（持久化表补 `agent_sessions.db`、crate 职责补 GUI 会话）；`docs/features*.md` | `tests/consistency.rs` 通过；文档与代码一致 | 0.5 周 |

合计约 11 周。M1–M4 之间依赖不强，可按人力并行（M1 与 M2 / M3 共用 §4 token，需先合入 M0 + §4）。

---

## 9. 测试策略

- **纯逻辑（mt-app-core 单测）**：工具摘要句（中英文、各类别组合、失败 / 中断计数）；行投影最小变化区间；任务清单版本求差；用户消息折叠判定；发送语义（Enter / Ctrl+Enter × 运行态 × 配置）；↑ 取回历史推导；InlineToken 序列化 / 反序列化。
- **服务层**：扩展 `crates/mt-service/tests/agent_session_smoke.rs`：持久化写线程的合并与 flush 顺序、乐观回合失败回滚、重启收尾、排队编辑 / 重排；三家假进程补 D1–D7 的协议字段。
- **GPUI 视图单测**：刷新计数、审批卡 / 提问卡键盘、发送 / 停止合一按钮状态、`MessageScroller` 跟随状态。遵守「mt-app 不加 `tests/` 目录」。
- **视觉对照**：本机 Orca 与 mini-term 并排截图（亮 / 暗），作为 M1–M4 的验收依据。
- **实机**：Claude / Codex / agy 三家；dev 实例隔离数据目录（`MT_APP_DATA_DIR`）。

---

## 10. 已拍板决策

1. **配色源**：按 orca 公式、以 **mini-term 当前主题**的前景 / 背景为源色（与终端主题一致）。
2. **运行中按 Enter 的默认语义**：Enter 排队、Ctrl+Enter 插话（与 orca 默认一致；两种语义可配置互换）。
3. **外观设置入口**：聊天面板 ⚙ 菜单与全局设置页同时提供。
4. **终端 Chat 视图**：不做（不纳入本计划）。

---

## 11. 后续候选（不在本计划内）

- 终端会话的 Chat 视图：终端 pane 原地切成聊天呈现，读 CLI 会话记录、写入走 PTY（复用 `mt_relay::mirror` 的解析、绑定、提问作答与写穿链路）。对标 orca `NC/session/terminal/`。
- 「在 GUI 会话中继续」（终端 → 结构化）与单写者守卫。
- Mermaid / KaTeX 渲染、网页与 GitHub 链接预览、HTML 代码块预览。
- 子代理全屏 sheet、后台工作 dock、限流卡与额度恢复后自动继续、从某条回复 Fork / 侧聊。
- 移动端呈现结构化会话。
