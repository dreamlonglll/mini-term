# B9 排队卡显示行数与自动折叠（R2#21）

分支 `feat/gui-b9-queue-collapse`（自 `70dc6bc3`），工作树 `D:\Git\mini-term-b9`。按批次纪律没有起 GUI、没有做 E2E。
对照 orca `326470a4` 的 `queue/use-native-chat-queue-room.ts`、`queue/NativeChatQueuedMessageList.tsx`、
`pane/dock/native-chat-dock-fit.ts`、`use-native-chat-dock-fit.ts` 与 `NativeChatQueuedMessageList.test.tsx`。

## 核对现状

B6b 记的「只差自动折叠」不准。B1 的 dock 分级收缩已经有「折队列」首档（`DockFitLevel::Queue`），只认「正在编辑」这一种例外。
另外几处与 orca 不符：

- 不封顶时（6 行）多出来的被截掉、出「+N more」。orca 的 6 行只是名义值，`offersMore` 要求上限低于 6，
  所以不封顶时所有行都排进列表，靠最高 160px 滚动；
- 任何交互卡都按 3 行算，审批卡也算。orca 只认提问卡（同步提问卡展开着，或异步提问卡）；
- 矮面板门槛写死 660px。orca 是 165 个间距单位，随聊天字号缩放；
- 新加入的一条不会滚进视野；
- 队列清空后，用户的折叠和「展开全部」不复位；提问卡走了、面板长高后，「展开全部」也不收回；
- 编辑时还会出「Show less」。

已经对齐、没改的：列表最高 160px（编辑时 288px），超出在列表里滚动。

## 做了什么

- **纯逻辑**：`mt-app-core/src/agent_session/queue_room.rs`，13 例单测。
  - 行数上限 `queue_row_cap`：矮面板 1 行，提问卡在时 3 行，否则 6 行。面板高还没量到时不算矮。
  - `queue_question_open`：只认展开着的同步提问卡，或交互卡没出时可见的异步提问卡。
  - 排几行 `queue_rows`：封顶且有超出、又不在编辑时才截行，出「+N more / Show less」。
  - 状态 `QueueRoom`，存活一「轮」队列：
    - 记三个状态：用户折起、手动展开过（userOpen）、展开全部；
    - 每帧的 `frame()` 依次做这几件事：队列清空就复位；开始编辑时打开用户折起的列表；
      回到不封顶时收回「展开全部」；
    - 每帧给出：被 dock 折起没有（三种例外不折）、列表显示没有、dock 首档适不适用、
      要不要把队尾新加的一条滚进视野；
    - `toggle`：列表被 dock 折着时，点卡头 = 手动展开，用户自己先折起的也一次打开；否则在展开 / 折起之间切换。
- **视图接线**：`mt-app/src/agent_session/queue_room.rs`。
  - `QueueRoomView` 管四样东西：上面的 `QueueRoom`、列表焦点句柄、列表滚动句柄、本帧结论；
  - `render` 里排版前调 `sync_queue_room`，结论有两个去处：dock 首档适不适用（`DockFitApplies.queue`），
    以及排队卡怎么排；
  - 「焦点在列表里」：列表和「+N more」包在一个 `track_focus` 容器里。点行、编辑框或「+N more」，焦点就落进去；
    卡头不在容器里，与 orca 一样；
  - 新加一条时，在本帧 prepaint 前调 `scroll_to_bottom`，新的那条不会先画出一帧再滚；
  - 队列清空时如果焦点还在列表里，交还面板根节点。不交还的话，焦点会停在已经不画的元素上。
- **接到原有代码的改动**：
  - `mod.rs`：三个字段（`queued_collapsed` / `queue_folded_by_fit` / `queue_show_all`）合并成 `queue_room`；
  - dock 内容指纹改成并入 `hash_fit_signature`，多算了上限和列表焦点，这两样一变就从首档重试；
  - `toggle_queued_collapsed` 改走 `QueueRoom::toggle`；
  - 根节点键入转输入框的判定加上「焦点在排队列表上」。否则点完「+N more」再打字会被吞掉；
  - `composer.rs` 的 `render_queued_card` 改读本帧结论，删掉 `queue_visible_rows`。
- 没有新文案（沿用 `queueMoreRows` / `queueShowLess`），每语言仍 2732 条。

## 与 orca 的取舍

- **逐帧升档**：沿用 B1 的 `DockFitState`，一帧试一档，不像 orca 在同一帧里反复回流。内容一变（含新加入的
  列表焦点、上限），就从首档重新试，中间可能闪一帧没折起的列表，与 B1 其他部件一致。
- **列表焦点是整块的**：mini-term 的行内按钮不能单独获得焦点（B6b R2#11 已记），所以用一个容器句柄代表
  「焦点在列表里」。orca 里「行本身获焦（触屏点行）不算」这一条没有对应。
- **没做 orca 封顶前的焦点搬移**：`focusBeforeCapping` 把要被截掉的行上的焦点移到「+N more」或卡头，
  `moreHadFocus` 在「+N more」消失时把焦点移进第一行。mini-term 的焦点在整块容器上，截行或「+N more」消失时
  容器还在，不需要搬。
- **点卡头的时序**：焦点在列表里撑着不折时点卡头，orca 是按下时列表先失焦、按 dock 折起，点击再算成手动展开，
  结果列表还开着。mini-term 的点击读的是上一帧结论，结果是用户折起；再点一次就按手动展开打开。
- **列表最高 160 / 288px 不随字号缩放**：orca 是 40 / 72 个间距单位。mini-term 的行高固定 32px，
  最高值跟着行高保持定值。矮面板门槛已经按间距单位缩放。
- **编辑时折叠**：照 orca，开始编辑时打开用户折起的列表；编辑中用户仍能折起。原地编辑框是独立实体，
  文字不丢，编辑租约照旧挡住自动冲刷。B4 原来是「编辑中永远展开」。

## 没做的及原因

- 「行本身获焦不算列表焦点」：见上，gpui 里行不可聚焦。
- orca 里折起时卡头写出第一条发送失败的原因（`attentionCaption`）：依赖单条排队消息的失败态（R2#12），服务层只有整队暂停。

## 验证数字

- `cargo test -p mt-app-core`：684 通过（+13）。
- `cargo test -p mt-service`：
  - lib 233 通过；
  - `agent_session_smoke` 20 通过、1 忽略；
  - `headless_service_smoke` 2 通过；
  - `agent_session_real_e2e` 5 忽略。
- `cargo test -p mt-app agent_session`：110 通过（含新增 4 例视图测试，`b9_queue_tests.rs`）。
- `cargo test -p mt-app`（全量）：1425 通过、0 失败、4 忽略。
- 新增视图测试连跑 5 遍，都通过。
- `cargo test -p mt-i18n`：全部通过（unit 7、consistency 12、source_keys 3 + 3）。
- rustfmt：改动行没有格式问题（`check_changed_rustfmt.mjs 70dc6bc3`）。三个新文件整份按 rustfmt 排过。
- clippy：变更行没有告警（`check_changed_clippy.mjs 70dc6bc3`）。

## 需要真机看的点

1. 运行中连着排 8 条以上（面板够高、没有提问卡）：不出「+N more」，列表约 5 行高、可滚。每排进一条，
   列表就滚到底，露出新的那条。
2. 有 AskUserQuestion 提问卡时：排队列表最多 3 行，下面是「还有 N 条 / +N more」，点开是「收起 / Show less」。
   审批卡（工具 / 计划）不封顶。
3. 把窗口压到 660px 以下：只显示 1 行和「+N more」。把聊天字号调大，门槛跟着变高。
4. 再压矮到放不下：列表折起，卡头写「N 条排队 / N queued」，时间线最小高度还在。点卡头展开后，再怎么压也不折，
   直到队列清空。
5. 原地编辑某一条时把窗口压矮：编辑行一直可见。取消编辑后列表照样折起。
6. 够高时点「+N more」，再压矮：列表不折。之后点输入框，列表折起。点「+N more」后直接打字，字进输入框。
