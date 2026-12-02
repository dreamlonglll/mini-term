# 移动端输入框附件上传（issue #111）设计

> 状态：已定稿（2026-12-02，用户拍板「按推荐做；不设上限，单文件超 20 MiB 只提醒」）
> 协议改动已落在 `relay-server/protocol/src/lib.rs` 与 `mobile/src/protocol.ts`，本文是三端实现的唯一依据。

## 一句话

手机把文件分块传到桌面，桌面按「在桌面上粘贴文件」同一口径落盘；发送消息时由桌面先把附件路径逐个粘进终端，再写正文与回车。手机只用 `uploadId` 引用附件，从不接触路径。

## 已定的取舍

| 问题 | 决定 | 理由 |
|---|---|---|
| 本机 / WSL 项目落盘位置 | **项目内 `<项目根>/.mini-term/pasted/`**（自带内容为 `*` 的 `.gitignore`），分块接收时暂存在系统临时目录 `%TEMP%\mini-term-clipboard\`，收齐后移进项目 | 初版落在临时目录，E2E 证实图片没问题（Claude / Codex 都直接附图），但**非图片附件**在 Claude 默认权限模式下每个会话首次 Read 都要授权（项目外文件），手机上只能切终端视图确认。用户 12-02 拍板改到项目内，与 SSH 远程项目同一口径 |
| SSH 远程项目 | 本期一起做：`mt_remote::upload_paste` 传到远程粘贴目录（设置项 `remote_paste_dir`，默认 `<项目>/.mini-term/pasted`，自带忽略用 `.gitignore`） | 与桌面远程粘贴同一条链路 |
| 文件类型 | 图片 + 任意文件 | — |
| 上限 | **不设硬上限**，也不限每条消息的附件数；单文件超过 20 MiB 时手机端在附件卡片上给一条不阻断的提醒 | 用户拍板 |
| 路径由谁写进终端 | 桌面端（发送时按附件 id 逐个粘路径），不是手机拼进正文 | 手机不知道项目是本机/WSL/SSH、也不知道 agent；每个路径单独作为一次粘贴写入，与往终端拖文件一致，Claude Code 才有机会识别成 `[Image #N]`；按 id 引用桌面能校验归属 |
| 协议版本 | 不升，`SessionsSnapshot.supportsAttachments` 能力位 | 既有惯例；旧中转丢字段 / 旧桌面不发 → 手机不显示入口 |
| 传输 | JSON 文本帧 + base64，单块原始 256 KiB（`UPLOAD_CHUNK_BYTES`），**停等**（收到 ack 才发下一块） | 三方都只认文本帧；中转出站队列按帧数计、满了断开消费方，连发会把桌面端踢下线 |
| 完整性 | 不做 sha256（http 中转下手机没有 `crypto.subtle`）；桌面核对序号连续 + 累计字节 = 声明大小 | WebSocket/TCP(+TLS) 已保证传输完整 |
| 续传 | 不做，失败整份重传 | 文件多为压缩后的图片 |

## 协议（已实现）

上行（移动端 → 中转 → 桌面端，`MobileToRelay` / `RelayToDesktop` 同形）：

- `uploadBegin { uploadId, paneId, fileName, mime, size }`
- `uploadChunk { uploadId, seq, data }`：`seq` 从 0 连续递增，`data` 为原始字节的标准 base64，原始字节 ≤ `UPLOAD_CHUNK_BYTES`
- `uploadCancel { uploadId }`：无回执
- `mobileCommand` 新增 `attachments?: string[]`（uploadId，按显示顺序；有附件时 `text` 可为空）

下行（桌面端 → 中转 → 移动端，`DesktopToRelay` / `RelayToMobile` 同形）：

- `uploadAck { uploadId, ok, nextSeq, reason? }`：begin 的确认 `nextSeq = 0`，第 n 块的确认 `nextSeq = n + 1`
- `uploadResult { uploadId, ok, reason?, detail? }`：字节收齐并落到目标位置后发送；`detail` 是可选错误原文（如 SFTP 报错）
- `sessionsSnapshot.supportsAttachments`

失败原因 `UploadFailReason`：`desktopOffline` / `paneNotFound` / `uploadNotFound` / `invalidChunk` / `writeFailed` / `remoteFailed`。`CommandFailReason` 新增 `attachmentNotReady`。

## 时序

```
手机                        中转                    桌面 mt-relay                     mt-app
uploadBegin ───────────────▶ 转发 ────────────────▶ 校验 pane(活跃 AI pane)
                                                    建 .part 文件、登记
           ◀─────────────── uploadAck{nextSeq:0} ◀─
uploadChunk{seq:0} ────────▶ 转发 ────────────────▶ 解 base64、追加写(spawn_blocking)
           ◀─────────────── uploadAck{nextSeq:1} ◀─
…（停等，直到累计字节 = size）
                                                    .part → 定名文件 ───────────────▶ 解析 pane 的粘贴目标
                                                                                     本机 / WSL: 后台移进 <项目>/.mini-term/pasted/
                                                                                       本机插 Windows 路径、WSL 插 /mnt/<盘>/… 或 UNC 对应的 Linux 路径
                                                                                     SSH: 后台 upload_paste → 远端路径
                                                    登记 insert_text ◀───────────── 回执(插入文本或失败)
           ◀─────────────── uploadResult{ok} ◀─────
mobileCommand{text, attachments:[id…]} ─▶ 转发 ───▶ 整体校验附件(存在/就绪/同 pane)
                                                    逐个写 带引号路径+空格(开了 bracketed paste 就包起来)，每个之后等 150ms
                                                    写正文(非空时)、等 150ms、写 \r
           ◀─────────────── commandReceipt ◀───────
```

## 桌面端（`crates/mt-relay` + `crates/mt-app`）

- 附件登记表（mt-relay 新模块）：`uploadId → { pane_id, pty_id, 声明大小, 已收字节, next_seq, 半截文件路径, 状态(接收中/落盘中/就绪/失败), insert_text, used, 最近活动时刻 }`。
- 落盘：分块追加写到临时目录下的 `mobile-<毫秒>-<随机>.part`，收齐后改名为 `mobile-<毫秒>-<清洗过的原名>`。文件名清洗：去路径分隔符、`..`、控制字符与 Windows 保留字符，限长，保留扩展名；不覆盖已有文件。写盘一律放 `spawn_blocking`。
- 落到目标位置交给宿主（mt-app）：按 `clipboard::resolve_paste_target` 分支。本机 / WSL：把暂存文件移进 `<项目根>/.mini-term/pasted/`（固定目录，不复用 `remote_paste_dir`；跨卷用流式复制 + 删源，撞名加序号不覆盖；首次写入内容为 `*` 的 `.gitignore`），插入路径：本机原样、盘符项目里的 WSL shell 换 `/mnt/<盘>/…`、WSL 根项目（UNC）换成发行版内的 Linux 路径。SSH：`mt_remote::upload_paste` + `remote_paste_dir`，成功后删本机暂存。文件 I/O 与 SSH 上传都**必须在 mt-app 的 background executor 上跑**（mt-relay 与 mt-remote 共用 `mt-async-io` 运行时，在其任务里调 mt-remote 的阻塞 API 会嵌套 `block_on` panic）。宿主回执带回落地后的本机文件，mt-relay 的登记换成它，取消 / 过期时删的是项目内那份。
- 回收：接收中的上传 120 秒没有新块 → 删半截文件、摘登记；中转断线 → 丢弃所有接收中的上传（就绪的保留，手机重连后还能发）；pane 离开活跃集合 → 摘掉它的全部登记（未发送过的删文件）；就绪未发送的登记 6 小时过期。暂存目录里的残留由临时目录启动时的 24h 清理收尾；已发送、落在项目内 `.mini-term/pasted/` 的文件不自动清理（与 SSH 远程粘贴目录一致，被 `.gitignore` 忽略）。
- `uploadCancel`：未随指令发送过的删文件 + 摘登记；发送过的只摘登记（agent 可能还在读）。
- `mobileCommand` 带附件：写 PTY 前整体校验，任一不可用回 `attachmentNotReady`、整条不写；校验通过后按上面时序写入，标记 `used`。
- 镜像来源改标（`relabel_mobile_sources`）：Claude 落盘的用户文本可能是 `[Image #1] 正文` 或带路径的正文，比对前剔掉 `[Image #N]` 标记与本条指令的附件插入文本，避免这条显示成「桌面」。
- `send_snapshot` 置 `supports_attachments: true`。

## 中转（`relay-server/server`）

- 移动端 `uploadBegin` / `uploadChunk`：桌面在线则转发，离线直接回 `uploadAck { ok: false, nextSeq: 0, reason: desktopOffline }`；`uploadCancel` 在线转发、离线丢弃；`mobileCommand.attachments` 原样透传。
- 桌面端 `uploadAck` / `uploadResult` 直接发给本房间的移动端（不需要订阅关系）。
- 快照转发带上 `supportsAttachments`。
- 日志只记元数据，绝不记 `data`。单条 1 MiB 上限不变。

## 移动端（`mobile/`）

- 回形针按钮在 `.composer-row` 最左（`@` 之前），仅 `supportsAttachments` 时显示；点开隐藏的 `<input type="file" multiple>`（不加 `capture`：iOS/Android 原生选择器自带拍照 / 相册 / 文件三个来源）。
- 附件卡片行在 `.composer-row` 上方：缩略图（图片，`URL.createObjectURL`，用完 revoke）或文件名、大小、进度、× 删除、失败时重试；单文件 > 20 MiB 显示不阻断的提醒。
- 附件状态按 `paneId` 归档（并给 Composer 加 `key={paneId}`，防止深链切 pane 时附件被带到别的 pane）。
- 多个文件按顺序逐个上传；每块收到 ack 再发下一块，15 秒无进展判失败；断线 / 桌面掉线时正在传的判失败（就绪的保留）。
- 读文件用 `file.slice().arrayBuffer()` 逐块编码 base64，绝不 `readAsDataURL` 整个读进内存。
- 图片压缩：长边 > 2048 或体积 > 2 MB 时，`createImageBitmap` + canvas 缩到长边 2048、`toBlob('image/jpeg', 0.85)`；GIF 不动；解码失败（如 HEIC）或压缩结果为空 / 更大时传原文件。不用 `OffscreenCanvas`、`createImageBitmap` 的 resize 选项（构建目标事实下限 Safari 16）。
- 发送：有附件未就绪时禁用发送；全部就绪时正文可为空；`sendMobileCommand(text, attachmentIds)`。回执 `ok` 清掉已发送的附件，`failed` / `unknown` 保留（沿用草稿规则）；`attachmentNotReady` 提示重新添加附件。

## 测试

- 协议：消息形状与往返、旧形状兼容、单块帧预算（已加）；`tests/relayProtocolParity.test.cjs` 对账（已登记 `UploadFailReason`）。
- 中转：新建 `tests/upload_routing.rs`（双向转发、离线即拒、多桌面不串房）；`limits.rs` 加满额分块能完整转发；`no_persistence.rs` 带上传帧跑一遍。
- mt-relay：分块重组、乱序 / 越界 / 超声明大小 / 坏 base64、取消、闲置回收、断线丢弃、附件写入顺序与间隔、未就绪附件整条拒写、文件名清洗。
- 移动端：纯逻辑进 `tests/mobilePureLogic.test.cjs`（分块规划、base64、压缩判定、发送条件 / 回执后清理）。
- E2E：本地中转 + 无头 Chrome + 真 Claude / Codex，验证图片识别、镜像显示与来源改标。

## E2E 结论（2026-12-02，隐藏桌面 + 本地中转 + 有头 Chrome，16 项全过）

1. **Claude Code 2.1.333**：粘贴的图片路径变成 `[Image #1]`，会话 jsonl 里是 base64 `image` 块，不调工具、不弹授权；镜像里这条标为「移动端」。非图片附件以路径文本留在正文里，Claude 用 Read 读——落在 `%TEMP%` 时默认权限模式下要授权，因此改落项目内（见上表）。
2. **Codex 0.152.0**：同样识别成 `[Image #1]`，rollout 里有 `input_image` + `local_image`。
3. 其它 agent（grok / pi / omp / opencode / agy）只保证路径作为文本送达。
4. Windows 本地 pane 里经 ConPTY 的 node 程序收不到 `ESC[200~`（conhost 拆成按键事件再重编码），不影响识别；WSL / SSH pane 能收到完整的 bracketed paste。
5. SSH 远端的 `upload_paste` 有 90 秒整体超时，很大的文件可能传不完（不设上限的代价，失败会如实报 `remoteFailed`）。

## 本期不做

镜像里显示图片缩略图（镜像目前过滤 image 块）、断点续传、桌面传文件给手机、sha256 校验。
