# B5 进度（Fork、历史分页、NEW 分隔线、图片与路径链接、Mermaid 对齐 orca）

分支 `feat/gui-session-b5`（自 `901299ea`），工作树 `D:\Git\mini-term-feat-gui-par`。按批次纪律未起 GUI、未做 E2E、
未跑 claude / codex / agy CLI。

## 已完成

### 1. Fork 全套（R2#19、R3#33、R3#34）

- 纯逻辑 `mt-app-core::agent_session::fork`：`ForkOrigin`（落库 `agent_threads.fork_json`，schema v7，老版本不认识这一列、
  照样读写别的列）、`fork_mode`（Claude / Codex 有 CLI 会话 id 且回合有锚点时走 agent 自己的副本，agy 一律 portable）、
  `turn_offers_fork`（已结束、在最近一次 `/clear` 之后、有主线正文的回合才给分叉，orca `nativeChatRowOffersFork`）、
  `fork_command_target`（`/fork`：运行中分叉最近一个已结束回合；一个都没有时提示）、checkpoint ref 改名、
  `build_fork_catch_up_prompt`（portable 首条消息带上分叉前的对话，口径同 orca `buildAgentSessionContinuationPrompt`）。
- `AgentSessionManager::fork_session`：复制标题（自定义名）/ 模型 / effort / 权限档 / Plan 前档 / 目录，继承到该回合为止的
  回合（库里更早的分页回合用一条 SQL 整段复制），复制该会话的 Git checkpoint ref（回滚 / diff 在分叉里照样可用），
  原生分叉在首次连接时用 `PendingRewind::Fork { anchor, source_cli_session_id }`：Claude
  `--resume <源> --fork-session --resume-session-at <锚点>`，Codex `thread/fork` + `lastTurnId`；分叉会话自己的
  `cli_session_id` 先留空（防止去重 / 采用把源会话 id 认成自己的）。原生分叉失败自动退成 portable 并在时间线说明。
  portable：首条消息前面拼上历史，送达后清 `owes_history` 并提示「{agent} 已收到分叉前的对话作为上下文。」
- 界面：助手回复操作行「复制 · 回复 · Fork · 滚到顶部 · 时间」的 Fork 钮（进行中转圈、其它 Fork 钮置灰）、右键菜单
  「从这条回复分叉」、`/fork` 命令（宿主命令 + 斜杠菜单）；新会话页签名「分叉 · {name}」；分叉会话里继承历史之后画
  「Forked from › 源会话」分隔线（可点回源会话，源会话关着就从库里重新打开，库里也没了就 toast 并标灰）。

### 2. 历史分页（R5#21）与 PageUp 跳屏（E2E 记档）

- 加载条固定 32px 高（换状态不顶动正文）：空闲不画任何东西，加载超过 200ms 才淡显「Loading earlier messages…」，
  失败红字「Couldn't load earlier messages.」+ 独立的描边「Retry」（错误详情放悬停提示），自动加载停了（失败、或一页一行都
  没拿到）才出「Load earlier messages」按钮。
- 前插更早一页：读者正停在加载条上（已滚到最顶）时把原首条正文顶回视口顶，不再被新插的一页推下去；最后一页加载完、
  加载条消失时连同新行一起换入。内容不满一屏（滚不动）时直接接着加载。
- 自动预取仍按「离开底部 + 顶行下标 ≤ 4」判：按像素算在重启后不可靠（视口上方的行没测过、按 0 高计），会被低估成
  「到顶了」一路把整段历史拉进来 —— 与 orca 的 600px 像素口径有意不同，见「有意偏离」。
- **重启后第一次 PageUp 跳过超过一屏**：根因是 gpui `ListState::scroll_by` 按「各行高度之和」换算落点，没测过的行按 0
  （或 `remeasure` 留下的旧估算）计，重启后跟随尾部只测了视口 + 上方 400px overdraw。改为键盘滚动分帧走，每帧最多
  399px（不越过已实测的 overdraw），下一帧排版会把新的 overdraw 测出来（`scroller::MAX_SCROLL_STEP_PX`）。

### 3. NEW 分隔线（R5#8）

- 纯逻辑 `mt-app-core::agent_session::new_rows`：离开时记「读到哪一行 + 助手还在写的那条有多长」，回来时把 NEW 画在离开后
  新到的第一行之前；离开时还在写、回来时已经变长的回复也算错过，画在它之前（orca `writing.before`）。
- 窗口失去激活也算离开（`observe_window_activation`）；还挂着没答复的 NEW 且它那行还在时，再离开不重记（orca `leaving`）。
- 回来后**下一帧**再决定滚不滚：只有离开前贴底跟随、回来后还没按过鼠标 / 键盘的，才把它滚到视口顶。
- 样式：左侧「NEW」11px 半粗大写 + 右侧 1px 50% 细线，unread 色，300ms 淡入，不接点击。输入或发送后消失（原有）。
- 回来时没有新行就不留锚点（以前会留着，之后在看着的时候新内容一到反而冒出 NEW）。

### 4. 重启后激活的 GUI 会话页签（E2E 记档）

- 根因：布局叶子只落了 pane 列表，没落激活的那个，还原时一律取第一个。`SavedSplitNode::Leaf` 加 `activePaneIndex`
  （只在不是第一个时写；旧版本不认识这个键、读时忽略）；还原时按原 pane 对位（前面有 pane 没能还原也不会错位）。

### 5. 回合改动汇总卡列出项目外文件（E2E 记档，核对后保持）

- orca `nativeChatTurnDiffs` 按编辑类工具调用聚合、不按工作区过滤，项目外的文件在卡里显示完整路径
  （`getRelativePathInsideRoot(...) ?? file.path`）。我们的口径一致（`diff_file_dir_label`），不改。

### 6. 文件路径链接（R3#36、R3#37）

- 纯逻辑 `mt-app-core::agent_session::message_links`：`split_line_col_suffix`、`classify_message_link`（网址 / 我们自己的
  `mt-file://…#行:列` / `file:` / 相对与绝对路径目标，含 `#L12`、`#L12C3`、`#L12-L20`，相对路径按会话 cwd 解析并折叠 `..`）。
- 路径链接保留行列号，点击跳到那一行；存在性校验认目录；每个回合结束清掉「不存在」的记录重查（本回合新建的文件也会变成
  链接）；定稿的推理正文同样识别（查找仍按原文）。
- 点击：Shift+点击用系统默认程序打开；目录在文件树里定位（项目外交给文件管理器）；解析不了 toast
  「无法在当前工作区里解析 {path}」，文件不存在 toast「找不到文件：{path}」。Markdown 里的相对路径 / `file:` 链接点了同样能开。
- 工作目录之外的网络共享路径（UNC）不去 stat（Windows 上会发起 SMB 连接、交出 NTLM 凭据）。

### 7. 图片（R3#20、R3#21、R3#22、R2#24 / R3#23 第一阶段）

- 纯逻辑 `mt-app-core::agent_session::message_images`：定稿回复里**独占一行**的图片（`![alt](src)`、`[![alt](src)](href)`，
  一行可并排几张）切成单独的段；来源分类（本地 / https / http / 不支持），工作目录之外的 UNC 路径不自动读。
- 本地 / 工作区图片：最大高 384px、6px 圆角、细描边、点开查看器；套了网址的点开网址；读不出来时退成「图片图标 + 名字」。
  行内夹在文字里的图片照旧退 alt 文字（整段仍走 `sanitize_session_markdown`）。
- 网络图片闸卡（orca `NativeChatRemoteImageGate`）：图片图标 + alt + 等宽主机名，https「Load image」、http 只给
  「Open in browser」，复制地址（✓「已复制地址」1.5s）；点过的地址进程内记住，之后自动显示。字节走进程级
  `PreviewHttpClient`（10s 超时、32MB 上限）。
- 查看器：旧的 720×540 预览卡换成 `ImageLightbox`（滚轮 / 捏合缩放、拖动、适应窗口、原始大小、+/-/0/1 快捷键），新增
  画廊（←/→、工具栏「‹ n / total ›」，到头不绕回）、「复制图片」（复制成 PNG，toast「已复制为 PNG」）、「下载」（选位置；
  本地原文件原样拷贝，其余存 PNG）。文件预览里的同一个浮层不开这两项，←/→ 照旧不归它管。
- 消息缩略图：80px 方形 cover、6px 圆角、悬停描边提亮，点开同一条消息里的图片画廊；输入框附件、图片胶囊同样进查看器。

### 8. Mermaid（R3#40）

- 定稿回复里闭合的 ```mermaid 围栏单独成段，复用文件预览的 `MermaidAsset`（后台排版 + 栅格化、按配色缓存；画布底色贴
  聊天画布）；画好之前显示源码，画不出来显示源码并补一行原因；画好后点开进查看器。流式中不渲染。

## 部分完成

- **R3#37 链接操作菜单**：没做「Open / Open with default app / Reveal / Copy path」菜单与「按终端链接设置决定直接打开还是先出
  菜单」；`.md` 打开渲染预览、`.html` 应用内浏览器也没区分（一律在文件页打开；mini-term 没有应用内浏览器）。Shift+点击、
  目录、失败 toast 已做。
- **R3#22**：丢失图片的标签仍是原来的文件卡（「IMAGE」胶囊），没有改成 orca 的「图片图标 + 文件名」/「Pasted image」。
- **R3#20**：`renderImages=false` 退成链接的开关没做（我们没有这个设置）；流式中的图片不切段（定稿后才显示成图）。

## 未做及原因

- **R5#30 历史窗口与回到实时**：要在 manager 里按 seq 取一段只读窗口、视图维护「回到实时」状态，且是 rail / 查找 / 子代理
  跳全史的前置；本批时间给了 Fork / 分页 / 图片 / 链接，没开工。建议下一批单独做（服务层分页接口 + 视图状态机）。
- **R3#23 第二阶段：批注（Annotate / Notes 面板 / Shift+C / 写回输入框）**：orca 约 4000 行，需要在查看器上做打钉 / 框选、
  右侧 Notes 面板与输入框联动，留给专门一批。
- **R3#46 助手回复里的图片块**：模型里 `AssistantText` 只有 markdown，需驱动把 Codex `imageGeneration` / Claude image content
  转成新的图片条目，属驱动层改动，未做。
- **历史回到底部后裁剪**（R5#21 可选项）：没做，已加载的更早历史常驻内存。

## 有意偏离 orca

- 历史自动预取按「顶行下标 ≤ 4」而不是距顶 600px：gpui 列表没测过的行按 0 高，像素距离在重启后被低估（见上）。
- 加载条在文档流里、固定 32px（orca 是流外 40px 绝对定位哨兵）：gpui 虚拟列表里叠加层要跟随首行位置，固定高度的行内条
  已经做到「换状态不顶动正文」。
- 只有独占一行的图片画成图，行内图片仍是 alt 文字（gpui-base 的行内图片没有最大高 / 点击放大，且正文清洗是安全边界）。
- Mermaid / 图片只在定稿后切段渲染（流式中显示源码 / alt），避免流式淡入期间换结构。
- 键盘 PageUp 一步拆成多帧（每帧 ≤399px），视觉上是两三帧走完一页。

## GPUI 限制

- `ListState::scroll_by` / `scroll_px_offset_for_scrollbar` 都按已测高度之和算，未测行按 0 或旧估算 —— 像素口径的距顶判定与
  一次跨大段的滚动都不可靠（本批用分帧滚动绕开）。
- 文本选择不跨段：切成「文字 / 图片 / Mermaid」段的回复，每段一个 TextView，选区不能跨段拖。

## 提交

| 提交 | 内容 |
|------|------|
| `919110e2` | Fork（从这条回复分叉）：服务层 fork_session、原生 / portable、checkpoint 复制、Forked from 分隔线、`/fork` |
| `35b5a342` | 历史分页加载条、PageUp 分帧、NEW 分隔线、重启还原激活页签 |
| `9c7e7d8f` | 文件路径链接：行列号、目录、推理正文、Markdown 相对 / `file:` 链接、Shift+点击、失败 toast |
| `7c66fe3b` | 正文图片、网络图片闸卡、图片查看器画廊 / 复制 / 下载、缩略图 |
| `266353ba` | Mermaid 围栏渲染 |
| （本文件所在提交） | clippy 两处、进度文档 |

## 验证数字（本批收尾）

- `cargo test -p mt-app-core`：581 通过。
- `cargo test -p mt-service`：单测 213；`agent_session_smoke` 18 通过 / 1 忽略；`headless_service_smoke` 2；
  `agent_session_real_e2e` 5 忽略（要真 CLI）。
- `cargo test -p mt-i18n`：7 + 12 + 3 + 3 通过；`EXPECTED_ENTRIES_PER_LANG` = 2614。
- `cargo test -p mt-app`：1359 通过 / 4 忽略（这次 `file_tree` 冲突弹窗那条偶发用例没有失败）。
- `cargo test -p mt-config` 100、`-p mt-layout` 11、`-p mt-project checkpoint` 8 通过。
- `cargo clippy -p mt-app --all-targets 2>&1 | grep -c "^warning"`：103（与基线持平）。
- `cargo build -p mt-app`：通过（唯一警告是基线的 `project_rows` 未使用）。

## 给 E2E 的验收清单

Fork
1. 完成一个 Claude 回合 → 回复操作行出现 Fork 钮（tooltip 写「整条回复到回合结束」）；点 → 新页签「分叉 · 原名」打开，
   时间线是到该回合为止的历史，其后有「Forked from › 原名」分隔线；点分隔线回到源会话（源会话关掉后点 → 从库里重新打开）。
2. 在分叉里发消息：Claude 能接着上下文回答（原生 `--fork-session`）；源会话不受影响。Codex 同样（`thread/fork`）。
3. agy 分叉：第一条消息后时间线出现「agy 已收到分叉前的对话作为上下文。」，agent 能引用之前的内容。
4. `/fork`：空闲时分叉最新回复；运行中分叉最近一个已结束的回复；没有回复时提示「还没有可以分叉的回复」。
5. `/clear` 之前的回复没有 Fork 钮；回合进行中的回复没有。
6. 重启后分叉会话的分隔线、名字前缀还在；在分叉里「回到此处」仍能回滚文件（checkpoint 已复制）。

历史与滚动
7. 一个很长的会话（>300 行）重启后打开：在底部按一次 PageUp，正好上翻约 7/8 屏（不再跳过一屏以上）。
8. 往上滚到接近顶部：自动加载更早一页，视口不跳；顶部 200ms 后才出淡色「Loading earlier messages…」，快的话看不到。
9. 断网 / 删库模拟失败：顶部红字「Couldn't load earlier messages.」+「Retry」，点 Retry 重新加载；失败后不再自动加载，
   出「Load earlier messages」按钮。
10. 一直滚到最顶并停在加载条上时触发加载：原来最上面那条消息停在视口顶，不被推下去。

NEW 分隔线
11. 在会话 A 跟随到底，切到别的页签让 A 有新回复，切回：NEW 出现在第一条新消息之前、并滚到视口顶；样式是左侧 NEW +
    右侧细线、淡入。
12. 切到别的应用（窗口失去激活），等 A 有新回复，再切回：同样出现 NEW；若是点 A 的正文把窗口唤回来的，不滚动。
13. 离开前不在底部（往上翻着看）：回来只画 NEW、不滚动。离开时 agent 正在写的那条回复回来时变长了：NEW 画在那条之前。
14. 在输入框打字或发送：NEW 消失。离开期间没有新消息：不出现 NEW，之后在看着时新消息到来也不冒 NEW。

页签还原
15. 同一叶子里开三个 GUI 会话页签，激活第二个，退出重启：激活的是第二个。

文件路径链接
16. 回复里写 `src/main.rs:42:5`：点 → 文件页打开并定位到 42 行；Shift+点 → 系统默认程序打开。
17. 回复里写一个目录 `crates/mt-app/`：成为链接，点 → 文件树定位到该目录。
18. 回合里 agent 新建文件并在回复里提到它：回合结束后它变成链接。推理（Thinking）展开后里面的路径同样可点。
19. Markdown 链接 `[说明](docs/a.md#L3)`、`[x](file:///D:/x/a.txt)`：点能打开；指向不存在的文件 → toast「找不到文件：…」。

图片 / Mermaid
20. 回复里独占一行的 `![shot](out/a.png)`（本地文件）：显示成图（最高 384px、圆角描边），点开查看器；同一行 / 相邻行多张时
    查看器顶部「‹ 1 / 3 ›」，←/→ 切换；「复制图片」后粘到画图板是 PNG，toast「已复制为 PNG」；「下载」弹保存框。
21. `![](https://…/x.png)`：先显示闸卡（主机名、Load image、复制地址），点 Load image 后显示图片；关掉会话再打开同一地址
    自动显示（同一进程内）。`http://` 的只给「在浏览器中打开」。
22. 行内 `文字 ![x](a.png) 文字`：仍是 alt 文字。`![x](\\\\some-host\\share\\a.png)` 不显示成图、不触发网络访问。
23. 用户消息里的图片缩略图 80px 方形，悬停描边变亮，点开进画廊；输入框里的图片附件、图片胶囊点开同样进查看器。
24. 回复里 ```mermaid 围栏：流式中显示源码，定稿后变成图；写错的图表显示源码 + 一行原因；点图放大。

## B5 E2E 修复

隐藏桌面 E2E 报出的 15 项。每项都有经真实事件分发（点击 / `simulate_keystrokes` / 页签切换 / 窗口失活）的 gpui 视图用例或
服务层用例，新用例在改动前都复现得出原症状（临时还原旧代码跑过：失败点与 E2E 描述一致）。视图用例集中在
`crates/mt-app/src/agent_session/b5_e2e_fix_tests.rs`。

已修

- **P0 点图片即崩**（`chat_images.rs` `open_media_viewer` / `navigate_media_viewer` / `poll_pending_media`）：点击回调里
  调 `window.use_asset`，它要求处在 prepaint / paint 阶段，debug 断言直接中止进程。改成事件里只用 `cx.fetch_asset`，
  没解码完就记下待开项，render 里 `use_asset` 轮询，好了再 `defer_in` 回事件上下文打开。回复里的图、输入框附件缩略图、
  查看器里 ←/→ 翻页三条路都覆盖。
- **#5 同一行多张图被拉到行高**：图片框 `flex_none`，组容器 `items_start`（宽图 240×60 量出来是 60px 高）。
- **#1 `/clear` 之前的回复还有 Fork 钮**（`mt-app-core` `fork.rs` `turn_clears_context`）：Claude CLI 2.1.x 执行 `/clear`
  不发 ContextCleared 通知，分叉下限只认通知就失效了。Claude 回合的用户消息本身是 `/clear` / `/reset` / `/new` 也算清空。
- **#2 重启后 PageUp 只走约 437px**（`scroller.rs` `awaiting_layout`）：按键当场走了第一步，紧接着那次 render 在排版前又走
  一步，越过没测过的行按 0 高落点。帧外走过一步后下一次 render 只排版不走。
- **#3 NEW 分隔线不出现**（`new_rows.rs` 重写 + `mod.rs` `note_reader_pressed`）：
  - 以前按「离开时最后一行」定锚，回合结束后工作过程折叠，那一行（工具之间的过程话）不再画，锚丢了就整个不画。
    改成记离开时已读的行 key 集合，回来后第一条不在集合里（或在写的那条变长了）的行前画 NEW。
  - 窗口失活记下的离开，隐藏桌面上窗口永远报不回激活：在会话里按下（键盘或鼠标）就算回来了，出 NEW、不滚。
    页签切换那条路不依赖窗口激活。
- **#4 相对 / `file:` Markdown 链接被剥成纯文本**（`sanitize.rs` `LinkPolicy::Session` / `session_local_link_allowed`）：
  - 只在会话正文放行本地路径与本机 `file:`，远程文档预览照旧只放网址。
  - 网络共享（`\\host`、`//host`、`file://host`，含 `%5c` / `%2f` 编码）与其它协议一律不放行。
  - 点击走原有的会话路径链接逻辑；工作目录外的网络路径点击时也不 stat、直接提示找不到（`message_rows.rs`）。
- **#6 `a.rs:42:5` 光标停在第 1 列**（`reveal.rs` `LineTarget::with_column`）：列号一路带到编辑器摆光标。
- **#7 窄面板模型弹层左侧被裁**（`composer.rs`）：去掉 200px 宽度下限，改 `max_w_full` 夹在输入列内；宽面板仍是 384px。
- **#8 200×220 空态标题压到 `>_`**（`mod.rs` `render_chat_placeholder`）：左右内边距至少让出顶栏两枚按钮的宽度。
- **#9 切回手动后完全访问警告还挂着、「重试」语义不明**：
  - 回退警告改成带类别（`NoticeKind::PermissionFallback`）的普通警告行，不带「重试」：重试的是回合，与切档无关。
  - 之后改选非完全访问的档时（`manager.rs` `set_permission_mode`）同时作废「下次以完全访问启动」的意图，并把还挂着的
    回退警告就地改成一行说明（`DriverEvent::PermissionFallbackSettled`，新文案 `modeFullAccessWithdrawn`）。
- **#10 agy 分叉后首条消息一直「排队中」**（`reducer.rs` `Initialized`）：分叉 / 新建后后台握手期间状态是「连接中」，
  这时发的消息进了队，而队列只在回合结束时冲刷。连上（Initialized 把状态改成空闲）时队列没暂停就冲刷；重启还原的
  暂停队列不动。服务层冒烟用例（`agent_session_smoke.rs`）用指向不存在路径的 agy，不会拉起真 agy。
- **#11 没有回复时 `/fork` 不在菜单里、Enter 选中模糊命中的技能**：`/fork` 照列（orca 口径：宿主与 agent 能分叉就列，
  不看有没有回复），没有可分叉的回复时执行提示「还没有可以分叉的回复」。
- **#12 `/effort high` 在强度目录为空时报「可选：」加空列表**：一档都没有时提示「当前模型没有可选的推理强度」
  （新文案 `hostEffortNoLevels`，与输入框没有档位就不出强度控件一致，orca「No effort levels」）。
- **#13 `tab_order` 撞号（分叉与另一会话同为 17）**（`manager.rs` `next_tab_order`、`store.rs` `renumber_tab_orders`）：
  - 以前按「本项目已开页签最大号 + 1」现算，有两处会撞号：分叉在后台线程先取号、做完 git / 落库才插进会话表；
    重启只在内存里重编号，库里还是旧号。
  - 改成进程内原子单调计数器，并把启动时重编的号回写库里（值没变的行不写）。
  - 服务层单测覆盖两件事：库里旧号 17/18 重启后不撞号、下次启动顺序不变；8 线程并发取号不重复。

按 orca 口径不改

- **#14 带图片附件时空输入按 ↑ 不取回历史**：orca `use-native-chat-composer-keydown.ts` 明写「attachments make the
  composer non-empty」，有附件时 ↑ / ↓ 都不翻历史（取回会把附件晾在一边）。现状本来就是这样，E2E 的预期与 orca 不符。
  顺手补齐 ↓ 同样看附件（以前只有 ↑ 看），并加用例钉住：带附件 ↑ 不取回、附件还在；去掉附件后 ↑ 照常取回。

i18n：`modeFullAccessWithdrawn`、`hostEffortNoLevels`（+2），`EXPECTED_ENTRIES_PER_LANG` 2654 → 2656。

验证（提交 `e3dffdbd`）

- `cargo test -p mt-app-core`：610 通过。
- `cargo test -p mt-service`：单测 219；`agent_session_smoke` 20 通过 / 1 忽略；`headless_service_smoke` 2；
  `agent_session_real_e2e` 5 忽略（要真 CLI）。
- `cargo test -p mt-i18n`：7 + 12 + 3 + 3 通过。
- `cargo test -p mt-app`：1383 通过 / 4 忽略（`b5_e2e_fix_tests` 11 条）。
- `cargo clippy -p mt-app --all-targets 2>&1 | grep -c "^warning"`：103（与基线持平，改动文件里没有新增）。
- 原会话正文清洗用例 `html_block_type_1到5…` 改为按各自放行口径核对不动点：会话正文里 HTML 块后的
  `[local](file:///etc/passwd)` 现在保留成链接（#4 的本意，点了才按路径打开），远程文档仍一个活动结构都不留。
