# B7 进度（Goal、Markdown 行键、提示建议、侧聊、数学公式、异步提问卡对齐 orca）

分支 `feat/gui-session-b7`（自 `024cc235`），工作树 `D:\Git\mini-term-feat-gui-b7`。按批次纪律未起 GUI、未做 E2E、
未跑 claude / codex / agy CLI、未碰家目录配置（Claude 的 `prompt_suggestion` / `set_prompt_suggestions_paused`
口径取自 Agent SDK 文档与本机 CLI 二进制里的协议说明字符串，没有运行它）。

排序按「和 AI CLI 交互的功能性 > 视觉」：Goal → 异步提问卡 → 侧聊 → 提示建议 → 数学公式；Markdown 行键开批时先做完。
实时 Markdown（R1#40）评估后判定为 GPUI 限制，只写方案。

## 已完成

### 1. Markdown 行键（R1#41）

- 纯逻辑 `mt-app-core::agent_session::markdown_line_edits`（移植 orca `native-chat-markdown-line-edits.ts` 一族，按 UTF-8
  字节偏移）：围栏代码块里 Enter 换行并保留缩进、**不发送**；未闭合块末尾连着两个空行再 Enter 补上闭合围栏并跳出；
  Shift+Enter 续写列表（有序列表顺带重排后续编号）、空项结束一层；Tab / Shift+Tab 缩进 / 反缩进代码行或嵌套 / 提出列表项；
  草稿末尾闭合围栏上 ↓ / → 跳到块下面。只改纯文本，发给 agent 的就是看到的字。
- 键位在输入卡**捕获阶段**截（Textarea 把 Enter{shift} / IndentInline / OutdentInline / MoveRight 绑成动作、处理完不冒泡）；
  补全菜单开着、输入法组字中不管。

### 2. 目标 Goal 与 Goal 模式（R5#7、R1#45）

- 纯逻辑 `mt-app-core::agent_session::thread_goal`：目标状态（active / paused / blocked / usageLimited / budgetLimited /
  complete）与横幅文案、可给的暂停 / 恢复、用时、检查次数；Claude 合成回复解析（`model: "<synthetic>"` 的
  「Goal set / Goal active / Goal cleared / No goal set」）与 Stop hook 反馈（「Stop hook feedback:\n[目标]: 理由」，
  500 UTF-16 截断标记同 orca）；Codex `thread/goal/*` 快照解析。落 `extras_json.threadGoal`（schema 不变，老版本忽略该键）。
- Codex（宿主管目标）：`thread/goal/set {objective, status}` / `thread/goal/clear`（替换目标先清，回包 `cleared:false`
  报「没有目标」），通知 `thread/goal/updated` / `cleared` 进归约器；**Stop 先把在跑的目标暂停再打断**（否则 Codex 马上又开
  下一回合）。冷会话设目标会先连上。
- Claude / Antigravity（agent 自己的 `/goal`）：改动 = 发 `/goal …` 消息（运行中进排队）；Claude 完成靠推断（干净结束、
  模型干了活、没有后台子代理在跑），回合尾把本回合的目标检查汇成「N goal checks」一行；没有暂停。
- 界面：输入框上方目标横幅（粗体状态 + 目标 + 用时 + 检查次数、清除 / 暂停或恢复 / 展开看完整目标与最近一次检查；
  完成的目标不出横幅；回合在跑时 Claude 的清除先不让点）。Goal 模式：`/goal` 菜单项（agent 自带 `/goal` 或宿主管目标时
  才有）或 Codex 上光秃秃的 `/goal` 进入，占位改「Describe your goal…」、控件行出「目标」芯片（悬停换 ×，点了退出），
  更多弹层里也有退出；发送 = 设定目标。Claude 上直接敲的 `/goal 目标` 原样发给 agent。

### 3. 异步提问卡（R4#22）

- 纯逻辑 `mt-app-core::agent_session::async_questions`：Codex `agentMessage.delivery == "async"` 带的
  `questions: [{title, options?}]`；答复写法 `> 问题\n\n答案`（多题空一行）；排队里的消息已经引用了某题时这一组先藏；
  用户消息送达 / 回合被打断 / 点跳过时收起。落 `extras_json.asyncQuestions`。
- 卡片浮在输入框上方、**不挡输入框**（与审批 / 提问卡不同）；点选项后「发送回答」按运行中发送语义插话或排队、随即收起；
  一题没选时发送钮不动；「跳过」只收起、不发东西。

### 4. 侧聊 `/side` `/btw`（R1#46）

- 斜杠菜单新增 `/side`、`/btw`（`<question>` 参数提示，菜单里选中只补全成 `/side ` 不执行；agent 自带的同名命令藏起）。
- 发送整条 `/side 问题`：从最新一条已结束的回复分叉（复用 B5 的分叉），分叉开在**源会话右侧新分出的一格**
  （`AppStore::open_agent_pane_beside`，锚点不在布局里时退回页签；最大化时先还原），问题发到分叉里；源会话不多回合、不排队；
  草稿在问题发出后、且没被继续编辑时才清。问题为空 = 只开侧聊。
- 拒绝并保留草稿：还没有回复「Available after the first reply.」、回复在跑且之前没有已结束的「Available when this reply
  finishes.」、正在分叉、草稿带附件 / 文件（只带文字）。

### 5. 提示建议（R1#42）

- Claude：initialize 请求按设置带 `promptSuggestions: true`（SDK 同名选项；**没用 `--prompt-suggestions` 启动参数**——旧 CLI 遇到
  不认识的参数直接退出，不认识 initialize 字段只是不出建议），解析 `result` 之后的
  `{"type":"prompt_suggestion","suggestion","uuid"}`；运行中改设置给已启动的进程发 `set_prompt_suggestions_paused`（旧 CLI 回错，忽略）。
- Codex：回合正常结束后发一次 `thread/sample`（orca 提示词原文、`effort: low`、`expectedTurnId`），45s 兜底；回包到时会话
  仍闲着、仍是这个回合、没有排队才收；`-32600 unknown variant`（Codex 0.164 之前）后这个进程不再问。不为一条建议拉起进程。
- 建议只活在内存里（`#[serde(skip)]`，不落库）；新回合开始、关设置时作废；回合进行中到的不算；空的 / 超 1000 字 / JSON 载荷
  / `NO_PREDICTION` 不算。
- 界面：输入框空着、会话闲着、没有补全菜单 / Goal 模式 / 排队编辑 / 附件时把建议当占位；Tab / →
  像打字一样填进草稿（不发送；输入法组字中不接）。设置 → 外观「提示建议」（`chatPromptSuggestions`，缺省开）。
  原先编辑区右上角还有一颗可点的 Tab 键帽，2026-12-13 用户拍板去掉（只留键盘接受）。

### 6. 数学公式（R3#41）

- gpui-base 0.10 的 Markdown 解析默认开着 `math_text` / `math_flow`，并有行内 / 块插件接口（行内插件产出带基线的原生行内
  元素）。新增 `agent_session::math`：行内插件接 `InlineMath`、块插件接 `Math`，`latex-rust` 排成 SVG（STIX Two Math 字形
  轮廓）→ gpui `SvgRenderer` 栅格化（同 Mermaid，`use_asset` 后台渲染、好了自动重画）。字号跟周围正文，展示式 1.21 倍；
  字色跟正文。
- `$…$` 行内按基线对齐；`$$…$$` 居中、超宽横向滚动。价格 / shell 变量（`$5 和 $10`、`$HOME and $PATH`、`$3$4`）退回原文
  （`mt-app-core::agent_session::math_markup`，口径同 orca `markdown-math-rules`）。排不出来或还在渲染：行内退回原文，
  展示式退回等宽原文块。复制按原文（含定界符）。只接在助手正文上（同 orca）。

## 部分

- 无。

## 未做及原因

### 实时 Markdown（R1#40，GPUI 限制，只写方案）

orca 的「Format Markdown as you type」是 ProseMirror 装饰：纯文本不变，粗体 / 斜体 / 标题字号 / 列表 / 行内代码 / 围栏
代码块（等宽 + 语法高亮 + 语言选择器）按光标位置显示或隐藏标记。

核对结果：gpui-base 0.10 的输入框只有 `CodeEditor` 布局模式支持高亮器（`set_highlighter` / `set_highlighter_factory`，
`InputHighlighter::styles` 给样式区间），而主输入框用的是 `AutoGrow`（随内容长高、带行内 pill 记号），这个模式没有任何
区间样式接口；`CodeEditor` 模式固定行数、自带行号 / 缩进参考线 / 自动配对等代码编辑语义，也不确定是否支持行内记号。
另外同一输入框里各行字号不同（标题）在两种模式下都做不到。

方案（按代价从小到大）：

1. 上游给 `AutoGrow` / `TextareaMode` 开一个可选的 `InputHighlighter`（`element.rs` 里 `CodeEditor` 那段取样式的逻辑抽出来即可），
   只支持颜色 / 粗细 / 斜体 / 删除线 / 背景，不支持字号；mini-term 侧写一个 Markdown 扫描器（复用 `markdown_line_edits` 的
   围栏 / 列表识别）按区间产出样式，围栏代码块内接现有 tree-sitter 语法高亮。
2. 若上游不收：fork 一份 gpui-base 输入框元素（维护代价大，不建议）。
3. 标题字号、标记按光标显隐（orca reveal）需要输入框按行 / 按区间换字号与折叠字符，GPUI 文本输入目前没有，暂不做。

### orca 有、这里没接的细节

- 数学公式不认 `\(…\)` / `\[…\]` 定界（markdown-rs 把 `\(` 当转义）；要支持得在送进 TextView 前改写原文（注意代码块 / 行内
  代码里不能改），留作后续。
- ~~提示建议 orca 只给「有读者在看」的会话生成（切走的会话暂停）；这里按全局开关一刀切~~ —— 合入 B6b 后已补齐：
  `AppStore` 按「活动项目 / 活动面板里每格的活动页签（最大化只算铺满那格）」把正显示着的会话推给管理器当读者
  （`set_prompt_suggestion_readers`，布局 / 活动项目 / 会话页签事件触发）。Claude 进程 initialize 答复后、第一条消息前按
  「开关 && 有读者」同步一次暂停，之后读者进出发 `set_prompt_suggestions_paused`（只在变了时发、不等答复）；Codex 没读者
  时结束的回合只记下，读者回来、会话仍闲着且仍是那个回合才补问 `thread/sample`。仍与 orca 不同的一点：工作区切到文件 /
  diff 文档页时终端页被盖住，但会话仍按显示中算（可见性口径同 `is_agent_pane_visible`，不看文档页）。
- 侧聊 orca 有专门的侧聊面板布局（`beginNativeChatSideChatPlacement` 挪到源旁边一列并记住放置）；这里是普通分屏格，
  关掉就是关掉。
- Goal：orca 在开始干活的改动前先把输入框选的模型 / effort 装到线程上（`appliedSettings.install`）；这里沿用上一回合
  `turn/start` 带过去的设置。

## GPUI 限制

- 输入框 `AutoGrow` 模式没有区间样式接口 → 实时 Markdown 做不了（见上）。
- 文本没有「紧跟在占位文字末尾」的行内元素 → 提示建议的 Tab 键帽曾放在编辑区右上角（orca 是紧跟在占位文字后面），
  后按用户要求整个去掉。
- `group_hover` 里不能切 display（gpui-fast 会 abort）→ Goal 芯片的「图标 → ×」用 `hover_swap_icons`（只切可见性）。

## 有意偏离

- 提示建议走 initialize 字段而不是启动参数（见上，防旧 CLI 起不来）；orca 按 CLI 版本探测（≥ 2.1.280）后才开。
- Claude 目标没有暂停（agent 自己的 `/goal` 没有），横幅不给暂停钮；完成是推断的（同 orca）。
- 数学公式超宽时横向滚动、不缩小；行内公式不折行（KaTeX 在顶层运算符处可折行，这里一个公式是一张图）。

## 新依赖

- `latex-rust ~2.1.1`（mt-app，`default-features = false, features = ["std"]`）：纯 Rust TeX 数学排版，LaTeX → SVG。唯一依赖
  `ttf-parser 0.25` 已在依赖树里，Cargo.lock 净增只有它自己（+11 行）。源码约 1.7 MB，内嵌的 STIX Two Math 字体 819 KB（OFL）进二进制。
  钉 2.1.x：3.x 要 rustc 1.99，工具链是 1.98。不开 `png`（tiny-skia）/ `egui`。

## 提交表

| 提交 | 内容 |
|------|------|
| `7d5556fa` | feat: GUI 会话输入框支持 Markdown 行键（对齐 orca） |
| `fd79a527` | feat: GUI 会话支持目标（Goal）与 Goal 模式 |
| `47155717` | feat: GUI 会话支持 Codex 异步提问卡 |
| `bc4b3496` | feat: GUI 会话支持 /side、/btw 侧聊 |
| `bfb7fb99` | feat: GUI 会话支持提示建议（Tab 接受 agent 猜的下一句） |
| `80ff02b5` | feat: GUI 会话助手正文渲染数学公式 |
| （本文档） | docs: B7 进度与交接 |

## 验证数字

全部在本工作树自己的 target 下跑（未设 `CARGO_TARGET_DIR`），HEAD = 数学公式那次提交 + clippy 收尾：

| 命令 | 结果 |
|------|------|
| `cargo test -p mt-app-core` | 617 passed |
| `cargo test -p mt-service` | lib 220 passed；`agent_session_smoke` 19 passed / 1 ignored；`headless_service_smoke` 2 passed；`agent_session_real_e2e` 5 ignored（要真 CLI） |
| `cargo test -p mt-i18n` | 7 + `consistency` 12 + `source_keys` 3 + doctest 3，全过；每语言条目 2615 → 2648 |
| `cargo test -p mt-config` | 101 passed + doctest 1 |
| `cargo test -p mt-app` | 1377 passed / 4 ignored（其中 `agent_session::b7_tests` 9 个视图测试） |
| `cargo clippy -p mt-app --all-targets \| grep -c "^warning"` | 103（= 基线；B7 引入的 2 条已修掉） |
| `cargo build -p mt-app` | 通过；唯一的 warning `timeline::project_rows` 未使用是开批前就有的（B7 没碰 timeline.rs） |

`file_tree::tests::端到端_冲突弹窗点击跳过_保留两者_覆盖三种按钮全流程`：整套跑与单独跑（0.79s）都过，这次没有抖。

smoke 测试的 mock CLI 补了两家提示建议链路：mock codex 应答 `thread/sample`（核对 `expectedTurnId` 与提示词），mock claude
只在 initialize 带了 `promptSuggestions` 时于 `result` 之后发 `prompt_suggestion`、收到 `set_prompt_suggestions_paused`
时核对进程确实开了建议。

## E2E 验收清单

起 dev 实例（`MT_APP_DATA_DIR` 隔离）后逐项看：

1. Markdown 行键：输入框敲 ```` ```ts ```` 回车不发送、块里回车保留缩进、末尾两个空行回车补上闭合围栏；`- a` 后 Shift+Enter 出
   `- `，空项 Shift+Enter 结束列表；`1.` 列表中间插入后编号重排；列表项 Tab / Shift+Tab 嵌套 / 提出；闭合围栏上 → 跳出。
2. Codex Goal：`/goal` 回车进 Goal 模式（占位、芯片），写目标回车 → 横幅出现、Codex 自己开回合；暂停 / 恢复 / 清除；
   目标在跑时点 Stop → 横幅变「已暂停」且不再自动开回合；`/goal pause|resume|clear` 同效。
3. Claude Goal：CLI 自带 `/goal` 时菜单有这一行；设定后横幅「进行中」、回合尾「N goal checks」、Stop hook 反馈显示为目标检查；
   干净结束后横幅消失（推断完成）；直接敲 `/goal 目标` 原样发给 Claude。
4. 异步提问：让 Codex 用 `request_user_input_async` 提问 → 卡片在输入框上方、输入框可用；点选项发送 → 时间线里是
   `> 问题\n\n答案`；直接在输入框回复也收起卡片；跳过只收起；重启后未答的提问还在。
5. 侧聊：有一条回复后 `/btw 问题` → 右侧新分出一格开分叉会话并发出问题、源会话不动、草稿清空；第一条回复前、回复在跑时、
   带附件时的提示；菜单选 `/side` 只补全。
6. 提示建议：Claude / Codex 回合结束后空输入框出现灰色建议（不画 Tab 键帽）；Tab / → 填进草稿不发送；开始打字、
   新回合开始后消失；设置 → 外观关掉后立刻消失、不再生成（Claude 进程收到暂停）。Codex < 0.164 不报错、只是没有建议。
7. 数学公式：让 agent 回 `$\frac{a}{b}$`、`$$\int_0^1 x^2\,dx$$`、`花了 $5 和 $10` → 前两个渲染、价格保持原文；切主题后公式
   颜色跟随；很长的展示式能横向滚动；复制选区得到原文。
8. 回归：B6 / B5 的分叉、历史分页、Mermaid、图片、路径链接照常；补全菜单开着时 Tab 仍归菜单。
