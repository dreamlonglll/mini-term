/**
 * 中转协议 v2 的 TypeScript 手写镜像。
 * 与 relay-server/protocol/src/lib.rs 对齐(serde tag="type" + camelCase 字段);
 * 两侧字段增删必须同步维护。
 */

export const PROTOCOL_VERSION = 2;

/**
 * 附件上传单块的原始字节上限(与 Rust 侧 `UPLOAD_CHUNK_BYTES` 同值):
 * base64 后约 342 KiB,远低于中转对移动端单条消息的 1 MiB 上限。
 */
export const UPLOAD_CHUNK_BYTES = 256 * 1024;

// ── 移动端 → 中转 ──

export interface MobileHello {
  type: 'hello';
  protocolVersion: number;
  /** 扫码首连:一次性配对码 */
  pairingCode?: string;
  /** 重连:长期凭证 */
  credential?: string;
}

/** 订阅某 pane 的对话镜像(进入镜像页) */
export interface MobileSubscribePane {
  type: 'subscribePane';
  paneId: string;
}

/** 退订(返回列表) */
export interface MobileUnsubscribePane {
  type: 'unsubscribePane';
  paneId: string;
}

/** 上拉加载更早的镜像历史 */
export interface MobileRequestMirrorHistory {
  type: 'requestMirrorHistory';
  paneId: string;
  beforeSeq: number;
}

/** 移动端指令:写穿目标 pane 的 PTY(等价桌面敲入并回车),不排队 */
export interface MobileCommandMsg {
  type: 'mobileCommand';
  paneId: string;
  commandId: string;
  text: string;
  /**
   * 随指令送达的已就绪附件(uploadBegin 的 uploadId,按显示顺序)。
   * 桌面端先逐个把附件路径粘进终端,再写正文与回车;有附件时 text 可为空。
   */
  attachments?: string[];
}

/**
 * 重命名会话:改桌面端那个 pane 的自定义标题。
 * 无回执——改没改成看结构增量把新 title 推没推回来。空 title = 清除自定义名。
 */
export interface MobileRenamePane {
  type: 'renamePane';
  paneId: string;
  title: string;
}

/** 发起新 AI 会话:按桌面端配置的具名启动器,在某项目新开一个 tab */
export interface MobileStartAiSession {
  type: 'startAiSession';
  requestId: string;
  projectId: string;
  launcherId: string;
}

/** 请求某项目的本机历史会话列表 */
export interface MobileRequestSessionHistory {
  type: 'requestSessionHistory';
  requestId: string;
  projectId: string;
}

/** 请求某条历史会话的只读正文(beforeSeq 缺省取最近一页,带值取更早一页) */
export interface MobileRequestSessionContent {
  type: 'requestSessionContent';
  requestId: string;
  projectId: string;
  agent: string;
  sessionId: string;
  beforeSeq?: number;
}

/** 基于历史会话发起继续对话(回执复用 startSessionReceipt) */
export interface MobileResumeAiSession {
  type: 'resumeAiSession';
  requestId: string;
  projectId: string;
  agent: string;
  sessionId: string;
}

/** 整组作答里的一道题(镜像 Rust 侧 `QuestionAnswerItem`) */
export interface QuestionAnswerItem {
  /** 单选题长度 1(选兜底项即尾项下标);多选题 1 个或多个下标 */
  optionIndices: number[];
  /**
   * 选中会进输入态的兜底项(Other / Other (type your own) / Type your answer here)时必填的
   * 自定义回答;Codex 的「None of the above」是普通选项,不带
   */
  customText?: string;
}

/**
 * 点选作答 agent 的提问:按镜像消息 seq + 提问身份(questionId)定位提问卡片,
 * 按题序+选项下标选择。桌面端校验该提问仍挂起后向 PTY 注入按键;回执复用
 * commandReceipt,提问已不挂起时 reason = questionNotPending。
 */
export interface MobileAnswerQuestion {
  type: 'answerQuestion';
  paneId: string;
  commandId: string;
  seq: number;
  /** 提问卡片的 questionId:seq 在镜像换绑后会重排,靠它对账 */
  questionId: string;
  questionIndex: number;
  optionIndex: number;
}

/** 整组批量作答 agent 提问(本地草稿表单统一提交,支持单选/多选/Other 自定义文本) */
export interface MobileAnswerQuestionBatch {
  type: 'answerQuestionBatch';
  paneId: string;
  commandId: string;
  seq: number;
  questionId: string;
  answers: QuestionAnswerItem[];
}

/** 移动端可在终端视图下发送的应急特殊按键白名单 */
export type TerminalKey =
  | 'escape'
  | 'ctrlC'
  | 'ctrlD'
  | 'ctrlU'
  | 'tab'
  | 'shiftTab'
  | 'enter'
  | 'backspace'
  | 'space'
  | 'up'
  | 'down'
  | 'left'
  | 'right'
  | 'home'
  | 'end'
  | 'pageUp'
  | 'pageDown'
  | 'keyY'
  | 'keyN'
  | 'keyA'
  | 'digit1'
  | 'digit2'
  | 'digit3'
  | 'digit4';

/** 流式终端的续传游标(与 Rust 侧 `TerminalStreamCursor` 对齐) */
export interface TerminalStreamCursor {
  epoch: number;
  seq: number;
}

/** 切入终端视图：按需订阅活跃 AI pane 的实时终端屏幕快照 */
export interface MobileSubscribeTerminal {
  type: 'subscribeTerminal';
  paneId: string;
}

/** 切入流式终端视图：订阅终端字节流(原生 App 用，PWA 不使用) */
export interface MobileSubscribeTerminalStream {
  type: 'subscribeTerminalStream';
  paneId: string;
  resume?: TerminalStreamCursor;
}

/** 流式终端确认：手机端已应用到指定 (epoch, seq)，推进桌面端流控窗口 */
export interface MobileTerminalStreamAck {
  type: 'terminalStreamAck';
  paneId: string;
  epoch: number;
  seq: number;
}

/** 退出终端视图：退订终端屏幕快照或字节流 */
export interface MobileUnsubscribeTerminal {
  type: 'unsubscribeTerminal';
  paneId: string;
}

/** 在终端视图下发送应急特殊按键（回执复用 commandReceipt） */
export interface MobileSendTerminalKey {
  type: 'sendTerminalKey';
  paneId: string;
  commandId: string;
  key: TerminalKey;
}

/** 在 alt screen 下转发滑动滚动（负数向上、正数向下；回执复用 commandReceipt） */
export interface MobileTerminalScroll {
  type: 'terminalScroll';
  paneId: string;
  commandId: string;
  lines: number;
}

/** 输入框 `@` 文件引用补全请求 */
export interface MobileRequestProjectFiles {
  type: 'requestProjectFiles';
  requestId: string;
  paneId: string;
  query: string;
}

/** 输入框 `/` 技能补全请求 */
export interface MobileRequestProjectSkills {
  type: 'requestProjectSkills';
  requestId: string;
  paneId: string;
}

/**
 * 附件上传开始:uploadId 由移动端生成,后续分块、取消与指令附件都用它引用。
 * 桌面端校验后回 uploadAck(nextSeq = 0);size = 0 的空文件确认后直接回 uploadResult。
 */
export interface MobileUploadBegin {
  type: 'uploadBegin';
  uploadId: string;
  paneId: string;
  /** 原始文件名,只作展示与扩展名参考:落盘名由桌面端生成并清洗 */
  fileName: string;
  mime: string;
  size: number;
}

/** 附件分块:seq 从 0 连续递增,data 为原始字节(≤ UPLOAD_CHUNK_BYTES)的标准 base64 */
export interface MobileUploadChunk {
  type: 'uploadChunk';
  uploadId: string;
  seq: number;
  data: string;
}

/** 取消上传(删除附件卡片时发送),无回执 */
export interface MobileUploadCancel {
  type: 'uploadCancel';
  uploadId: string;
}

/** 移动端对 GUI 会话挂起审批卡片的决策动作 */
export type ApprovalAction =
  | 'allowOnce'
  | 'allowForSession'
  | 'allowWithSuggestion'
  | 'deny'
  | 'cancelTurn';

/** 响应 GUI 会话的工具权限审批或计划审批(回执复用 commandReceipt) */
export interface MobileReplyApproval {
  type: 'replyApproval';
  paneId: string;
  commandId: string;
  requestId: string;
  action: ApprovalAction;
  reason?: string;
  suggestionPayload?: string;
}

/** 停止/打断当前执行中的 AI 回合(回执复用 commandReceipt) */
export interface MobileInterruptSession {
  type: 'interruptSession';
  paneId: string;
  commandId: string;
}

/** 在指定项目新建一个 PC 原生 GUI AI 会话(回执复用 startSessionReceipt) */
export interface MobileStartGuiSession {
  type: 'startGuiSession';
  requestId: string;
  projectId: string;
  driver: string;
}

export type MobileToRelay =
  | MobileHello
  | MobileSubscribePane
  | MobileUnsubscribePane
  | MobileRequestMirrorHistory
  | MobileCommandMsg
  | MobileAnswerQuestion
  | MobileAnswerQuestionBatch
  | MobileRenamePane
  | MobileStartAiSession
  | MobileRequestSessionHistory
  | MobileRequestSessionContent
  | MobileResumeAiSession
  | MobileSubscribeTerminal
  | MobileSubscribeTerminalStream
  | MobileTerminalStreamAck
  | MobileUnsubscribeTerminal
  | MobileSendTerminalKey
  | MobileTerminalScroll
  | MobileRequestProjectFiles
  | MobileRequestProjectSkills
  | MobileUploadBegin
  | MobileUploadChunk
  | MobileUploadCancel
  | MobileReplyApproval
  | MobileInterruptSession
  | MobileStartGuiSession;

// ── 中转 → 移动端 ──

export type MobileRejectReason =
  | 'versionMismatch'
  | 'invalidPairingCode'
  | 'invalidCredential'
  | 'missingAuth';

export interface MobileHelloAck {
  type: 'helloAck';
  protocolVersion: number;
  /** 配对兑换成功时携带新签发的长期凭证;凭证重连时缺省 */
  credential?: string;
  /** 当前连接绑定的桌面端标识(多桌面端中转总是下发;旧中转缺省) */
  desktopId?: string;
  /** 桌面端展示名(桌面端握手时上报;缺省时 UI 回落默认名称) */
  desktopName?: string;
}

export interface MobileHelloReject {
  type: 'helloReject';
  reason: MobileRejectReason;
}

/** 已建立的连接被吊销(新设备顶替/桌面端重置),应清除本地凭证并提示重新扫码 */
export interface MobileRevoked {
  type: 'revoked';
}

// ── 活跃 AI 会话结构 ──

export interface MobilePane {
  paneId: string;
  title: string;
  /** 与桌面端 PaneStatus 一致:"ai-working" | "ai-idle" | "error" */
  status: string;
  /**
   * 有事等用户处理(agent 提问待答/等待授权批准),桌面端黄灯的投影;
   * 与 status 正交。旧桌面端不发、旧中转会把它吃掉——缺省按 false 处理。
   */
  needsAttention?: boolean;
  /**
   * 该 pane 在桌面端进程内累计的「AI 任务完成」次数(单调递增,桌面端重启归零)。
   * 原生移动端据此发「任务完成」系统通知;PWA 目前不用。0 不上 wire,缺省按 0 处理。
   */
  doneSeq?: number;
  /** 会话宿主种类: "agent" = 桌面原生 GUI 会话(无终端可切换);缺省 / "terminal" = 终端会话 */
  sessionKind?: string;
  /** GUI 会话底层驱动标识("claude" | "codex" | "agy"),终端会话缺省 */
  driver?: string;
}

export interface MobileProject {
  projectId: string;
  name: string;
  /** 处于 AI 会话中的 pane;v2 起没有活跃会话的项目也进快照,此时为空数组 */
  panes: MobilePane[];
  /** 能否在此项目发起新会话(桌面端判定:SSH 远程 / WSL 根项目为 false) */
  canStartSession: boolean;
  /**
   * 该项目在桌面端项目树里的祖先分组名链(根→父),顶层项目为空/缺省。
   * 快照里的项目已按桌面端树序排列,顺序渲染 + 这条链即可还原分组层级。
   * 旧桌面端不发、旧中转会把它吃掉 —— 两种情况都缺省,列表退化为平铺。
   */
  groupPath?: string[];
}

/** 可用的 AI 启动器:只有 id 与展示名,命令与 shell 永远留在桌面端 */
export interface MobileLauncher {
  id: string;
  name: string;
}

/** 桌面端可用的 GUI 会话驱动(本机已探测到的 CLI,供手机端 `+` 直接发起 GUI 会话) */
export interface MobileGuiDriver {
  id: string;
  name: string;
}

/** 桌面端在线状态(握手成功后立即推一次,此后变化或桌面端改名重连时推送) */
export interface MobilePresence {
  type: 'presence';
  desktopOnline: boolean;
  /** 桌面端最新展示名(改名重连时更新) */
  desktopName?: string;
}

export interface MobileSessionsSnapshot {
  type: 'sessionsSnapshot';
  projects: MobileProject[];
  launchers: MobileLauncher[];
  /** 桌面端是否支持「历史会话展示与继续对话」(旧桌面端缺省 false) */
  supportsHistory?: boolean;
  /** 桌面端是否支持「终端视图与应急按键」(旧桌面端 / 旧中转缺省 false) */
  supportsTerminalView?: boolean;
  /** 桌面端是否支持「@ 文件引用与 / 技能补全」(旧桌面端 / 旧中转缺省 false) */
  supportsInputAssist?: boolean;
  /** 桌面端是否支持「输入框附件上传」(旧桌面端 / 旧中转缺省 false,缺省时不显示附件入口) */
  supportsAttachments?: boolean;
  /** 桌面端是否支持「提问卡片整组批量作答(含多选与自定义文本)」(旧桌面端 / 旧中转缺省 false) */
  supportsQuestionBatch?: boolean;
  /** 本机探测到的可用 GUI 会话驱动名单(旧桌面端 / 旧中转缺省为空) */
  guiDrivers?: MobileGuiDriver[];
  /** 桌面端是否支持「PC 原生 GUI 会话」(旧桌面端 / 旧中转缺省 false) */
  supportsAgentSessions?: boolean;
  /** 桌面端是否支持「终端字节流 + 手机端本地模拟器」(旧桌面端 / 旧中转缺省 false) */
  supportsTerminalStream?: boolean;
}

export interface MobileSessionsDelta {
  type: 'sessionsDelta';
  upserts: MobileProject[];
  removedProjectIds: string[];
}

// ── 对话镜像 ──

/** agent 提问的一个选项 */
export interface MirrorQuestionOption {
  label: string;
  /** 中转总会带上这个键(Rust 侧 `#[serde(default)]` 不 skip),没有简述时为空串 */
  description: string;
}

/** agent 提问的一道题(一次提问可含多题,TUI 逐题推进) */
export interface MirrorQuestionItem {
  question: string;
  /** 短标签(如「作答方式」);中转总会带上这个键,没有时为空串 */
  header: string;
  options: MirrorQuestionOption[];
  /**
   * 多选题(中转总会带上这个键):桌面端与中转都支持 `supportsQuestionBatch` 时可在卡片内勾选后
   * 整组提交,否则回退到终端视图作答;多选题不追加自定义兜底项
   */
  multiSelect: boolean;
  /** GUI 会话提问是否允许填写选项之外的自定义回答(无选项的纯填空题恒为 true) */
  allowOther?: boolean;
  /** 自定义手填框占位文案(缺省由前端使用本地化默认文案) */
  placeholder?: string;
}

/** 审批请求附带的协议进阶放行建议 */
export interface MirrorApprovalSuggestion {
  label: string;
  payloadJson: string;
}

/** GUI 会话挂起中的工具权限审批或计划审批卡片 */
export interface MirrorApproval {
  requestId: string;
  /** "tool" | "plan" */
  approvalKind: string;
  toolName: string;
  title: string;
  detail?: string;
  path?: string;
  reason?: string;
  suggestions?: MirrorApprovalSuggestion[];
  availableDecisions?: string[];
}

/** 镜像中的一条消息。seq 在一次绑定内从 0 连续递增,分页以此为锚 */
export interface MirrorMessage {
  seq: number;
  /** "desktop"(桌面输入)| "assistant"(AI 回复)| "mobile"(移动端指令) */
  source: string;
  content: string;
  timestamp: string;
  /**
   * 消息种类:缺省 = 普通文本;"question" = agent 提问卡片(questions/questionId
   * 随行);"questionAnswered" = 已作答标记(refSeq 指向提问消息,labels 为逐题
   * 选中项,为空 = 打断/旧版记录给不出选中项;content 只是纯文本兜底);
   * "tool" = agent 的一次工具调用(source 为 "assistant",toolName/toolTarget
   * 随行,content 是兜底文本 "{toolName} {toolTarget}";提问类工具不在此列,
   * 仍走 question 卡片)。
   * 旧桌面端不发、旧中转会把这些字段吃掉——缺省一律按普通文本渲染 content。
   */
  kind?: string;
  questions?: MirrorQuestionItem[];
  /** kind=question 时该次提问的稳定身份,作答请求带回它对账 */
  questionId?: string;
  refSeq?: number;
  labels?: string[];
  /** kind="tool" 时的工具名原文(Bash / Edit / shell / apply_patch …) */
  toolName?: string;
  /** kind="tool" 时的一行目标摘要(文件路径 / 命令首行 / 搜索词…),可缺省 */
  toolTarget?: string;
  /** kind="tool" 时的实时状态("running" | "waitingApproval" | "completed" | "failed" | "denied" | "interrupted") */
  toolStatus?: string;
  /** kind="approval" 时的结构化审批卡片载荷 */
  approval?: MirrorApproval;
  /** kind="approvalResolved" 时的审批结果 */
  approvalOutcome?: string;
}

export interface MobileMirrorSnapshot {
  type: 'mirrorSnapshot';
  paneId: string;
  messages: MirrorMessage[];
  hasMore: boolean;
}

export interface MobileMirrorAppend {
  type: 'mirrorAppend';
  paneId: string;
  messages: MirrorMessage[];
}

export interface MobileMirrorUpsert {
  type: 'mirrorUpsert';
  paneId: string;
  messages: MirrorMessage[];
}

export interface MobileMirrorHistory {
  type: 'mirrorHistory';
  paneId: string;
  messages: MirrorMessage[];
  hasMore: boolean;
}

/** 被订阅的 pane 已关闭/AI 会话结束 */
export interface MobilePaneClosed {
  type: 'paneClosed';
  paneId: string;
}

export type CommandFailReason =
  | 'desktopOffline'
  | 'paneNotFound'
  | 'writeFailed'
  | 'questionNotPending'
  | 'attachmentNotReady'
  | 'interactionNotPending'
  | 'notSupported';

/** 指令回执:ok = 已写入桌面终端(AI 真正接收以镜像回流为准) */
export interface MobileCommandReceipt {
  type: 'commandReceipt';
  paneId: string;
  commandId: string;
  ok: boolean;
  reason?: CommandFailReason;
}

export type StartSessionFailReason =
  | 'desktopOffline'
  | 'projectNotFound'
  | 'launcherNotFound'
  | 'notSupported'
  | 'spawnFailed'
  | 'sessionNotFound'
  | 'resumeUnsupported';

/** 发起/恢复回执:ok = pane 已建且命令已写入(AI 是否真起来以会话出现在列表为准) */
export interface MobileStartSessionReceipt {
  type: 'startSessionReceipt';
  requestId: string;
  ok: boolean;
  paneId?: string;
  reason?: StartSessionFailReason;
}

/** 移动端可见的一条历史会话摘要(仅本机宿主来源) */
export interface MobileHistorySession {
  sessionId: string;
  agent: string;
  agentLabel: string;
  title: string;
  timestamp: string;
  canResume: boolean;
  /** 若该会话此刻正跑在桌面端某个活跃 AI pane 里,携带其 paneId */
  livePaneId?: string;
}

export type HistoryFailReason =
  | 'desktopOffline'
  | 'projectNotFound'
  | 'notSupported'
  | 'sessionNotFound'
  | 'unsupportedAgent'
  | 'readFailed';

export interface MobileSessionHistory {
  type: 'sessionHistory';
  requestId: string;
  projectId: string;
  ok: boolean;
  sessions: MobileHistorySession[];
  reason?: HistoryFailReason;
}

export interface MobileSessionContent {
  type: 'sessionContent';
  requestId: string;
  projectId: string;
  sessionId: string;
  ok: boolean;
  messages: MirrorMessage[];
  hasMore: boolean;
  reason?: HistoryFailReason;
}

// ── 终端视图与输入辅助 ──

export type AssistFailReason =
  | 'desktopOffline'
  | 'paneNotFound'
  | 'notSupported'
  | 'readFailed';

export interface TerminalSpan {
  text: string;
  /** `"ansi:0"`..`"ansi:15"` 或 `"#rrggbb"`；省略表示默认前景色 */
  fg?: string;
  /** `"ansi:0"`..`"ansi:15"` 或 `"#rrggbb"`；省略表示默认背景色 */
  bg?: string;
  bold?: boolean;
  dim?: boolean;
  inverse?: boolean;
}

export interface TerminalLine {
  spans?: TerminalSpan[];
  /** 本行是否为上一行的软换行续行（文本重排模式据此合并自然段） */
  wrapped?: boolean;
}

export interface MobileTerminalScreen {
  type: 'terminalScreen';
  paneId: string;
  cols: number;
  rows: number;
  cursorRow: number;
  cursorCol: number;
  cursorVisible: boolean;
  altScreen: boolean;
  /** 中转总会带上这个键(空屏为空数组) */
  lines: TerminalLine[];
}

/** 流式终端全量快照（重置手机端模拟器，原生 App 用，PWA 不使用） */
export interface MobileTerminalStreamReset {
  type: 'terminalStreamReset';
  paneId: string;
  epoch: number;
  seq: number;
  cols: number;
  rows: number;
  /** 标准 base64 编码的 VT 重建字节 */
  data: string;
}

/** 流式终端增量字节流（原生 App 用，PWA 不使用） */
export interface MobileTerminalStreamData {
  type: 'terminalStreamData';
  paneId: string;
  epoch: number;
  seq: number;
  endSeq: number;
  /** 标准 base64 编码的增量字节 */
  data: string;
  /** 应用完本段后是否强制释放未闭合的同步块 */
  syncRelease?: boolean;
}

/** 流式终端安静期屏幕摘要（16 位十六进制，用于分叉检测） */
export interface MobileTerminalStreamDigest {
  type: 'terminalStreamDigest';
  paneId: string;
  epoch: number;
  seq: number;
  digest: string;
}

export interface MobileProjectFile {
  path: string;
}

export interface MobileProjectFiles {
  type: 'projectFiles';
  requestId: string;
  paneId: string;
  ok: boolean;
  /** 中转总会带上这个键(失败时为空数组) */
  files: MobileProjectFile[];
  truncated?: boolean;
  reason?: AssistFailReason;
}

export interface MobileSkillItem {
  name: string;
  description?: string;
  source?: string;
}

export interface MobileProjectSkills {
  type: 'projectSkills';
  requestId: string;
  paneId: string;
  ok: boolean;
  /** 技能命令前缀(`/` 或 Codex 的 `$`);中转总会带上这个键,失败时为空串 */
  prefix: string;
  /** 中转总会带上这个键(失败时为空数组) */
  skills: MobileSkillItem[];
  reason?: AssistFailReason;
}

// ── 附件上传 ──

export type UploadFailReason =
  | 'desktopOffline'
  | 'paneNotFound'
  | 'uploadNotFound'
  | 'invalidChunk'
  | 'writeFailed'
  | 'remoteFailed';

/**
 * 上传进度确认:uploadBegin 的确认 nextSeq = 0,第 n 块的确认 nextSeq = n + 1。
 * 收到确认才发下一块(停等)。ok = false 时本次上传作废,可整份重传。
 */
export interface MobileUploadAck {
  type: 'uploadAck';
  uploadId: string;
  ok: boolean;
  /** 中转总会带上这个键(失败时为 0) */
  nextSeq: number;
  reason?: UploadFailReason;
}

/** 附件已就绪(桌面端已落到目标位置,可随指令发送)或落盘失败;detail 为可选错误原文 */
export interface MobileUploadResult {
  type: 'uploadResult';
  uploadId: string;
  ok: boolean;
  reason?: UploadFailReason;
  detail?: string;
}

export type RelayToMobile =
  | MobileHelloAck
  | MobileHelloReject
  | MobileRevoked
  | MobilePresence
  | MobileSessionsSnapshot
  | MobileSessionsDelta
  | MobileMirrorSnapshot
  | MobileMirrorAppend
  | MobileMirrorUpsert
  | MobileMirrorHistory
  | MobilePaneClosed
  | MobileCommandReceipt
  | MobileStartSessionReceipt
  | MobileSessionHistory
  | MobileSessionContent
  | MobileTerminalScreen
  | MobileTerminalStreamReset
  | MobileTerminalStreamData
  | MobileTerminalStreamDigest
  | MobileProjectFiles
  | MobileProjectSkills
  | MobileUploadAck
  | MobileUploadResult;
