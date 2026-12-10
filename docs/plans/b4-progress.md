# B4 进度（输入框对齐 orca）

分支 `feat/gui-session-b4`，工作树 `D:\Git\mini-term-feat-gui-par`。未做 E2E（按批次纪律不起 GUI）。

## 已完成

### 阶段 1–2：发送 / 停止合一、控件行、模型弹层、权限四档与 Plan 独立

- 纯规则 `mt-app-core::agent_session::composer_controls`：主圆钮身份（运行中空输入 = Stop、有输入只放 Send）、
  运行中 Enter / Ctrl+Enter 的排队 ↔ 插话、按住 Ctrl/Cmd ≥150ms 改形（Queue / Steer / Steer queued /
  Interrupt & send）、Send 的快捷键提示、占位文案、控件行分级收缩（compact → 按优先级收进「…」→ 换行）、
  模型 pill 文字（effort 短名，目录缺席也显示）、模型多词搜索（忽略 `-_/.:`，数字间保留）。
- 输入卡：外围留白上 8 下 16、左右 12（≥640px 16）；恒定边框、`p-1.5`、圆角 14、`shadow-xs`；编辑区
  `px-2 py-1`、最小 48px、2–8 行自增高。
- 控件行：左 [+ 附件（任意文件）][权限（只有图标）][Plan 芯片]，右 [模型 · 选项 pill][上下文环][32px 主圆钮]；
  去掉旧的「排队 / 插话」侧钮与旁置红色停止钮；Stop 改 secondary 底 + 14px 实心方块；Send 禁用底色 fg/12；
  连击只认第一下；Send tooltip 写「{Ctrl+Enter} to steer / queue / interrupt & send」或挡发原因（缺图）。
- 按住 Ctrl/Cmd：`on_modifiers_changed` 挂在输入区（焦点路径上才收得到），150ms 计时；按别的键、松键、
  失焦、补全菜单打开时还原；点改形钮执行对应动作。
- Interrupt & send（R1#52）：`AgentThreadState.send_after_interrupt`（前向兼容字段）、队列
  `mark_send_after_interrupt` / `settle_send_after_interrupt`、回合 Interrupted 收尾时冲刷；
  `send_submission` / `send_queued_now` 对不支持插话的 agent 走「挪到队首 → 打断 → 停下后发出」。
  视图里 Enter / Ctrl+Enter / Ctrl+Shift+Enter 的「可插话」改为「运行中即可」。
- 模型弹层：384px、向上右对齐、搜索框自动获焦、多词搜索、↑↓ / Enter（捕获阶段拦单行输入框的
  `MoveUp` / `MoveDown` / `Enter`）、悬停跟随高亮、键盘移动滚进视野、选中不关、行内只放名称 + 右侧固定 ✓ 位；
  effort 一行：左侧级别短名（未设为「Default」），右侧 h-28 轨道（16px 条 primary/20 底 + primary 填充 +
  4px 档位点 + 22px 白拇指），点击 / 拖动 / 聚焦后键盘换档；值未知不画拇指；没有档位显示禁用轨道「No effort levels」。
- 权限：新增 `PermissionMode::FullAccess`（落库 `fullAccess`，旧版本读成手动审批 = 最保守）；
  `modes_for(driver)`：Claude 四档、Codex [Ask, Auto, Full]、agy [Ask, Accept edits, Auto]；
  Claude 完全访问 = `bypassPermissions`（只有完全访问档启动时加 `--dangerously-skip-permissions`，见下文「B4 E2E
  修复」第 11 项；B4 原先无条件加 `--allow-dangerously-skip-permissions`，已去掉），Codex 完全访问 =
  `approval=never` + `danger-full-access` 沙箱；文案按 orca 四档名与按 agent 区分的说明。
  按钮只有图标（Hand / FilePenLine / ShieldCheck / ShieldAlert，完全访问用警告色），tooltip 写档名或
  「{next} applies to your next message; currently using {current}」；下拉 288px 左对齐，描述放 tooltip
  （面板 <480px 时行内），↑↓ / Home / End / 首字母跳转 / Enter / 空格 / Esc。
- Plan 独立：新 `DriverEvent::PlanBaseModeChanged` + `AgentSessionManager::set_plan_base_mode`：Plan 期间在权限
  选择器里改档只改退出后回到的那档；Plan 芯片（secondary xs、PencilRuler 悬停换 X、「Exit plan mode」）退回该档。
- 「…」更多控件：288px 左对齐，只列被收起的控件（附件 / 权限 / Plan / 上下文用量）；打开期间成员不变。
- 弹层选完焦点回输入框（权限下拉选中、模型弹层关闭、Plan 芯片、Send / 改形钮点击后）。
- 新建会话对话框的权限档按所选 agent 列，换 agent 时没有的档回落「请求审批」。
- 持久化（schema v6）：`agent_threads.extras_json`（`prePlanMode` / 模型与 effort 目录 / 排队消息 / 队列暂停），
  逐字段宽容解析；重启后模型 pill 立刻显示友好名与 effort（B0 E2E 第 1 行），排队消息跨重启保留且恢复为暂停
  （R2#34）；排队增删改都会写一次 meta。
- IME（R1#57）：发送入口先问 `marked_text_range`，组字中的 Enter 不发送也不选补全。

### 阶段 3：补全菜单、宿主斜杠命令、提示条、隐藏字符、回复条

- 补全菜单容器（R1#20）：去掉标题行与 ×；与输入列同宽、贴输入卡上方 4px；最高 288px、圆角 10、边框、
  popover 底、`p-1`；高亮行随 ↑↓ 滚进视野（`completion_scroll` + `scroll_to_item`，R1#31）。
- 分组（R1#21）：`rank_slash_menu_items` 两段排序（命令块在前、技能块在后，各自按分数），初始高亮跳到
  全局最佳匹配；只有 `/` 菜单命令与技能同时在场才画 Commands / Skills 标题（2xs、semibold、大写）；
  `@` / `$` 不画标题（`@` 去掉 Recent / Files 分组）。
- 行样式（R1#22 / #23 / #25）：命令两行（mono 12 medium token + mono 2xs 参数提示 / xs 描述），选中带边框 +
  accent 底；技能行 Package 图标 + 右侧来源（归并为 Project / Personal / Built-in / Plugin，归不了类不显示）；
  `@` 文件行 32px、mt-ui 文件类型彩色图标 / 文件夹图标、文件名 + 灰色目录、悬停完整路径、选中底 fg/10。
  `SlashCommandOption.argument_hint`（前向兼容）：Claude 解析 `initialize.commands[].argumentHint`，agy 解析 ACP
  `input.hint`。
- Enter / Tab（R1#27 / #28）：句首 agent 命令 Enter（或点击）直接发出（运行中按排队 / 插话规则走），Tab 只补全
  `/name `；句中 `/` 也列 agent 命令（只补全不派发）。
- `$`（R1#29）：只在 Codex 上触发、只认 `$`（不再认 ¥ € 等），排除金额、全大写环境变量与 `$(` / `${`。
- 关闭不再弹（R1#30）：关闭键只看触发类型 + token 起点，在关掉的 token 里接着打字保持关闭；查询变了高亮
  回到最佳匹配，数据刷新（查询没变）保留用户移过的高亮。
- 宿主斜杠命令（R1#43 部分）：`/model [名]`、`/effort [级]`、`/plan`、`/default` 进 `/` 菜单（`/plan` 只在可切
  模式且不在 Plan、`/default` 只在 Plan 里；后两者只在句首列）；菜单里 Enter 执行（`/model` `/effort` 打开模型弹层），
  整条草稿是命令时发送即由宿主执行、不发给 agent（`parse_host_slash_command`：名字 / id / 别名精确再唯一搜索、
  effort 认 id / 显示名 / 短名）；参数不对时报在提示条里、草稿留着。
- 提示条（R1#34）：`ComposerNotices`（同类替换、错误排最前、隐藏字符类随草稿清空消失），输入卡上方 `mb-1.5`、
  圆角 8、边框（有错误时 destructive）、卡片底、行间分隔线、类型图标、24px ×（关闭后焦点回输入框），外部错误原文
  放进最高 112px 的 mono 块。剪贴板图片读不出改报这里（原来是 toast）。
- 隐藏字符（R1#35）：`strip_hidden_characters` 去掉零宽 / 双向控制 / Tag 字符（保留表情序列里的 ZWJ 与旗帜 Tag
  序列），粘贴文字（含图文混贴、≥32KB 转 pill 的文本）先清理，提示「N hidden characters removed (…)…」。
- 回复条（R1#33）：移进输入卡内顶部，rounded-lg、`muted/70` 底、xs；Reply 图标 +「Replying to your message /
  Claude」，片段可点跳回原消息（ArrowUpRight），原消息已不在时斜体「Message unavailable」；24px ×（Cancel reply）
  点完焦点回输入框。

### 阶段 4：排队卡全套

- 卡片：rounded-lg、边框、`muted/50` 底、xs 字、`shadow-xs`，外围与输入卡同列（左右 12 / 16、上 8）。
- 卡头 32px：展开写「Queued / Paused」，折叠写「N queued / Paused · N queued」，chevron 上 / 下；暂停时
  Clear all（Trash）+ Resume（Play、主按钮样式）；≥2 条且未暂停时 Send all（纸飞机），发不了时置灰并在卡头下
  写原因（运行中 / 有待处理请求 / 正在编辑 / 含斜杠命令）。`AgentThreadState::send_all_block` /
  `take_all_queued_merged` + `AgentSessionManager::send_all_queued`（正文空行隔开、附件去重、引用取首条）。
- 行：左 14px ListEnd，悬停换成 GripVertical 把手（`cursor_grab`、「Drag to reorder」），拖到别的行上按方向画
  2px 主色插入线，落下按 id 重排（`QueuedDrag` 载荷只认同一会话）；正文 text-sm 单行截断、悬停 tooltip 全文；
  有图片时 Image 图标 + 数量；编辑（Pencil）/ 删除（Trash、「Delete」）只在行悬停时出现；右侧常驻「立即发送」
  三态：可插话 = Steer（↳、「Send now, while the agent keeps working」）、不支持插话 = Interrupt & send
  （CircleStop、「Stop the agent's current turn and send this message now」）、空闲 = Send（纸飞机）；运行中队首
  tooltip 带 `Ctrl+Shift+Enter`；输入框按住 Ctrl 显示「Steer queued」时队首整行高亮。
- 原地编辑（R2#7 / R1#50）：编辑改在卡片那一行里进行——独立的 `queue_edit_input`（1–6 行、Enter 保存、
  Shift+Enter 换行、Esc 取消），顶部 Pencil +「Editing message」，右下 Cancel（ghost）+ Save；主输入框与它的草稿
  完全不动（去掉旧的「正在编辑排队消息 #N」横幅与草稿暂存 / 还原）；命令不能存进队列（右对齐一行原因、不退出
  编辑）；比较后写入冲突时编辑内容接到主输入框草稿后面并提示。编辑中的那一行没有删除钮——修掉「编辑时点 ×
  静默丢编辑」（B0 E2E 第 3 行）。
- 行数：默认 6 行；有交互卡时 3 行；面板矮于 660px 时 1 行；多出来的「+N more / Show less」；列表最高 160px
  （编辑时 288px）可滚动。

### 阶段 5（部分）：pill、长粘贴、附件、拖放遮罩、草稿回复对象、历史取回

- 行内 pill（R1#17）：全圆角、边框、secondary 底、左右 6px、xs medium、muted 色、12px 图标、选中 ring；文件只写
  文件名 + mt-ui 文件类型彩色图标（悬停完整路径）；技能写名字 + Package；长粘贴写「Pasted text」，落盘文件丢了写
  「Paste not saved」（FileX、虚线、70% 透明、悬停说明）。
- 长粘贴（R2#3）：≥32KB 仍转 pill，发送时作为 `FileMention` 附件只给路径、正文写 `@路径`，**不再把全文展开进
  正文**（用户气泡不再出现几十 KB 文本）。
- 非图片文件（R2#15 / R1#19）：拖入、粘贴、`+` 选取的非图片文件（含目录，带结尾 `/`）作为行内文件 pill 插到光标处，
  工作区内用相对路径、外面用绝对路径；图片仍进缩略图行。
- 附件筛选（R2#27）：`plan_attachment_intake`：一次最多 256 个（超了整批不收）、单个 50MB、读不到的跳过，问题报在
  提示条（Attachment 类），不用 toast。
- 拖放遮罩（R2#14）：盖满面板、画布色 80%；居中卡片（圆角 14、fg/30 虚线、卡片底、32×20 内边距、浮起阴影）：
  36px 圆底 18px 回形针 +「Drop to attach to this chat」+「Files are added to your message as paths the agent can read.」；
  不拦鼠标。
- 图片 chip（R2#16 部分）：每张图都编号（1 张也写 `#1`），徽标左下 2px、全圆角、background/85、正文色；粘贴的图片
  名写「Pasted image」。
- Add to chat（R2#6 部分）：引用格式改为 orca 的整段 `> 行`（空行写 `>`、与已有内容空一行、末尾 `\n\n`），去掉
  6 行截断；改为光标移到末尾再插入，草稿里已有的 pill 不再被 `set_value` 冲掉。
- 草稿回复对象（R2#25 部分）：`ComposerDraft.reply_author` / `reply_message_id`（前向兼容），恢复后回复条照样写
  「Replying to …」、还能点回原消息。
- 排队操作后的焦点（R2#28 部分）：立即发送 / 删除 / 清空后，没有交互卡时焦点回输入框。
- ↑↓ 取回历史（R1#32 / R2#26 部分）：有附件时不进入；浏览中光标不在首行（↑）/ 末行（↓）时把按键交还给光标移动；
  到最旧一条后交还按键；去掉 `[Image #k]` 占位；取回的文本在用户改动前不弹补全菜单（Change 事件异步送达，按
  「值等于取回文本」认出来，不再靠同步标志）。

### 阶段 6（部分）：矮面板、空态、首条消息、Codex 审批选项

- Codex 审批卡按请求的 `availableDecisions` 过滤（B3 E2E）：`PendingInteraction::ToolApproval` 加前向兼容字段
  `available_decisions`（`serde(default, skip_serializing_if = "Vec::is_empty")`），Codex 驱动解析命令 / 文件 /
  权限三类审批请求的声明（只留 accept / acceptForSession / decline / cancel、保持顺序），卡片用
  `approval_options_for` 只列声明的决定；没声明或一项都不认得时回落四项。
- 矮面板（B0 E2E 第 8 行）：编辑区改为 1 行起、外层最小 48px（输入卡 114 → 98px）；视图测试覆盖 150 / 170 /
  192 / 260px 下输入卡不被截掉（矮到放不下时 dock 让出时间线最小高度，再不行整体滚动）。
- 空态（B0 E2E 第 9 行）：紧凑档改按时间线区自己的高度判（orca 容器查询量的是空态容器，不是面板），放不下
  副标题时只留标题、连标题都放不下时贴顶排；时间线区高度变化时补一帧重排。192px 下标题在可视区内、不被输入卡盖住。
- 新会话首条消息（R1#56）：新建会话对话框加一个 1–6 行的输入框（可留空），创建后立即作为第一条消息发出。

## B4 E2E 修复

隐藏桌面 E2E 报的问题，回归测试集中在 `crates/mt-app/src/agent_session/e2e_fix_tests.rs`（走真实鼠标移动 /
`simulate_keystrokes` 按键分发 / 改窗口尺寸量 `debug_bounds`；修复前对应测试都是红的）。

已修：

- **P0 悬停即崩**：Plan 芯片（PencilRuler ↔ X）与排队行把手（ListEnd ↔ Grip）改为两枚图标叠放、组悬停只切
  visibility（`composer.rs` `hover_swap_icons`）；排队行编辑 / 删除钮改为 `on_hover` 记下悬停行
  （`AgentSessionView::hovered_queued_row`）后按条件渲染，平时不占位（同 orca）。根因：gpui-fast 的组 hitbox 在
  paint 阶段才登记，prepaint 时 `group_hover` 读不到、`display:none` 的子树整枝跳过 prepaint，paint 时组已悬停又按
  flex 去画 → `element.rs:577 must call prepaint before paint`。visibility / opacity 只在 paint 生效，子树每帧照常
  prepaint。全仓复查：其余 `group_hover` 只改 opacity / visibility / 文字色；`message_rows.rs` 落点框那处改的是
  `bottom`（不崩，但因同一原因悬停时不生效，不在本次范围）。防回归两道：视图测试（鼠标移上去连画几帧，修复前
  abort）+ 扫 `src/` 的守门单测 `group_hover_里不切_display`（闭包里出现 `.hidden()` / `.flex()` / `.block()` /
  `.grid()` / `.display(` / `Display::` 即红）——视图测试只覆盖到具体控件，守门测试挡住以后新写的同类写法。
- **键盘**：↑ / ↓ / Tab 在 Textarea 里绑着 `MoveUp` / `MoveDown` / `IndentInline`，动作处理完就不再冒泡，输入卡
  冒泡阶段的 `on_key_down` 收不到。输入卡改在捕获阶段截这三个动作（只认主输入框有焦点，排队编辑框与弹层搜索框
  的方向键归它们自己），补全菜单开着时移动选中项 / Tab 补全，关着时 ↑↓ 走历史；逻辑抽成
  `handle_composer_nav_key`，`handle_composer_key_down` 也走它。Enter 本来就走应用绑定 `AgentComposerSend`，测试
  一并覆盖。测试用 `hotkeys::bind_keys` 装上真机同一套绑定后 `simulate_keystrokes`。
- **3 模型搜索**：照 orca `native-chat-model-search.ts` 比对 id / 显示名 / 描述，另加 `resolved_id`（Claude 目录 id
  是别名 `opus`，完整型号只在这里）；词不跨字段连读。`/model` 参数的多词搜索也认 `resolved_id`（不比对描述，免得
  常见词把参数搅成多选）。
- **4 权限下拉首字母**：orca 用 Radix typeahead、只认界面上的文字，中文界面按 A / F 一样匹配不上；这里每档另认
  英文档名（`menu_typeahead_target`），A 在 Ask / Accept / Approve 间轮转、F 到 Full access，汉字照样能匹配。
- **5 Stop 方块**：照 orca 主圆钮 lucide `Square size-3.5 fill-current`（24 格里 18×18 + 2 宽描边，外沿 20/24），
  `ICON_STOP` 换算成 16 格 13.33 边长、四周 1.33、圆角 2，14px 下外沿约 11.7px（原来约 6.7px）。
- **6 命令错误何时消失**：orca 每次发送 / 宿主命令有结果都 `onError(error)`，成功时为 null。改为宿主命令成功、
  消息发出时清掉 `CommandError`（`ComposerNotices::clear_kind`）。
- **7 拖放**：GUI 会话 pane 不再画终端那套「释放以插入路径」+ 橙色虚线框（`terminal_area/leaf.rs` 的
  `file_drop_over` 与「不是 GUI 会话」与门），只留会话视图自己的 80% 遮罩 + 虚线卡片。
- **8 窄面板**：排队卡头状态文字 `min_w_0` + 截断、按钮组 `flex_none` 不换行（修复前约 200px 起按钮组被挤出右缘
  裁掉）；「…」弹层、权限下拉加 `max_w_full`、上下文详情卡也加（它会被塞进「…」弹层），宽度夹到所在列以内
  （修复前 200px 面板里「…」弹层 246px 宽、右侧被裁）。仍不做碰撞检测 / 翻转（见 GPUI 限制）。
- **9 矮面板空态**：170px 高时 dock 收掉时间线下限，时间线区只剩顶栏那 24px，标题带着 8px 上内边距下半截被裁；
  贴顶档（`cramped`）去掉上下内边距，标题整行落在时间线区里（150px 时时间线区只剩 4px，仍放不下，属预期）。
- **10 补全匹配描述**：orca `native-chat-picker-items.ts` `getMatchRank`：名字 0–3 档（精确 / 前缀 / 包含 / 子序列），
  名字没命中才看描述、只做子串包含、排第 4 档；`$` 菜单不比对描述；scope 不比对。原实现给描述前缀 / 词界分
  20–36，比名字的模糊命中（100+）还靠前。改为描述命中统一排在一切名字命中之后、`$` 不比对、去掉 scope。
  `/comp` 仍会列出描述里带 comp 的技能（orca 同样），但排在名字命中之后。
- **11 安全：Claude 跳过权限参数**。orca 的实际做法：
  - 启动：`src/main/claude/structured/launch/claude-structured-permission-options.ts:25-35`
    `claudeStructuredPermissionOptions` —— 只有 `full-access` 传 `extraArgs: { 'dangerously-skip-permissions': null }`
    （且不传 permissionMode），其余档只传 `permissionMode`；`--allow-dangerously-skip-permissions` 从不传，
    `claude-structured-launch-args.ts:20-21` 还把它和 `--dangerously-skip-permissions` 列为宿主独占参数，用户自定义
    参数里也加不进来。
  - 中途切完全访问：`src/main/claude/structured/permissions/claude-permission-mode-ladder.ts:93-114`
    `claudePermissionModeLadder` —— bypass 能否成功未知时按 `default → auto → bypassPermissions` 依次写、最后一个
    被接受的生效；非完全访问启动的进程 Claude 回「session was not launched with --dangerously-skip-permissions」
    （`:30-34`），于是停在 auto / default；`claude-full-access-refusal-notice.ts:64-77` 出警告「This Claude session
    was not started with Full access, so Claude uses … instead」；`claude-permission-picks.ts:12-17` 把这次选择记进
    `launchIntent`，下次拉起进程时以完全访问启动（`relay/claude-kept-permission.ts:263-276`：not-launched 这类拒绝
    重启后清除）。
  - mini-term 照改：`claude_permission_args`（`mt-service` `claude.rs`）只在完全访问档加
    `--dangerously-skip-permissions`，其余档只传 `--permission-mode`；`AgentSessionManager::set_permission_mode`
    对非完全访问启动的进程按「请求审批 → 代我审批」退（`claude_permission_ladder`，已知必被拒的 bypass 不再去写），
    界面显示实际档位并出警告（新文案 `modeFullAccessNotLaunched`），会话上记 `full_access_on_launch`，下次拉起进程时
    以完全访问启动；之后选别的档即作废。该意图只在内存里，重启应用后按落库的实际档位启动。Plan 期间不以完全访问
    启动（`--dangerously-skip-permissions` 与 `--permission-mode plan` 同给时 CLI 取哪个未经验证，不冒险），Plan 批准
    后恢复到完全访问同样走退档 + 下次启动生效。smoke `claude_full_access_flag_only_on_full_access_launch_and_midway_falls_back`
    用 mock CLI（照真 CLI 拒绝 bypass）验证启动参数、退档顺序、警告与重启后的启动参数。

未修：无（第 8 项的弹层碰撞检测 / 翻转属 GPUI 定位限制，仍只做宽度夹紧）。

## 进行中

（无）

## 未做 / 部分（交接）

- R1#9 部分：隐藏模型只在搜索时出现、旧模型折叠「More models (N)」—— 驱动没给隐藏 / 旧模型标记。
- R1#11 未做：Fast / serviceTier 等会话选项 —— 驱动层没有这些选项的数据（Claude `fastMode`、Codex `serviceTier`）。
- R1#18 未做：图片行内「Image #N」chip 与缩略图联动 —— 需要缩略图行与编辑器 token 双向同步，本批只做了缩略图编号。
- R1#24 未做：技能加载中 / 失败 / 重试 / SSH 不可列 —— 服务层没有按需刷新技能目录的接口，菜单直接用快照。
- R1#26 未做：`@` 用工作区索引与全局最近打开 —— 仍是视图内 DFS 扫描 + 本视图最近选过。
- R1#32 / R2#26 部分：「视觉行」判定做不到，用逻辑行近似（见 GPUI 限制）。
- R1#36 部分：Send 的挡发原因只有「缺图」；「Saving pasted text…」不存在（长粘贴同步落盘），上传状态无。
- R1#43 部分：只做 `/model` `/effort` `/plan` `/default`；`/clear` `/compact` `/new` `/mcp` `/goal` `/resume` `/usage`
  `/fork` `/side` 仍按 agent 命令当文本发（需要服务层 thread/compact 等）。
- R1#44 未做：模型 / 选项写入的 pending 与失败回滚 —— 服务层没有确认 / 拒绝回执。
- R1#48 未做：草稿未保存图标 —— 草稿落盘失败只在服务层日志里，没有回传视图的信号。
- R1#51 未做：输入框 glow（1s 保持 2s 淡出）—— 触发入口（选区 Add to chat 浮钮、回到此处回填）本批都没有。
- R2#6 部分：选中文字后的「Add to chat」浮钮未做 —— 时间线正文没有可监听的文本选区（见 GPUI 限制）；右键菜单项保留，
  格式已对齐。
- R2#9 部分：截断时的 chevron 展开全文、回复引用胶囊、需要处理时的红色 AlertCircle 未做。
- R2#11 部分：把手获焦 ↑↓ 移动、「The queue changed before this move」提示未做（把手不可聚焦）。
- R2#12 / R2#13 未做：单条排队消息失败 / 重试、发送失败退回输入框与 Edit / Dismiss —— 服务层只有整队暂停。
- R2#16 部分：× 仍是 gpui-component `Attachment` 的悬停 20px 钮（组件不支持常显外置 ×）。
- R2#17 未做：粘贴图片等待态 / HEIC 转换 —— 仍在 UI 线程同步写盘。
- R2#20 部分：「超出单条消息上限」这条挡发原因未做（没有消息体积上限）。
- R2#21 部分：dock 空间不够时自动折叠列表未做（只按面板高度给行数）。
- R2#24 未做：图片查看器（缩放 / 复制 / 下载 / 翻页 / 标注）。
- R2#28 部分：200ms 后才转圈的等待态未做（队列操作同步）。

## 调研结论

- 重启后模型 pill 显示原始 id、effort 不显示：`map_thread_row` 恢复的 `available_models / available_efforts`
  为空，`display_model_label` 回落 id、effort 显示又要求目录非空。目录随 `extras_json` 落库后解决；pill 的
  effort 不再要求目录非空。
- Codex「代我审批」沿用 `approval=never` + 工作区沙箱（orca 是 `on-request` + `approvalsReviewer=auto_review`），
  说明文案照实写「不再询问，仍限制在工作区沙箱内」。agy 的 ACP `mode` 没有完全放行，不列完全访问。
- Windows 输入法：组字期间的 Enter 由 IME 吃掉，系统给的是 `VK_PROCESSKEY`，gpui-fast-windows
  `events.rs:1525 handle_key_event` 不映射成 `enter`，所以根本不会派发到输入框；`marked_text_range` 闸防其他平台。

## GPUI 限制

- 弹层定位：gpui 没有 portal / 碰撞检测，弹层是输入列里的绝对定位块，按控件行估算的内缩对齐到按钮
  （`composer.rs` `anchor_popover`），不随窗口边缘翻转；窄面板下宽度用 `max_w_full` 夹到所在列以内。
- `group_hover` 里不能切 display（组 hitbox 在 paint 阶段才登记，见「B4 E2E 修复」P0）；悬停显隐用
  visibility / opacity 叠放，或 `on_hover` 记状态后按条件渲染。
- 控件宽度按 `window.text_style().font()` 量字（与实际渲染同族），compact / 收起判定用的是上一帧的面板宽。
- 按钮不可聚焦：模型 pill「焦点在按钮上按 ↓ 打开」做不了（gpui-component 没有可聚焦的 ghost 按钮原语，
  `div` 没有 tab 焦点环）；排队卡把手同理，↑↓ 移动没做。
- 视觉行：`TextareaState` 只公开逻辑行 `cursor_position().line`；软换行的显示行在 gpui-base
  `input/editor/display_map/display_map.rs`（`display_row_to_buffer_line` 等）里，不对 Textarea 使用方公开，
  所以 ↑↓ 取回历史按逻辑首行 / 末行判。
- 时间线文本选区：消息正文是只读渲染，没有「选区变化 / 松开鼠标」的选区事件可挂浮钮，「Add to chat」只能留在右键
  菜单（剪贴板里刚复制的文字属于本消息时用它，否则取前 4 行）。
- 图片 chip 的 ×：gpui-component `attachment.rs:101-108` 的移除钮只在悬停时出现、尺寸固定，做不了常显外置 16px ×。

## 提交

| 提交 | 内容 |
|---|---|
| `4fc5662b` | 阶段 1–2：发送 / 停止合一、控件行收缩、模型弹层、权限四档、Plan 独立、Interrupt & send、schema v6 |
| `3de15aac` | 阶段 4：排队卡（原地编辑、拖拽重排、立即发送三态、Send all、行数封顶、跨重启保留） |
| `ace96b1b` | 阶段 6 部分：Codex 审批 availableDecisions、矮面板输入卡与空态、新会话首条消息 |
| `8099e665` | 阶段 3：补全菜单、宿主斜杠命令、提示条、隐藏字符、回复条 |
| `18c37ebb` | 阶段 5 部分：行内 pill、长粘贴只给路径、非图片文件转 pill、附件筛选、拖放遮罩、图片编号、草稿回复对象 |
| `f9b69581` | ↑↓ 取回历史边界、交接文档 |
| `0fbd1e22` | B4 E2E 修复：悬停即崩（P0）、输入框 ↑↓ / Tab 经捕获阶段动作恢复、e2e_fix_tests |
| `37f294cd` | B4 E2E 修复：模型搜索、补全描述口径、权限首字母、命令错误清除、Stop 尺寸、拖放旧提示、窄面板、矮面板空态 |
| `f2098000` | B4 E2E 修复：Claude 只在完全访问档带 `--dangerously-skip-permissions`，中途切完全访问退档 + 下次启动生效 |
| （本提交） | 旧单测口径随第 6 项更新、本节文档 |

## 验证

B4 E2E 修复后（最终提交之上）：

- `cargo test -p mt-app-core`：565 passed
- `cargo test -p mt-service`：lib 214 passed；`agent_session_smoke` 18 passed / 1 ignored；`headless_service_smoke` 2 passed；
  `agent_session_real_e2e` 5 ignored
- `cargo test -p mt-i18n`：全过（每语言 2592 条）
- `cargo test -p mt-app`：1364 passed / 4 ignored（含 `e2e_fix_tests` 7 条）
- `cargo clippy -p mt-app --all-targets`：103 条（= 基线，无新增）
- `cargo build -p mt-app`：通过

上一轮（`f9b69581` 之上）：

- `cargo test -p mt-app-core --lib`：558 passed
- `cargo test -p mt-service`：lib 210 passed；`agent_session_smoke` 17 passed / 1 ignored；`headless_service_smoke` 2 passed；
  `agent_session_real_e2e` 5 ignored
- `cargo test -p mt-app --bin mini-term`：1354 passed / 4 ignored
- `cargo test -p mt-i18n`：全过（每语言 2591 条）
- `cargo clippy -p mt-app -p mt-app-core -p mt-service --all-targets`：102 条（基线 103，无新增；少的一条是
  `mod.rs` 里被重写掉的 collapsible if）
- `cargo build -p mt-app`：通过（唯一告警 `timeline.rs` `project_rows` 未使用，基线已有）

