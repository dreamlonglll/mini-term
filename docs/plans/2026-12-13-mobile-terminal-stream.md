# 移动端终端视图改为字节流 + 手机端模拟器（issue #116）

状态：设计定稿，实施中。分支 `feat/mobile-terminal-stream`（worktree `D:\Git\mini-term-stream`）。

## 1. 背景与目标

issue #116：手机端「终端」视图上滑看不到对话历史。原因是桌面端只推「当前屏 + 最多 120 行回滚」的整屏快照（`crates/mt-service/src/relay.rs` 的 `MOBILE_TERMINAL_HISTORY_LINES`），alt screen 时回滚为 0（`crates/mt-terminal/src/screen.rs` 的 `screen_snapshot`），每帧整份推，忙时每秒最多 5 次（`crates/mt-relay/src/relay.rs` 的 `TerminalPacer`）。

参考 pingdotgg/t3code（HEAD 013c6dd9）的手机端终端：服务端转发 PTY 原始字节，手机端自带模拟器（Ghostty），连上时回放最近一段历史，之后只推增量，断线按序号续传。调研见 ai-memory `decisions/t3code-mobile-terminal.md`。

本次目标（用户拍板 2026-12-13）：

- **原生 App（Flutter）改成「桌面端推字节流、手机端自己跑模拟器」**：连上时拿到最近 3000 行回滚，之后增量追加；滚动在手机本地进行，语义与桌面端一致（往上翻时新输出不把视口顶走）。
- **PWA 不改终端实现**，继续走现有整屏快照路径；另加「跳转到 App」的引导（第 10 节），把用户往 App 推。
- **兼容**：旧版 App、PWA、旧版中转、旧版桌面一律继续走整屏快照路径（`SubscribeTerminal` / `TerminalScreen` 原样保留，一行不删）。新路径靠能力位开启（第 5.1 节）。

## 2. 总体数据流

```
PTY 字节 → OutputSink::deliver → TerminalEmulator::advance
             └─ 过滤（kitty / OSC52 DCS / OSC7501 扫描）→ [term 锁内] 镜像接入点：记日志 + seq → feed(vte)
mt-relay 流任务：快照（Reset）→ 按 seq 读日志合批（Data）→ 流控（Ack 窗口）→ outbound
中转：按 terminal_subscriptions 门控转发（新消息类型）
手机 Rust 核心：mt_terminal::TerminalEmulator（同一份代码）← Reset/Data；本地滚动；视口 API → Dart
Flutter：按视口渲染（原屏 / 重排），手势滚动；alt screen 下把滑动转发给桌面端
```

关键决定：**手机端直接复用 `crates/mt-terminal`**（依赖只有 alacritty_terminal / parking_lot / unicode-* / image(png) / base64 / memchr，均为纯 Rust），两端解析器、`WidthOverride` 的 emoji 簇宽度规则完全一致，避免「模拟器实现不同 → 光标错位」这类分叉。

## 3. 桌面端 mt-terminal：镜像流（新模块 `mirror`）

### 3.1 接入点与序号

- 接入点在 `TerminalEmulator::advance` 里、**持 term 锁**、调 `self.feed(&mut term, bytes)` 之前（`crates/mt-terminal/src/lib.rs` 的 `advance`）。记的是**过滤之后**、真正喂给 vte 的字节：kitty 图片 payload 与 tmux 包裹的 OSC 52 已被摘掉，和桌面端解析器看到的一致。
- `seq: u64` = 喂给 vte 的累计字节数（含未开日志时），在 term 锁内推进，持锁读到的 seq 与 grid 状态严格对应。
- 所有走 `advance` 的字节都算，包括 `TerminalSession::show` 写进去的提示行（它们本来就进了 grid）。

### 3.2 日志

- **只在有订阅者时记**（引用计数 `acquire` / `release`；释放后保留 60s 宽限期再丢日志，供手机短暂断线后续传）。没有订阅者时开销仅为 seq 自增与 3.6 的边界跟踪。
- 环形缓冲，容量 `MIRROR_LOG_CAPACITY = 4 MiB`；`read(from_seq, max_bytes)` 返回字节或 `Gap`（`from_seq` 已被挤出日志或早于开日志时刻）。
- 日志里**剔除 OSC 52（剪贴板）序列**：它不改 grid，原样转发会把程序复制的内容（可能是密码）送到手机。剔除后两端 grid 不受影响。跨批次切开的 OSC 52 由 3.6 的跟踪器处理。剔除后的字节数与 seq 的关系：seq 计的是喂给 vte 的字节；日志按「seq 区间 → 实际记录的字节」存，读出的 Data 消息 `seq` 是区间起点，手机端 cursor 按 seq 区间推进，而不是按收到的字节数推进（协议里 Data 带 `seq` 与 `end_seq`，见 5.2）。
- 日志里同时记**标记**：同步块被宿主定时器强制释放（`release_expired_sync` 返回 `Released`）时，在当前 seq 处记一个 `SyncRelease` 标记；读日志时数据在标记处切开，Data 消息带 `sync_release: true`，手机端应用完这段字节后调同样的释放。手机端**不**自己跑同步块超时定时器，保证两端在同一个字节位置释放。

### 3.3 代号 epoch

`epoch: u64` 表示「手机端当前状态还能否靠增量字节追平」。以下事件 epoch 换新值，流任务据此重发快照（Reset）：

- `resize`（尺寸真变了：列变化会 reflow，行变大时 `grow_lines` 会把回滚行拉回屏幕）；
- `set_scrollback`（真改了回滚行数）；
- `begin_takeover` / `end_takeover`（SSH 接管直接改 grid，不产生字节）；
- 快照是在 alt screen 中取的（手机端拿不到主屏内容，见 3.4），之后主屏切回（跟踪 `ALT_SCREEN` 位由 1 变 0）；
- 其它绕过 `advance` 改 grid 内容的入口（实施时全仓排查 `with_term_mut` / `term().lock()` 的写操作；目前已知只有选择区、`scroll_display`、kitty 行锚这类不改文本的写，不需要换代）。

epoch 取值：进程内全局原子计数，初值为进程启动时的随机数左移 32 位，保证换 PTY（新模拟器）与桌面端重启后不会与手机端缓存的旧值撞上。

### 3.4 快照（Reset 的内容）

`snapshot(max_history_lines) -> Result<MirrorSnapshot { epoch, seq, cols, rows, data: Vec<u8> }, NotReady>`：在 term 锁内，从 grid 生成一串 VT 字节，喂给同尺寸的全新 `TerminalEmulator` 后得到与桌面端一致的状态。

**前提**（任何一条不满足返回 `NotReady`，调用方 ≤50ms 后重试）：
1. 没有同步块在攒（`parser.sync_deadline().is_none()`）——vte 的同步缓冲拿不到内容；
2. 3.6 的跟踪器处于空闲态（不在转义序列 / OSC / DCS / UTF-8 多字节中间）；
3. `WidthOverride` 的 `Scratch` 里没有跨批次的未完成拼簇暂存。

**要重建的内容**：
- 主屏回滚最后 `max_history_lines` 行 + 主屏全部行：逐行输出带 SGR 的文本；软换行的行写满列宽让自动换行接上（保持 `WRAPLINE`），硬换行用 `\r\n`；宽字符、宽字符行尾占位（`LEADING_WIDE_CHAR_SPACER`）、行尾带背景色的空格都要保留。
- SGR：前景 / 背景（命名色、256 色、真彩色）、粗体、暗淡、斜体、下划线各变体及下划线颜色、反显、隐藏、删除线。超链接（OSC 8）可选，私有 scheme 的 kitty 行锚**不要**带过去。
- 当前处在 alt screen 时：只重建 alt 屏（`CSI ?1049h` 后输出 alt 屏内容）。alacritty 不提供读取非活动 grid 的接口，`swap_alt` 会清空 alt 屏，**不能用**；主屏内容缺失由 3.3 的「切回主屏换代」补救。
- 光标位置、`input_needs_wrap`（行尾待换行态）、可见性、光标样式；保存的光标（DECSC）；滚动区域（取 `Scratch::scroll_region`）；模式位：原点模式、自动换行、插入模式、应用光标键、应用小键盘、括号粘贴、鼠标模式、焦点事件、alternate scroll 等（凡 `TermMode` 里有且能用序列设置的都带上）；当前 SGR 模板（`cursor.template`，后续字节依赖它）；字符集（`cursor.charsets` 与 SO/SI 激活态）。
- 已知不重建（记入限制）：自定义制表位、标题栈、kitty 键盘协议栈、程序通过 OSC 4/10/11 改的调色板（手机端用自己的主题色）。

**正确性靠往返测试守**：桌面端用各种字节序列把模拟器 A 推到某个状态 → `snapshot` → 喂给新模拟器 B → 逐格比较（字符、零宽字符、标志位、前景、背景、下划线色）、比较光标位置与 `input_needs_wrap`、模式位、滚动区域、保存的光标；再给 A、B 喂同一段后续字节，再比一次（验证「快照 + 增量」与桌面端一致）。

### 3.5 屏幕摘要 digest

`screen_digest(&term) -> u64`：可视区（不含回滚）逐行文本（裁行尾空格、跳过宽字符占位）+ 光标位置的 FNV-1a 64。放在 mt-terminal，两端同一份代码。用于发现分叉（第 6、7 节）。

### 3.6 VT 边界跟踪器

vte 不提供「解析器此刻是否空闲」的查询，需要自己维护一个轻量状态机（常开，跟 OSC7501 扫描同量级的开销），按 VT500 解析器的状态转移判断：ground / escape / CSI / OSC 串 / DCS 串 / SOS-PM-APC 串，以及 UTF-8 多字节延续。要点：CAN(0x18)、SUB(0x1A) 任意状态回 ground，ESC 任意状态进 escape（串状态里 ESC 后跟 `\` 是 ST）。跟踪器同时负责从日志里剔除 OSC 52（识别 `OSC 52 ;` 前缀，整段串不记日志，跨批次也能接上）。必须与 vte 0.15 的实际行为对齐（看 `vte-0.15.0/src/lib.rs` 的状态表），并用「同一段字节逐字节喂 vte 与跟踪器」的对照测试守住。

### 3.7 alt screen 滑动转发的编码

手机端在 alt screen 里上下滑动时，由桌面端把它编码成按键写进 PTY（桌面端持有权威的模式位）：开了鼠标上报 → 滚轮上报；否则 alt screen 且开了 alternate scroll（DECSET 1007）→ ↑/↓（按 APP_CURSOR 选 `ESC O A` 或 `ESC [ A`）；否则忽略。现有编码在 `crates/mt-ui/src/terminal/mouse.rs`（`mouse_report_bytes` / `mouse_reporting_active`）与 `crates/mt-ui/src/terminal/element/mouse.rs` 的滚轮分支；mt-service 不能依赖 mt-ui，把需要的纯函数**下沉到 mt-terminal**，mt-ui 原路径再导出，行为不变。

## 4. 桌面端 mt-service / mt-relay

### 4.1 RelayHost 接口（`crates/mt-relay/src/host.rs`，mt-service 的 `HostImpl` 实现）

新增（名字可调整，语义照此）：
- `terminal_stream_acquire(pty_id) -> bool` / `terminal_stream_release(pty_id)`：开 / 关日志（3.2 的引用计数）。
- `terminal_stream_snapshot(pty_id, max_history_lines) -> Option<Result<HostStreamSnapshot, NotReady>>`。
- `terminal_stream_read(pty_id, epoch, from_seq, max_bytes) -> HostStreamRead`：`Data { seq, end_seq, bytes, sync_release }` / `UpToDate` / `NeedReset`（epoch 不符或 Gap）。
- `terminal_stream_digest(pty_id) -> Option<(epoch, seq, digest)>`。
- `terminal_scroll(pty_id, lines) -> Result<(), CommandFailReason>`：按 3.7 编码写 PTY。

### 4.2 流任务（每个订阅流式终端的 pane 一个，与旧 `terminal_screen_task` 并列）

- 订阅：`SubscribeTerminalStream { pane_id, resume }`。resume 的 epoch 与当前一致且日志能从 resume.seq 读 → 直接发 Data；否则发 Reset。
- 节拍：有新字节时按 `STREAM_BATCH_INTERVAL = 50ms` 合批，单条 Data 原始字节不超过 `STREAM_MAX_CHUNK = 64 KiB`；移动端刚有操作（按键 / 指令 / 滑动）时 kick 立即读一轮。
- **流控**：中转到手机的连接每条最多排队 256 帧，排满直接断开（`relay-server/server/src/lib.rs` 的 `ConnSlot::send`），所以必须限流。未确认的原始字节不超过 `STREAM_WINDOW = 512 KiB`，未确认的消息不超过 `STREAM_MAX_INFLIGHT_MSGS = 32` 条；窗口满就等 Ack。
- 落后太多（读到 Gap，即日志 4 MiB 已经把没发的部分挤掉）或 epoch 变了：等在途消息被确认完（最多等 2s）后发 Reset。epoch 连续变化（拖动分隔条时的连续 resize）时，最后一次变化后静默 200ms 再取快照。
- 快照 `NotReady` 时 50ms 后重试，不发半截状态。
- 安静期（≥500ms 没有新字节、在途已确认完）发一次 `TerminalStreamDigest`，之后到下次有新字节前不重复发。
- pane 的 PTY 换了（重连）：按新模拟器发 Reset。pane 消失：沿用现有 `PaneClosed` 流程。
- 退订：`UnsubscribeTerminal`（与旧路径共用，中转在手机断线时代发的也是它）同时停旧快照任务与流任务，调 `terminal_stream_release`。
- 能力位：`SessionsSnapshot.supports_terminal_stream = true`（与现有 `supports_terminal_view` 同处设置，`crates/mt-relay/src/relay.rs` 约 1248 行）。
- `TerminalScroll { pane_id, command_id, lines }`：按 4.1 写 PTY，回 `CommandReceipt`（失败原因沿用 `CommandFailReason`），并 kick 流任务。

## 5. 协议（`relay-server/protocol/src/lib.rs`，v2 内增量，不升版本号）

### 5.1 能力位

`DesktopToRelay::SessionsSnapshot` 与 `RelayToMobile::SessionsSnapshot` 各加 `supports_terminal_stream: bool`（`#[serde(default, skip_serializing_if = "std::ops::Not::not")]`，写法同 `supports_attachments`）。旧中转转发快照时丢掉这个字段 → 手机看到 false → 走旧路径。所以能力位天然是「桌面端新 ∧ 中转新」。

### 5.2 新消息（字段 camelCase，与现有一致）

公共类型：`TerminalStreamCursor { epoch: u64, seq: u64 }`。字节用标准 base64 放在 JSON 字符串里。

手机 → 中转（`MobileToRelay`），中转 → 桌面（`RelayToDesktop`）同名同字段：
- `SubscribeTerminalStream { pane_id, resume: Option<TerminalStreamCursor> }`
- `TerminalStreamAck { pane_id, epoch, seq }`：手机已应用到 seq。
- `TerminalScroll { pane_id, command_id, lines: i32 }`：负数向上。

桌面 → 中转（`DesktopToRelay`），中转 → 手机（`RelayToMobile`）同名同字段：
- `TerminalStreamReset { pane_id, epoch, seq, cols: u16, rows: u16, data }`：`seq` 是快照对应的流位置，之后的 Data 从这里接。
- `TerminalStreamData { pane_id, epoch, seq, end_seq, data, sync_release: bool }`：`[seq, end_seq)` 是这段覆盖的流区间（因为剔除了 OSC 52，`end_seq - seq` 可能大于字节数）；`sync_release` 为真表示应用完后释放同步块。
- `TerminalStreamDigest { pane_id, epoch, seq, digest: String }`（digest 为 16 位十六进制）。

退订沿用 `UnsubscribeTerminal`。按键沿用 `SendTerminalKey`。

`mobile/src/protocol.ts`（PWA 的手写镜像）只补能力位与新类型的类型定义，PWA 不使用它们（AGENTS.md 要求两侧字段同步维护）。

### 5.3 中转（`relay-server/server`）

- `SubscribeTerminalStream`：与 `SubscribeTerminal` 一样写 `terminal_subscriptions` 再转发桌面；`TerminalStreamAck` / `TerminalScroll` 直接转发（`TerminalScroll` 桌面离线时走 `reject_command_offline`，同 `SendTerminalKey`）。
- `TerminalStreamReset` / `Data` / `Digest`：与 `TerminalScreen` 一样，pane 在 `terminal_subscriptions` 里才转给手机，不缓存。
- 断线清理、`PaneClosed` 沿用现有逻辑（`drop_subscriptions` 代发的 `UnsubscribeTerminal` 桌面端会同时停两种任务）。
- 测试照 `server/tests/mirror_routing.rs` 的终端用例补：订阅门控、Ack / Scroll 转发、离线拒绝、断线代发退订。

## 6. 手机端 Rust 核心（`mobile-app/rust`）

- 依赖：`mt-terminal = { path = "../../crates/mt-terminal" }`（跨工作区路径依赖，写法同 mt-relay 依赖 relay-server/protocol；mt-terminal 用了 `workspace = true` 继承字段，确认能编；确认 Android / iOS 目标能编，至少 `cargo check --target aarch64-linux-android` 在有 NDK 时能过，没有 NDK 就记录未验证）。
- 能力位：`UiState` 加 `supports_terminal_stream`。切到终端视图时：支持 → 发 `SubscribeTerminalStream`；不支持 → 旧的 `SubscribeTerminal`，旧状态与旧渲染全保留。重连后补订阅时带上 `resume`（当前 epoch + cursor）。
- 只给**当前打开的镜像 pane** 持一个模拟器（`TerminalEmulator`，尺寸取 Reset 的 cols×rows，回滚上限 `PHONE_SCROLLBACK = 5000`，不开 kitty、不开 win32-input）。切 pane、退出终端视图、关镜像时丢掉。
- 应用规则：
  - Reset：新建模拟器、`advance(data)`、记 epoch 与 cursor = seq，视口回到底部。
  - Data：epoch 不符丢弃；`end_seq <= cursor` 重复丢弃；`seq > cursor` 有缺口 → 带 resume 重新订阅（桌面端会回 Reset 或补发）；`seq <= cursor < end_seq` 时按区间应用（因为 OSC 52 被剔除，区间不能按字节切；实现上 Data 不会部分重叠，出现就当缺口处理），然后按 `sync_release` 释放同步块，cursor = end_seq。
  - Ack：自上次确认起累计 ≥ 64 KiB 或 ≥ 200ms 有未确认数据时发 `TerminalStreamAck`。
  - Digest：epoch 与 cursor 都对得上时计算本地 `screen_digest` 比较，不一致 → 不带 resume 重新订阅，强制拿新快照；5s 内最多一次，并记日志。
- 模拟器事件（PtyWrite、剪贴板、标题等）一律丢弃，**手机端绝不往任何地方回写字节**。
- 滚动语义用 alacritty 原生的 `display_offset`（往上翻时新输出到来自动把 offset 加上去，视口内容不动；在底部时跟随输出），与桌面端一致。
- 对 Dart 的接口（flutter_rust_bridge，同步函数用 `#[frb(sync)]`，从 actor 之外的共享 `Arc<Mutex<..>>` 读）：
  - `terminal_viewport(max_rows) -> Option<UiTerminalViewport>`：以当前视口底行为准，往上取至多 `max_rows` 行（不足就到回滚顶），带 cols、rows、history_size、display_offset、alt_screen、光标（在返回行里的位置；不可见或不在范围内为空）、generation。行与 span 的颜色编码沿用现有 `UiTerminalLine` / `UiTerminalSpan`（`ansi:N` / `#rrggbb`，默认色省略），转换代码复用 `crates/mt-terminal/src/screen.rs` 里 `screen_snapshot` 的逐行逻辑（抽成公用函数）。
  - `terminal_scroll(lines)`（正数向上）、`terminal_scroll_to_bottom()`。
  - `terminal_text(reflow: bool) -> String`：整个缓冲（回滚 + 屏幕）的纯文本，给复制面板用。
  - 变化通知：**不要**每条 Data 都推整份 `UiState`。单独一条轻量流（如 `subscribe_terminal_ticks(StreamSink<u64>)`），推 generation，合并到 ≤30Hz。
- 测试：应用规则（重复、缺口、epoch 不符、sync_release、digest 不符）单测；`tests/relay_integration.rs` 里加「真中转 + 假桌面」的流式用例（订阅 → Reset → Data → Ack → 退订；能力位 false 回退旧路径）。
- 改完 API 跑 `cd mobile-app && flutter_rust_bridge_codegen generate` 重新生成（本机已装 2.13.0）。

## 7. Flutter（`mobile-app/lib`）

- 新的流式终端组件（与旧 `TerminalViewWidget` 并存；`supportsTerminalStream` 为真时用新的，否则用旧的）：
  - 渲染：底部锚定。原屏模式每行一个 `RichText(softWrap:false)`，横向可平移（沿用现有横向滚动）；重排模式把软换行续行合成段落按手机宽度折行。两种模式都从视口底行往上排，排满屏幕为止（重排模式按需多取几行）。字号、模式切换、颜色映射、光标绘制复用现有代码（`terminal_view.dart` 的 `_resolveTermColor` / `_buildSpanStyle` / `_buildSpansWithCursor`）。
  - 纵向滚动：自己处理纵向拖动，像素累加按行高换算成行数调 `terminal_scroll`；松手惯性用摩擦模拟逐帧换算行数；滚动条按 `display_offset / history_size` 画；不在底部时显示「回到底部」胶囊（沿用现有样式）。
  - alt screen（没有回滚）：纵向滑动改为发 `TerminalScroll` 给桌面端（合并节流，≤10 条/秒），不在本地滚。
  - 复制：长按 / 复制按钮 → 用 `terminal_text` 生成全文放进现有复制面板。
  - 按键条、确认条、顶部控制条（含 `TUI · cols×rows`）行为不变。
- 测试：widget 测试覆盖底部锚定、滚动换算、alt screen 转发、回退旧组件；`flutter analyze` 与 `flutter test` 通过。

## 8. 常量

| 名称 | 值 | 位置 |
|------|----|------|
| `MOBILE_STREAM_HISTORY_LINES`（快照带的回滚行数） | 3000 | mt-service |
| `MIRROR_LOG_CAPACITY` | 4 MiB | mt-terminal |
| 日志释放宽限期 | 60s | mt-terminal |
| `STREAM_BATCH_INTERVAL` | 50ms | mt-relay |
| `STREAM_MAX_CHUNK` | 64 KiB | mt-relay |
| `STREAM_WINDOW` / `STREAM_MAX_INFLIGHT_MSGS` | 512 KiB / 32 | mt-relay |
| 快照重试间隔 / epoch 连续变化静默期 | 50ms / 200ms | mt-relay |
| digest 安静期 | 500ms | mt-relay |
| `PHONE_SCROLLBACK` | 5000 | mobile core |
| Ack 阈值 | 64 KiB 或 200ms | mobile core |
| 手机端变化通知上限 | 30Hz | mobile core |

## 9. 分阶段

| 阶段 | 范围 | 依赖 |
|------|------|------|
| P1 | mt-terminal：接入点、日志、epoch、跟踪器、快照、digest；往返测试 | — |
| P2 | 滚轮编码下沉（3.7）、协议、中转、mt-relay 流任务与流控、mt-service HostImpl、能力位、`protocol.ts` 类型 | P1 |
| P3 | 手机 Rust 核心：模拟器、应用规则、Ack、digest、视口 API、frb 重新生成 | P2 |
| P4 | Flutter 流式终端组件 | P3 |
| P5 | 文档：AGENTS.md（移动端中转体系、PTY 数据流）、`docs/features*.md`、`mobile-app/README.md` | P4 |
| PWA | 「跳转到 App」引导（第 10 节） | 无，可与 P1 并行 |

每阶段的验收：相关 crate 的 `cargo test`、`cargo clippy --all-targets -- -D warnings` 通过（工具链按根 `rust-toolchain.toml`）；Flutter 阶段 `flutter analyze`、`flutter test` 通过。

## 10. PWA：「跳转到 App」引导

- 位置：
  1. 首页（会话列表）顶部可关闭的横幅：说明 App 有完整终端回看等能力，按钮「在 App 中打开」「下载 App」；关闭后 7 天内不再出现（localStorage）。
  2. 终端视图顶部常驻一行提示：PWA 只能回看最近一屏左右，完整回看请在 App 中打开；按钮「在 App 中打开」直接深链到当前 pane。
- 深链：`miniterm://open?url=<百分号编码的内层链接>`，内层为 `<中转端点>?desktop=<桌面 id>#pane=<pane id>`。格式以 `mobile-app/rust/src/pairing.rs` 为准：`pane_open_link` 生成的就是这种（内层用 `normalize_relay_endpoint` 规范化后的 ws/wss 端点），`parse_pairing_link` 能解析；App 按「规范化后的中转端点 + 桌面 id」匹配本机已保存的桌面，所以 PWA 拼出来的端点必须与 App 配对时规范化的结果一致（PWA 由中转托管，取当前页面的 origin 与 base path，换成 ws/wss）。首页横幅不带 `#pane=`。实施时在 PWA 侧加单测，并用 `pairing.rs` 的解析规则人工核对几种 base path。
- Android Chrome 用 `intent://open?url=...#Intent;scheme=miniterm;package=com.miniterm.mini_term_mobile;S.browser_fallback_url=<下载页>;end`，没装 App 时自动落到下载页。其它浏览器直接跳 `miniterm://`，1.5s 后页面仍可见就提示「没打开？去下载」。
- 下载页：`https://github.com/dreamlonglll/mini-term/releases?q=mobile-v&expanded=true`（移动端 release 用 `mobile-v*` tag，不占「Latest」）。iOS 只有未签名 ipa，iOS 上的下载按钮文案注明「需自签安装」。
- App 与该桌面还没配对时，App 自己会提示；横幅文案顺带说明「首次使用需在桌面端扫码配对」。
- 文案走 PWA 现有的中英双语机制。

## 11. 风险与已知限制

- 快照不重建自定义制表位、标题栈、kitty 键盘协议栈、程序改的调色板；靠 digest 兜底发现分叉后重新同步。
- 在 alt screen 里订阅时手机端只有 alt 屏，主屏回滚要等程序退出 alt screen、触发换代后才补上。
- 手机端只在当前 pane 持模拟器，5000 行 × 列宽的内存（120 列约十几 MB），切走即释放。
- 字节流把整段回滚（默认 3000 行）发到已配对的手机，信任边界与现有镜像相同；OSC 52 剪贴板内容不转发。

## 12. 进度（2026-12-13 全阶段实施完成）

全部改动都在 worktree `D:\Git\mini-term-stream`（分支 `feat/mobile-terminal-stream`，自 main `d14d6d61`），**未提交**。

### PWA「跳转到 App」引导：已完成并复核

- 新增 `mobile/src/appLink.ts`、`mobile/src/AppPromo.tsx`、`mobile/src/i18n/locales/appLink.ts`；改了 `SessionList.tsx`、`TerminalView.tsx`、`i18n/locales/index.ts`、`styles.css`，并同步补充 `mobile/src/protocol.ts` 新消息类型。
- 契约测试两头锁：`mobile-app/rust/src/pairing.rs`（`PWA_OPEN_IN_APP_CASES` 12 条 + 3 个测试）与 `tests/mobilePureLogic.test.cjs` 45/45。
- 验证：`npm run build` 通过；`node --test tests/mobilePureLogic.test.cjs` 45/45。

### P1 mt-terminal 镜像流：已完成并深度复核

- 复核并通读全部 `crates/mt-terminal/src/mirror/*`、`lib.rs`、`screen.rs`、`width.rs`、`takeover.rs`、`buffer.rs`；对照 3.4 确认快照状态重建完整。
- 修复 3,000 轮 release 模糊测试捕获的 3 处 `WidthOverride::widen()` 宽字符损坏边界（`crates/mt-terminal/src/width.rs`）：`next_col` 孤儿 `WIDE_CHAR_SPACER`（seed 213）、`INSERT` 模式下 `Term::input(' ')` 把行末 `row[columns - 1]` 换入 `next_col` 导致左邻基字被清空（seed 579）、以及末列孤儿 `WIDE_CHAR`；补充 2 条回归单测。
- 验证：`cargo test -p mt-terminal --release --lib -- --include-ignored` **327 passed / 0 failed**（含 `随机流_深跑` 3,000 轮随机流）；debug 测试 326 passed + 9 集成测试 passed；`cargo clippy -p mt-terminal --all-targets -- -D warnings` 0 警告。
- 热路径结论：`Parser::advance` 的 UTF-8 半截分片处理同时修复了 vte 0.15 本身的分片相关问题，`sync_cut` 与 `tracker` 对常规文本均走 SIMD `memchr(0x1b)` 零分支快路径，4 MiB 环形字节日志仅在订阅时按需分配（退订 60s 宽限释放）。是否仍希望无订阅时门控 `sync_cut`/`tracker` 留待用户拍板。

### P2 协议、中转、桌面流任务与滚轮下沉：已完成

- 滚轮/鼠标/光标键编码下沉：`crates/mt-terminal/src/mouse.rs`（自 `mt-ui/src/terminal/{mouse,input}.rs` 下沉并再导出；新增 `encode_remote_scroll`，上限 50 行，X10 原始模式下坐标钳位 ≤ 94 保证输出恒为合法 UTF-8）。
- 协议与中转：`relay-server/protocol/src/lib.rs` 与 `mobile/src/protocol.ts` 新增 `supports_terminal_stream` 能力位、`TerminalStreamCursor`、`SubscribeTerminalStream`、`TerminalStreamAck`、`TerminalScroll`、`TerminalStreamReset`、`TerminalStreamData`、`TerminalStreamDigest`；`relay-server/server/src/lib.rs` 完成能力透传、订阅门控与离线拒绝。
- 桌面流任务与服务接线：`crates/mt-relay/src/host.rs` 新增 7 个流接口；新增 `crates/mt-relay/src/relay/terminal_stream.rs` 实现快照初始化、游标续接、512 KiB / 32 条在途流控、200ms 换代防抖、2s 静止摘要与 `TerminalScroll` 处理；`crates/mt-service/src/relay.rs` 在 `HostImpl` 上接线（`MOBILE_STREAM_HISTORY_LINES = 3000`）。
- 验证：`relay-server/` 全部单测与集成测试（含新增流路由测试）+ `clippy -D warnings` 通过；主工作区 `mt-terminal` / `mt-ui` / `mt-relay` / `mt-service` 单测全过，`mt-terminal` / `mt-relay` / `mt-service` `clippy --no-deps -D warnings` 0 警告；`tests/layers.test.cjs` 7/7 通过。

### P3 手机端 Rust 核心与 FRB 绑定：已完成

- `mobile-app/rust/Cargo.toml` 跨工作区引入 `mt-terminal`；新增 `mobile-app/rust/src/terminal_stream.rs`（`PHONE_SCROLLBACK = 5000`、64 KiB / 200ms 延迟 Ack、空字节 `sync_release` 计入未确认窗口防饿死、5s 摘要重同步冷却、33ms/30Hz tick 合帧、排空模拟器全部事件）。
- `mobile-app/rust/src/{api/types.rs,api/mod.rs,client.rs,state_elision.rs}` 新增 `UiTerminalViewport`、`UiState.supports_terminal_stream` 及 6 个 FRB 接口（含 `#[frb(sync)] terminal_viewport`、断线 `resume` 保留状态与旧版降级）；已重新运行 `flutter_rust_bridge_codegen generate`。
- 验证：`mobile-app/rust` 全部单测 + 进程内真实中转端到端集成测试（含流式终端订阅/续接/Ack/滚动/退订与旧版降级两条新用例）+ `clippy -D warnings` 0 警告；`cargo check -p mt-terminal --lib --target aarch64-linux-android` 通过（本机 Windows 无 Android NDK `clang`，完整 `mt_mobile_core` Android 交叉链接留待 CI / 有 NDK 环境验证）。

### P4 Flutter 流式终端视图与降级切换：已完成

- 抽出公共工具栏/样式/复制弹窗至 `mobile-app/lib/src/ui/widgets/terminal_chrome.dart`，`terminal_view.dart` 零行为变更复用。
- 新增 `mobile-app/lib/src/ui/widgets/streaming_terminal_view.dart`：`VerticalLineAccumulator`、底部锚定 `ClipRect` + 定宽 `OverflowBox` 零溢出布局（支持 Reflow / Grid）、手势纵向拖动 + 指数衰减 `Ticker` 惯性滚动、自定义滚动条与「回到底部」胶囊、alt screen 限频 ≤10/s 的 `sendTerminalScroll`、`terminalText` 完整缓冲复制。
- `state_merge.dart` / `state_slices.dart` / `app_controller.dart` / `mirror_screen.dart` 按 `supportsTerminalStream` 自动在 `StreamingTerminalViewWidget` 与 `TerminalViewWidget` 间切换。
- 验证：`flutter analyze` 0 issues；`flutter test` 87/87 通过（含 `streaming_terminal_view_test.dart` 新增单测与组件测试）。

### P5 文档更新与收尾：已完成

- 已更新 `AGENTS.md`、`docs/features.zh-CN.md`、`docs/features.md`、`mobile-app/README.md` 与本文档进度节。
- 未验证项（待 CI / 真机环境覆盖）：Android 完整 `mt_mobile_core` APK 交叉链接（本机缺 NDK `clang`）、iOS 真机/IPA 构建、以及桌面实机 + 手机真机端到端体验测试。
