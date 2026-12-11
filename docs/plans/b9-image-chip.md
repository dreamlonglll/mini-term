# B9 输入框图片 chip（R1#18 / R2#33，对齐 orca）

分支 `feat/gui-b9-image-chip`（自 `042f7961`）。按批次纪律没有起 GUI / dev 实例，没有跑 claude / codex / agy CLI。
行为与文案照 orca 源码（commit `326470a4`）：`NativeChatImageReferencePill.tsx`、
`composer/editor/native-chat-composer-image-references.ts`、`shared/native-chat/attachments/native-chat-image-reference.ts`、
`shared/native-chat/transcript/images/native-chat-sent-image-prompt-markers.ts`、`structured-agent-session-message-hand-back.ts`、
`native-chat-sent-prompt-history.ts`、`structured-agent-session-first-prompt.ts`。

## 做了什么

- **纯逻辑** `mt-app-core::agent_session::image_refs`（单测 16 条）：
  - 缩略图行与编号：`image_row` / `image_row_number`（第 k 张图 = `Image #k`，文件引用不占号）；
  - 插入两侧补空格 `image_chip_spacing`（orca `imageReferenceInsertion`）；
  - 删图时删它的 chip 并给其余 chip 改号 `remove_image_chips`、缺图重新附加时 chip 改指 `retarget_image_chips`。
    两者都返回 `ChipRewrite`，带光标 / 选区的偏移映射；
  - 标记处理逐条移植 orca `native-chat-sent-image-prompt-markers.ts`：
    - `strip_sent_image_prompt_markers`：只去 `1..=这条消息的图片张数`。围栏代码块、行内代码（等长反引号、同段落内配对、
      游标只进不退保持线性）、`@"…"` / `@'…'` 文件引用里的不动。标记占掉的首 / 尾横向空白一并收掉；
    - `without_sent_image_prompt_markers`：在上一条基础上再去掉首尾空行，只剩空白时返回空串；
    - `renumber_sent_image_prompt_markers`、`prompt_markers_to_image_chips`。
- **chip**：`img:` 行内 token，原始文字是 `[Image #N]`。画成「图标 + 图片 #N」，N 是这张图此刻在缩略图行里的位置（每帧现算）。
  图不在行里了画成「ImageOff + 图片已移除」。不点击、不悬停提示、不变手型，点一下只是选中（ring），与 orca 一致。
- **入口**（视图 `mt-app::agent_session::image_chips`）：
  - 剪贴板位图：先插文字再附图，与原来一致；
  - 粘贴或拖入的图片文件、`+` 选的图片、单行图片路径：都走 `attach_external_paths`，先附图片再插文件引用，
    顺序同 orca `appendImageAttachments` → `insertFileReferences`；
  - 每张图都在光标处插一个 chip，会替换选中的文字。前面有字且不以空白结尾时补一个空格，后面不以空白开头时补一个空格，
    几个 chip 之间各隔一个空格。
- **删除同步**：
  - 缩略图 × 删图：同时删掉这张图的每个 chip 和紧跟其后的一个空格，其余 chip 改号，光标、选区方向、滚动位置按改写映射回去；
    这一步撤销不回来（对应 orca `addToHistory: false`）；
  - 删 chip 是普通编辑：缩略图不动，撤销能找回 chip；
  - 缺图卡「重新附加」：chip 跟着改指新文件，编号不变。
- **发送**：`serialize_composer_submission` 把 chip 换成 `[Image #k]`，k 是这张图在这次发出的图片里的序号。驱动按附件顺序送图，
  所以序号对得上。图已经移走的 chip 什么都不写，chip 也不再另加附件。
- **排队「全部发送」合并**：每条消息里的标记改成它的图在合并后的序号；同一张图只发一次，两边的标记都指向它
  （orca `remapSentImagePromptMarkers`）。
- **回显**：用户气泡、复制 / 回复取用的正文、rail 与历史窗口大纲、会话自动标题、↑↓ 取回，都去掉这次发送写进去的标记。
  只有图的消息，气泡只画图。
- **退回输入框**：投递失败「编辑」、「回到此处」、排队编辑没能写回这三种情况，都把正文里的 `[Image #k]` 还原成指向第 k 张图的 chip。
  其中排队编辑退回时，图并进缩略图行后按新位置编号。
- **草稿**：chip 是普通的 `DraftInlineToken`，随 `agent_drafts` 的 token + 附件存取，**库形状不变**。
  老版本读到的是一个不认识的 `img:` pill，按原文字 `[Image #N]` 显示。
- **文案**：`agentSession.imageChipLabel`「图片 #{number}」/「Image #{number}」、`agentSession.imageChipRemoved`
  「图片已移除」/「Image removed」，与 orca 中英文案一致。

## 与 orca 的取舍

1. **chip 身份是图片路径**：mini-term 的附件没有独立 id，缩略图行按路径去重。同一个文件再附一次，不另起缩略图，
   只多插一个指向它的 chip。orca 每次附图都是新 id、新缩略图。
2. **删图 / 重新附加时整体替换输入框内容**：gpui-base 没有「不进撤销栈的编辑」，只能 `set_value`，整个撤销栈随之清空。
   orca 只是这一步不进栈，之前的撤销历史还在。删前面一张没有 chip 的图时，为了让后面 chip 的原始文字与编号一致，
   也会整体替换一次。
3. **插入要撤销多次**：前空格、每个 chip、后空格各算一步编辑，撤销要多按几下；orca 一次撤销。
4. **输入法组字中附图**：图照附，但不插 chip（组字区里放不进原子 token）；orca 会等组字结束再插。
5. **排队卡原地编辑仍是纯文本框**：标记以 `[Image #k]` 文字出现，卡里不能增删图，保存不动图，所以序号仍然对得上。
   orca 的排队编辑是带 chip 与缩略图行的完整编辑器。编辑没能写回时 mini-term 本来就把图一起带回输入框，所以标记还原成 chip；
   orca 不带图，退回前去掉标记。
6. **复制 / 剪切得到的是文字**：gpui-base 剪贴板只有纯文本，复制 / 剪切 chip 得到 `[Image #N]`，粘贴回来是普通文字。
   它没有 chip 身份，发送时按字面发出。
7. **没有「上传中」状态**：mini-term 附图是同步落盘，没有 pending chip。
8. **未加载历史的查找计数仍按原文算**：会话内查找对库里还没加载的历史（`history_find::findable_texts`）按原文计数，
   搜「Image」时可能多算标记里的命中；已加载的时间线按去掉标记后的正文。

## 没做 / 为什么

- 排队卡编辑里的 chip 与缩略图增删：要把排队编辑框换成第二个带 token 的输入框，再配一套缩略图行，量大，不在本项。
- 剪切粘贴保持 chip 身份：受限于 gpui-base 的纯文本剪贴板。
- 点 chip 开大图：orca 没有这个动作（原 mini-term 的点击开大图是给从未生成过的 `img:` token 写的，本次去掉）。

## 验证

- `cargo test -p mt-app-core -p mt-service`：mt-app-core 681 passed。其中新增 `image_refs` 16 条、`queue` 1 条、`reducer` 1 条，
  删掉被取代的 `history_strips_image_placeholders` 1 条。mt-service lib 229 passed，`agent_session_smoke` 20 passed / 1 ignored，
  `headless_service_smoke` 2 passed，`agent_session_real_e2e` 5 ignored（真 CLI，默认不跑）。
- `cargo test -p mt-app agent_session`：111 passed（1319 filtered out），其中新增 `b9_image_chip_tests` 9 条。
  原有两条粘贴测试（`composer_paste_action拦截图片附件且放行纯文本`、`b0_混合粘贴_缺图挡发送_发送后回到最新与effort键盘`）
  的断言改成带上 `[Image #1]` chip。
- `cargo test -p mt-i18n`：lib 7、consistency 12、source_keys 3、doc-tests 3，全部通过；`EXPECTED_ENTRIES_PER_LANG` 由 2728 改为 2730。
- 改动行 rustfmt：0 处。改动行 clippy（`--all-targets`）：0 条，改动行以外的存量 70 条不计。

## 需要真机看的点

- 粘贴截图、拖入多图、`+` 多选图片后：chip 的位置、两侧空格、与文字的基线对齐，以及中英文字号下的宽度；
- 删缩略图后：光标位置、滚动不跳，输入框行数变化时的高度；
- chip 的选中态 ring、退格一次整删 chip、撤销找回 chip；
- 重启后草稿里的 chip 与缩略图编号；
- 「回到此处」、投递失败「编辑」、排队编辑退回之后，输入框里的 chip；
- 用户气泡里不显示 `[Image #k]`；只有图时气泡只画图；
- 图片文件在磁盘上被删（出现缺图卡）时，chip 仍显示「图片 #N」；点这张图缩略图上的 ×，它的 chip 一起消失。
  「图片已移除」是 chip 与附件对不上时的兜底样子，正常操作走不到。
