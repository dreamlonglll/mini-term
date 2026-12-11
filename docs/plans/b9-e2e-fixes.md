# B9 E2E 顺带发现的两条旧缺陷

分支 `fix/gui-b9-e2e`（自 `53ba7a9d`），工作树 `D:\Git\mini-term-b9fix`。按批次纪律没有起 GUI，复测交给隐藏桌面。
对照 orca `326470a4`（下文 `NC/` = `src/renderer/src/components/native-chat/`）。

## 缺陷 1：点输入框缩略图的 ×，删图的同时弹出看图浮层

### 根因

`composer.rs::render_attachments_bar` 的图片卡片用 gpui-component 的 `Attachment`。它的 × 不在卡片里面，
而是卡片外层里的一个兄弟节点：外层上边和右边各留出 6px，× 是贴外层右上角的 20px 圆。
整卡点击用的是卡片里一个 `absolute().inset_0()` 点击层，挂在 `.on_click` 上。

gpui 的命中测试不会互相遮挡，除非元素设了 `occlude`。鼠标落点上的每个 hitbox 都算悬停，
`on_click` 的 mouse down 和 mouse up 两个监听也都按「自己的 hitbox 被悬停」来判断。
所以 × 的圆心如果落在卡片里，× 和整卡点击层都会收到这次点击：

1. × 画在上层，先收到点击，执行删图；
2. 整卡点击层随后收到点击，打开查看器，显示的就是刚删掉的那张。

点 × 超出卡片的那一角时只命中 ×，所以不会弹浮层。

`Attachment` 自己的 actions 槽在 mouse down 时 `stop_propagation`，那里的按钮不会穿透；
× 所在的 remove 槽没有这样处理。gpui-component 的 `Button` 在 `on_click` 里也不拦截事件。

### 修法

在 mini-term 侧，`.on_remove` 回调先执行 `cx.stop_propagation()` 再删图，没有改 gpui-component。
gpui 冒泡阶段按绘制顺序倒序分发，× 画在上层所以先收到，截住以后整卡点击层就收不到了。
`chat_images.rs` 和 `message_rows.rs::file_card` 里点击就地截断，用的也是这个写法。

键盘路径不受影响。× 是能拿焦点的 `Button`，Enter / Space 触发的是它自己的键盘点击；
整卡点击层没有焦点句柄，本来就收不到键盘点击。

### 别处排查

- 时间线里已发送的图片（`message_rows.rs::render_sent_attachments`）是单独一张图块，
  上面没有可点的子控件，祖先节点也不可点。
- 文件卡（`file_card`）和回复里的图片（`chat_images.rs`）原来就有 `stop_propagation`。
- 运行头下的「看过的图片」（`timeline.rs::render_viewed_images`）是运行头的兄弟节点，不在运行头里面。
- 排队卡的行本身不可点，行里的编辑、删除、发送按钮之间是兄弟关系；文件引用胶囊的 × 外面也没有可点的父节点。

以上都没有同样的穿透，没有改动。

### 与 orca 的对照

orca 的 `NC/attachments/chips/NativeChatImageAttachmentPreview.tsx` 里，`RemoveAttachmentButton` 和缩略图
`<button>` 是同一个容器下的兄弟节点。DOM 事件只沿祖先链冒泡，所以点 × 只会删图。这次修改后行为一致。

### 测试

`b9_e2e_fix_tests::点缩略图的叉只删图不开查看器_点卡片别处照常打开` 走真实鼠标事件：

1. 附两张图；
2. 鼠标移到第一张的 × 圆心（外层右上角往里 10px）上，让 × 显示出来；
3. 点击：断言只删掉了第一张，查看器没打开；
4. 点剩下那张卡片的中心：断言查看器照常打开，图没删。

撤掉 `stop_propagation` 后第 3 步失败，查看器会打开。

## 缺陷 2：新建会话时 CLI 连接失败，时间线一直挂着「正在发送给 Claude Code…」

### 根因

「正在发送给 {agent}…」是 `agentSession.sendingToAgent`，由 `timeline.rs::active_turn_activity` 给出。
条件有两个：当前有**进行中**的回合，并且会话状态是 `Connecting`。用户没有发过消息却出现这行，是两处缺陷叠在一起：

1. **状态收不回来**：`ensure_connected` 先归约 `DriverEvent::Connecting`，拉起或握手失败后直接返回 `Err`，
   之后没有任何事件把状态从 `Connecting` 收回来。新建、续接、分叉会话的后台热连，以及 Goal 设置走的连接，
   失败后都会一直停在「连接中」：状态灯一直转，这期间发的消息排进队列后也一直排着。
2. **失败通知开了一个进行中的回合**：新建会话的热连失败后，会归约一条 `DriverEvent::Notice`（「连接失败：…」）。
   reducer 的 `ensure_active_turn` 在一个回合都没有时，会新开一个 `TurnStatus::InProgress` 的 `turn-1` 来放这条通知。
   时间线因此按「回合进行中」来画：顶上是「运行中 1m 2s」状态条，底下是活动行；状态又是 `Connecting`，
   活动行的文案就是「正在发送给 Claude Code…」。这个假回合重启后还会被当成中断回合，再补一条「继续」。

这条通知上的「重试」也是坏的：它调 `retry_last_turn`，而时间线里没有用户消息，结果什么都不做。

### 修法

- **mt-app-core / reducer**
  - 新增 `DriverEvent::ConnectFailed { message }`。会话处于 `Connecting` 或 `Stopping` 时，把状态落到 `Error`，
    `last_error` 记成 `CONNECT_FAILED_CODE`；如果连接中有消息排进了队，就把队列暂停（与回合失败同一口径），
    不会在之后某次连上时悄悄发出去。这个事件只改状态，不往时间线里放东西，也不动乐观回合。
  - 新增 `notice_turn`。`Notice`、`StructuredNotice`、`AuthExpired` 和 Info 事件行在一个回合都没有时，
    另起一个**已收尾**的回合（`Completed`，开始时间等于结束时间）来放通知，所以既没有状态条也没有活动行；
    已有回合时照旧挂在最后一个回合上。
  - 自动标题的条件从「一个回合都没有」改成「还没有用户消息」。只放了通知的回合不会挡住首条消息起标题。
- **mt-service / manager**
  - `ensure_connected` 在两处拉起失败（正常拉起，以及截断点 fork 失败后改开新上下文）都会先归约 `ConnectFailed` 再返回错误。
  - 新建、续接、分叉三处后台热连统一改走 `connect_in_background`，失败时放一条带「重试」的「连接失败」通知。
    续接会话以前失败时什么都不说，现在也会放这条通知。
  - `retry_last_turn` 在找不到用户消息时（会话不忙）改为重新连接，通知上的「重试」因此能用。
  - 发消息那条路保持不变：`ensure_connected` 失败后由 `fail_optimistic_turn` 把乐观回合收成投递失败，
    气泡下有「重试」和「编辑」，状态回到 `Idle`。

### 与 orca 的对照

- orca 只在「有一条用户消息、宿主还没接手」时显示「Sending to {agent}…」，见
  `NC/conversation/slots/native-chat-transcript-tail-row.ts::transcriptTailRow`：`delivering` 要求有一条
  未答复且 `sending === true` 的用户消息。投递失败的消息不再算「在等」，没有用户消息时也没有活动行。
- 启动失败时，orca 的 launch lifecycle 记为 `failed`，会话不算在跑。提示见
  `NC/messages/notices/native-chat-structured-session-notices.ts::nativeChatLaunchNotice`：
  「Chat could not be started. <原因>」加 **Retry**，Retry 会重新拉起会话。
- **差异**：orca 把这条提示放在输入框上方的提示条（composer notice）里，mini-term 沿用原来的做法，
  把它放成时间线里的通知行，同样带「重试」。mini-term 的 `ComposerNotices` 只在视图里，没有动作按钮，
  要搬过去得先给它加动作并从服务层状态推导，这次没有做。

### 测试

- `mt-app-core` reducer 单测：
  - `connect_failure_settles_status_and_its_notice_does_not_open_a_running_turn`：`Connecting` 收到失败后变成
    `Error`，队列暂停，时间线不动；失败通知放进已收尾的回合，带「重试」；之后真发消息另起回合，标题照起；
    已经 `Idle` 时迟到的失败不改状态。
  - `auth_expired_before_any_turn_does_not_open_a_running_turn`。
- `mt-service` 单测 `connect_failure_tests::新建会话后台握手失败_收成错误态_重试重新连接_发消息失败收成投递失败`：
  CLI 路径指向一个不存在的文件，走真实的后台热连。断言：
  1. 状态落到 `Error`，没有进行中的回合；
  2. 「重试」重新连接，于是出现第二条通知；
  3. 真发一条消息后收成投递失败，状态不忙，标题按这条消息起。
- 视图测试 `b9_e2e_fix_tests::新建会话后台握手失败_时间线不挂运行中与正在发送`：走真实热连失败，
  时间线里没有活动行和「运行中」状态条，带「重试」的通知还在。

撤掉 reducer 的修复后，以上单测和视图测试都会失败：要么卡在 `Connecting` / 进行中的回合，要么出现活动行和状态条。

## 隐藏桌面复测步骤

用装机版之外的隔离数据目录（`MT_APP_DATA_DIR`）起 dev 实例。

### 缺陷 1

1. 打开任一项目的 Claude Code GUI 会话。输入框附 2～4 张图：拖入、粘贴截图、用 `+` 选都可以。
2. 鼠标悬停第一张缩略图，等右上角的 × 出现。点 × 的**圆心**，也就是落在卡片右上角里面的那部分。
   - 预期：这张图被删掉，**不弹**看图浮层，输入框里对应的 `[Image #N]` chip 一起消失，后面的图依次改号。
   - 再点 × 超出卡片的那一角：同样只删图。
3. 点任一剩下的缩略图中间：照常弹出看图浮层，页码是「k / 剩余张数」，图没有被删。
4. 键盘：Tab 到 × 上按 Enter，只删图，不弹浮层。

### 缺陷 2

1. 造一个连不上的场景，下面两种任选一种：
   - E2E 原来的造法：在种子项目的 `.claude/skills/` 下 `mklink /D slow \\192.0.2.1\share` 建一个指向不可达网络路径
     的符号链接，Claude CLI 在 initialize 阶段扫描它时会超时（等 1 分钟左右）；
   - 更快的造法：设置里把 Claude CLI 路径指到一个不存在的文件，拉起会当场失败。
2. 在这个项目里**新建** Claude Code 会话，**不要发消息**，等连接失败。
   - 预期：时间线里只有一行红色的「连接失败：…」，右侧有「重试」。**没有**「运行中 …」状态条，**没有**
     「正在发送给 Claude Code…」活动行和转圈。页签和项目行上的状态灯是错误态，不是「工作中」。
   - 输入框可用，主按钮是「发送」，不是「停止」。
3. 点通知上的「重试」：状态会短暂进入「连接中」，失败后再多出一条「连接失败」通知，依旧没有活动行。
   如果先撤掉造出来的故障再点「重试」，应该能连上，状态灯回到空闲。
4. 故障还在时发一条消息：气泡先出现，连接期间显示「正在发送给 Claude Code…」（这时确实在发送），
   失败后气泡下变成投递失败，有「重试」和「编辑」，不再转圈。会话标题按这条消息起。
5. 连接期间就发消息：新建会话后、连接失败之前立刻发一条，它会进排队卡。连接失败后，排队卡显示为暂停，
   不会自己发出去；点恢复或「立即发送」会重新连接。
6. 重启应用后，这个会话的时间线里**没有**「上次中断 · 继续」这类提示（那个假的进行中回合已经不存在了）。
