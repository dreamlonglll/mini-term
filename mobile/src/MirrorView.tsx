import {
  type ChangeEvent,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  type Attachment,
  addAttachments,
  attachmentSendGate,
  clearCommandReceipt,
  closeMirror,
  interruptSession,
  loadOlderMirror,
  requestProjectFiles,
  requestProjectSkills,
  selectLinkDown,
  sendMobileCommand,
  setMirrorViewMode,
  useAssistStore,
  useRelayStore,
  useUploadStore,
} from './relay';
import { draftAfterReceipt } from './relay/commandSlot';
import { AttachmentStrip, NewlineIcon, PaperclipIcon } from './ComposerAttachments';
import { ComposerMenu, type ComposerMenuItem } from './ComposerMenu';
import { useT } from './i18n';
import { RenameSheet } from './RenameSheet';
import { isAtBottom, MirrorRowList, MirrorSkeleton } from './MirrorContent';
import { TerminalView } from './TerminalView';
import {
  buildMirrorRows,
  hasActiveApproval,
  hasAnswerableQuestion,
  resolveMirrorActivity,
  type MirrorRow,
} from './mirrorRows';
import {
  buildSlashAssistItems,
  detectAssistTrigger,
  extendReplacementEndForTrailingSpace,
  filterSkills,
  formatSlashEntryInsertion,
  isSkillReloadCommand,
  type BuiltinSlashCommand,
  type SlashAssistEntry,
} from './inputAssist';
import type { MirrorMessage, MobileSkillItem } from './protocol';

/** 镜像滚动区尾部的轻量状态指示:working = AI 工作中;answer = 等你作答;approval = 等你审批 */
type ScrollIndicator = 'working' | 'answer' | 'approval';

/**
 * 当前镜像 pane 的状态字符串与待处理位,取自会话列表结构快照。
 * 拆成两个标量 selector,store 每次推送 projects 时值没变就不触发重渲染。
 */
function selectPaneStatus(s: ReturnType<typeof useRelayStore.getState>): string | null {
  const m = s.mirror;
  if (!m) return null;
  for (const project of s.projects) {
    const pane = project.panes.find((p) => p.paneId === m.paneId);
    if (pane) return pane.status;
  }
  return null;
}

function selectPaneAttention(s: ReturnType<typeof useRelayStore.getState>): boolean {
  const m = s.mirror;
  if (!m) return false;
  for (const project of s.projects) {
    const pane = project.panes.find((p) => p.paneId === m.paneId);
    if (pane) return pane.needsAttention === true;
  }
  return false;
}

function selectPaneSessionKind(s: ReturnType<typeof useRelayStore.getState>): string | undefined {
  const m = s.mirror;
  if (!m) return undefined;
  for (const project of s.projects) {
    const pane = project.panes.find((p) => p.paneId === m.paneId);
    if (pane) return pane.sessionKind;
  }
  return m.sessionKind;
}

/**
 * 尾部状态行。按状态换 key 重新挂载,每次切换都自下而上滑入——方向性位移,
 * 不做从透明起播的淡入(深色背景上读起来像闪烁)。
 */
const ActivityIndicator = memo(function ActivityIndicator({ kind }: { kind: ScrollIndicator }) {
  const t = useT();
  if (kind === 'working') {
    return (
      <div className="mirror-activity is-working" role="status">
        <span className="activity-dots" aria-hidden="true">
          <span />
          <span />
          <span />
        </span>
        <span>{t('mirror.activity.working')}</span>
      </div>
    );
  }
  return (
    <div className="mirror-activity is-answer" role="status">
      <span aria-hidden="true">↑</span>
      <span>
        {t(
          kind === 'approval'
            ? 'mirror.activity.answerApproval'
            : 'mirror.activity.answerQuestion',
        )}
      </span>
    </div>
  );
});

/**
 * 输入区上方常驻引导卡:AI 处于待确认/授权状态且无法映射到问答卡片时,
 * 固定悬浮在消息区与输入框之间(不随消息滚动消失),一键引导至「终端」回答。
 */
const TerminalGuideBanner = memo(function TerminalGuideBanner({
  canOpenTerminal,
  onOpenTerminal,
}: {
  canOpenTerminal: boolean;
  onOpenTerminal: () => void;
}) {
  const t = useT();
  const content = (
    <>
      <span className="activity-badge" aria-hidden="true">
        !
      </span>
      <span className="activity-text">
        <span className="activity-title">{t('mirror.activity.attention')}</span>
        <span className="activity-hint">
          {t(
            canOpenTerminal
              ? 'mirror.activity.attentionHint'
              : 'mirror.activity.attentionDesktopHint',
          )}
        </span>
      </span>
      {canOpenTerminal && (
        <span className="terminal-guide-cta">
          {t('mirror.activity.openTerminal')} <span aria-hidden="true">›</span>
        </span>
      )}
    </>
  );

  return (
    <div className="terminal-guide-bar" role="status">
      {canOpenTerminal ? (
        <button type="button" className="terminal-guide-card is-clickable" onClick={onOpenTerminal}>
          {content}
        </button>
      ) : (
        <div className="terminal-guide-card">{content}</div>
      )}
    </div>
  );
});

/**
 * 空对话态的居中引导卡:无会话记录(如 opencode / SSH 远程 / 首轮待授权)且 AI 等待确认/授权时,
 * 替代冷冰冰的「暂无消息记录」,直接说明并引导前往「终端」回答。
 */
const TerminalGuideEmptyCard = memo(function TerminalGuideEmptyCard({
  canOpenTerminal,
  onOpenTerminal,
}: {
  canOpenTerminal: boolean;
  onOpenTerminal: () => void;
}) {
  const t = useT();
  return (
    <div className="terminal-guide-empty" role="status">
      <div className="terminal-guide-empty-card">
        <span className="terminal-guide-empty-badge" aria-hidden="true">
          !
        </span>
        <div className="terminal-guide-empty-title">
          {t('mirror.activity.emptyAttentionTitle')}
        </div>
        <div className="terminal-guide-empty-hint">
          {t(
            canOpenTerminal
              ? 'mirror.activity.emptyAttentionHint'
              : 'mirror.activity.emptyAttentionDesktopHint',
          )}
        </div>
        {canOpenTerminal && (
          <button type="button" className="terminal-guide-empty-btn" onClick={onOpenTerminal}>
            {t('mirror.activity.emptyOpenTerminal')}
          </button>
        )}
      </div>
    </div>
  );
});

const NO_ATTACHMENTS: Attachment[] = [];

/**
 * 镜像底部的指令输入区:支持 `@` 文件引用、`/` 技能补全与附件上传；桌面离线/会话结束置灰。
 * 由 MirrorView 按 paneId 加 key 挂载:深链切 pane 时整个重建,草稿与附件不会串到别的 pane。
 */
const CommandComposer = memo(function CommandComposer() {
  const t = useT();
  // 细粒度订阅:只关心开关、paneId、输入辅助能力与发送回执,AI 推新消息时不打扰正在输入的输入框
  const paneId = useRelayStore((s) => s.mirror?.paneId ?? '');
  const isAgentSession = useRelayStore((s) => s.mirror?.sessionKind === 'agent');
  const paneStatus = useRelayStore(selectPaneStatus);
  const mirrorAvailable = useRelayStore((s) => s.mirror !== null && !s.mirror.closed);
  const receipt = useRelayStore((s) => s.mirror?.receipt ?? null);
  const sending = useRelayStore((s) => s.mirror?.pendingCommandId != null);
  const desktopOnline = useRelayStore((s) => s.desktopOnline);
  const supportsInputAssist = useRelayStore((s) => s.supportsInputAssist);
  const supportsAttachments = useRelayStore((s) => s.supportsAttachments);
  const supportsAgentSessions = useRelayStore((s) => s.supportsAgentSessions);
  // 与中转的链路在重连:输入框照常可写(草稿不丢、键盘不收起),只是发不出去
  const linkDown = useRelayStore(selectLinkDown);

  const filesState = useAssistStore((s) => s.files);
  const skillsState = useAssistStore((s) => s.skills);
  // 附件按 paneId 归档在独立 store:上传进度一块一更新,只重渲染输入区
  const paneAttachments = useUploadStore((s) => s.byPane[paneId] ?? NO_ATTACHMENTS);
  // 桌面端不支持附件(旧桌面端 / 旧中转)时整个忽略:不显示、不随指令发、不挡发送
  const attachments = supportsAttachments ? paneAttachments : NO_ATTACHMENTS;

  const [text, setText] = useState('');
  const [caret, setCaret] = useState(0);
  const [dismissedKey, setDismissedKey] = useState<string | null>(null);
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  /** 物理 Shift 是否按着。不看回车事件的 shiftKey:软键盘的大写状态可能也算进去,那样就发不出去了 */
  const shiftDown = useRef(false);
  /** 最近一次发出去、还没等到落定的指令:回执对上它才决定草稿去留 */
  const inflight = useRef<{ commandId: string; text: string } | null>(null);

  const disabled = !mirrorAvailable || desktopOnline === false;
  const sendBlocked = disabled || linkDown || sending;
  const assistEnabled = supportsInputAssist && !disabled && !linkDown;
  // 重连中也能选文件:排队等链路恢复后再传
  const attachEnabled = supportsAttachments && !disabled && paneId !== '';
  const sendGate = attachmentSendGate(text, attachments);
  // 链路不通(重连中 / 桌面端离线)时还有排队的附件(含断线时自动重排回来的):恢复后会自动继续
  const attachWaitingForLink =
    (linkDown || desktopOnline === false) && attachments.some((a) => a.state === 'queued');

  const rawTrigger = useMemo(
    () => (assistEnabled ? detectAssistTrigger(text, caret) : null),
    [assistEnabled, text, caret],
  );
  const triggerKey = rawTrigger
    ? `${rawTrigger.kind}:${rawTrigger.start}:${rawTrigger.query}`
    : null;
  const trigger = rawTrigger && triggerKey !== dismissedKey ? rawTrigger : null;

  // 切出触发词或清空文本时重置手动关闭记录
  useEffect(() => {
    if (!rawTrigger && dismissedKey !== null) {
      setDismissedKey(null);
    }
  }, [rawTrigger, dismissedKey]);

  // 触发 `@` 文件检索（150ms 防抖）或 `/`·`$` 技能加载（按 pane 缓存）
  useEffect(() => {
    if (!trigger || !paneId) return;
    setActiveIndex(0);
    if (trigger.kind === 'file') {
      const timer = setTimeout(() => {
        requestProjectFiles(paneId, trigger.query);
      }, 150);
      return () => clearTimeout(timer);
    }
    requestProjectSkills(paneId);
  }, [trigger?.kind, trigger?.query, paneId]);

  const builtinSlashCommands = useMemo<BuiltinSlashCommand[]>(
    () => [
      { name: 'compact', description: t('mirror.assist.cmdCompact') },
      { name: 'clear', description: t('mirror.assist.cmdClear') },
      { name: 'model', description: t('mirror.assist.cmdModel') },
    ],
    [t],
  );

  const slashItems = useMemo<SlashAssistEntry[]>(() => {
    if (!trigger || trigger.kind !== 'slash') return [];
    const list = skillsState && skillsState.paneId === paneId ? skillsState.skills : [];
    return buildSlashAssistItems(list, builtinSlashCommands, trigger.query, trigger.atMessageStart);
  }, [trigger, skillsState, paneId, builtinSlashCommands]);

  const matchedSkills = useMemo(() => {
    if (!trigger || trigger.kind !== 'skill') return [];
    if (!skillsState || skillsState.paneId !== paneId) return [];
    return filterSkills(skillsState.skills, trigger.query);
  }, [trigger, skillsState, paneId]);

  const fileItems =
    trigger?.kind === 'file' && filesState && filesState.paneId === paneId ? filesState.files : [];
  const candidateCount =
    trigger?.kind === 'file'
      ? fileItems.length
      : trigger?.kind === 'slash'
        ? slashItems.length
        : matchedSkills.length;

  useEffect(() => {
    if (activeIndex >= candidateCount && candidateCount > 0) {
      setActiveIndex(0);
    }
  }, [activeIndex, candidateCount]);

  // 回执短暂展示后自动清除;「结果未知」要用户回头确认,留得最久
  useEffect(() => {
    if (!receipt) return;
    const ms = receipt.status === 'ok' ? 2500 : receipt.status === 'failed' ? 5000 : 9000;
    const timer = setTimeout(clearCommandReceipt, ms);
    return () => clearTimeout(timer);
  }, [receipt]);

  // 指令落定:草稿只在确定写入成功、且用户这期间没改过时才清;失败 / 结果未知原样留在
  // 输入框里,用户检查后可手动重发(结果未知可能已执行,绝不自动重发)
  useEffect(() => {
    const sent = inflight.current;
    if (!receipt || !sent || receipt.commandId !== sent.commandId) return;
    inflight.current = null;
    const next = draftAfterReceipt(text, sent.text, receipt.status);
    if (receipt.status === 'ok' && paneId && isSkillReloadCommand(sent.text)) {
      requestProjectSkills(paneId, true);
    }
    if (next !== text) {
      setText(next);
      setCaret(0);
      setDismissedKey(null);
    }
  }, [receipt, text, paneId]);

  // 输入框随内容自增高（最多 6 行）
  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.style.height = 'auto';
    // 空输入停在 rows=1 的自然高度：空 textarea 的 scrollHeight 把占位文字也算进去，
    // 窄屏上占位文字一折行，输入框就成了两行高
    if (!text) return;
    const line = parseFloat(getComputedStyle(el).lineHeight) || 20;
    // border-box 下 height 含边框而 scrollHeight 不含，补上，否则单行内容也能滚动 2px
    const border = el.offsetHeight - el.clientHeight;
    el.style.height = `${Math.min(el.scrollHeight, line * 6 + 16) + border}px`;
  }, [text]);

  const applyReplacement = useCallback((start: number, end: number, inserted: string) => {
    setText((prev) => {
      const replaceEnd = extendReplacementEndForTrailingSpace(prev, end, inserted);
      return prev.slice(0, start) + inserted + prev.slice(replaceEnd);
    });
    const nextCaret = start + inserted.length;
    setCaret(nextCaret);
    setDismissedKey(null);
    requestAnimationFrame(() => {
      const el = inputRef.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(nextCaret, nextCaret);
      // 代码改文本不会自动滚动:超过可见行数时把末尾新行带进视野
      if (nextCaret === el.value.length) el.scrollTop = el.scrollHeight;
    });
  }, []);

  const pickFile = useCallback(
    (path: string) => {
      if (!trigger) return;
      const formatted = /\s/.test(path) ? `@"${path}" ` : `@${path} `;
      applyReplacement(trigger.start, trigger.end, formatted);
    },
    [trigger, applyReplacement],
  );

  const pickSlashEntry = useCallback(
    (entry: SlashAssistEntry) => {
      if (!trigger) return;
      const prefix = skillsState?.paneId === paneId && skillsState.prefix ? skillsState.prefix : '/';
      applyReplacement(trigger.start, trigger.end, formatSlashEntryInsertion(entry, prefix));
    },
    [trigger, skillsState, paneId, applyReplacement],
  );

  const pickSkill = useCallback(
    (skill: MobileSkillItem) => {
      if (!trigger) return;
      const prefix = skillsState?.paneId === paneId && skillsState.prefix ? skillsState.prefix : '/';
      applyReplacement(trigger.start, trigger.end, `${prefix}${skill.name} `);
    },
    [trigger, skillsState, paneId, applyReplacement],
  );

  /** 选中浮层里高亮的那一项(Tab / 物理键盘回车) */
  const pickActiveCandidate = () => {
    if (trigger?.kind === 'file') {
      const item = fileItems[activeIndex];
      if (item) pickFile(item.path);
    } else if (trigger?.kind === 'slash') {
      const entry = slashItems[activeIndex];
      if (entry) pickSlashEntry(entry);
    } else {
      const skill = matchedSkills[activeIndex];
      if (skill) pickSkill(skill);
    }
  };

  /** 手机虚拟键盘免切符号页：一键在光标处插入 `@` 或 `/` 并立即呼出补全浮层。 */
  const insertTriggerChar = useCallback(
    (ch: '@' | '/') => {
      if (!assistEnabled) return;
      const el = inputRef.current;
      const start = el?.selectionStart ?? text.length;
      const end = el?.selectionEnd ?? text.length;
      const needSpace = start > 0 && !/\s/.test(text[start - 1]);
      const inserted = needSpace ? ` ${ch}` : ch;
      applyReplacement(start, end, inserted);
    },
    [assistEnabled, text, applyReplacement],
  );

  /** 在光标处换行。软键盘的回车键已经是「发送」,换行从「+」菜单走。 */
  const insertNewline = () => {
    const el = inputRef.current;
    applyReplacement(el?.selectionStart ?? text.length, el?.selectionEnd ?? text.length, '\n');
  };

  // 发出去之前不清空输入框:等回执说写进去了才清(见上面的落定 effect)。
  // 附件全部就绪才能发,正文可空;附件的去留由 upload.ts 按回执处理
  const submit = () => {
    if (sendBlocked || sendGate !== 'ok') return;
    const commandId = sendMobileCommand(
      text,
      attachments.map((a) => a.uploadId),
    );
    if (commandId) inflight.current = { commandId, text };
  };

  /**
   * 回车 = 发送(没有发送按钮,这是唯一入口)。触屏上键帽写的就是「发送」,补全浮层开着也照发,
   * 候选用点的;鼠标 / 物理键盘为主的设备上,浮层开着时回车先选中高亮的候选。
   */
  const onEnter = () => {
    if (trigger && candidateCount > 0 && !window.matchMedia('(pointer: coarse)').matches) {
      pickActiveCandidate();
      return;
    }
    submit();
  };

  // 部分安卓输入法的回车不发 key=Enter 的 keydown(只有 229),而是直接要求插入换行:
  // 在 beforeinput 里接住。按住物理 Shift 的换行放行
  const onEnterRef = useRef(onEnter);
  onEnterRef.current = onEnter;
  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    const onBeforeInput = (e: InputEvent) => {
      if (e.inputType !== 'insertLineBreak' || e.isComposing || shiftDown.current) return;
      e.preventDefault();
      onEnterRef.current();
    };
    el.addEventListener('beforeinput', onBeforeInput);
    return () => el.removeEventListener('beforeinput', onBeforeInput);
  }, []);

  /** 「+」菜单里点附件:在这次点击(用户手势)里同步打开系统文件选择器 */
  const openFilePicker = () => {
    if (!attachEnabled) return;
    fileInputRef.current?.click();
  };

  const onFilesPicked = (e: ChangeEvent<HTMLInputElement>) => {
    const input = e.currentTarget;
    // 先拷出来再清空:清 value 会连带清空 FileList;清空是为了能再次选同一个文件
    const files = input.files ? Array.from(input.files) : [];
    input.value = '';
    if (files.length > 0 && paneId) addAttachments(paneId, files);
  };

  let notice: { text: string; tone: 'ok' | 'fail' | 'unknown' } | null = null;
  if (receipt) {
    switch (receipt.status) {
      case 'ok':
        notice = {
          text: t(isAgentSession ? 'mirror.agentReceiptOk' : 'mirror.receiptOk'),
          tone: 'ok',
        };
        break;
      case 'failed':
        notice = { text: t(`mirror.receiptFail.${receipt.reason ?? 'writeFailed'}`), tone: 'fail' };
        break;
      case 'unknown':
        notice = { text: t(`mirror.receiptUnknown.${receipt.cause}`), tone: 'unknown' };
        break;
    }
  }
  const canStopAgent =
    isAgentSession &&
    supportsAgentSessions &&
    paneStatus === 'ai-working' &&
    !disabled &&
    !linkDown;

  const assistLoading =
    trigger?.kind === 'file'
      ? !filesState || filesState.paneId !== paneId || filesState.loading
      : !skillsState || skillsState.paneId !== paneId || skillsState.loading;
  const assistError =
    trigger?.kind === 'file'
      ? filesState?.paneId === paneId
        ? filesState.error
        : null
      : skillsState?.paneId === paneId
        ? skillsState.error
        : null;
  const skillPrefix =
    skillsState?.paneId === paneId && skillsState.prefix ? skillsState.prefix : '/';

  const skillSourceLabel = (source?: string) => {
    if (source === 'project') return t('mirror.assist.sourceProject');
    if (source === 'user') return t('mirror.assist.sourceUser');
    if (source === 'system') return t('mirror.assist.sourceSystem');
    return source ?? '';
  };

  // 「+」菜单:附件(系统选择器自带拍照 / 相册 / 文件三个来源)、`@` 文件引用、`/` 命令与技能、换行
  const menuItems: ComposerMenuItem[] = [];
  if (supportsAttachments) {
    menuItems.push({
      key: 'attach',
      icon: <PaperclipIcon />,
      label: t('mirror.attach.add'),
      enabled: attachEnabled,
      onSelect: openFilePicker,
    });
  }
  if (supportsInputAssist) {
    menuItems.push(
      {
        key: 'file',
        icon: '@',
        label: t('mirror.assist.filesTitle'),
        enabled: assistEnabled,
        onSelect: () => insertTriggerChar('@'),
      },
      {
        key: 'slash',
        icon: '/',
        label: t('mirror.assist.commandsTitle'),
        enabled: assistEnabled,
        onSelect: () => insertTriggerChar('/'),
      },
    );
  }

  menuItems.push({
    key: 'newline',
    icon: <NewlineIcon />,
    label: t('mirror.composerMenu.newline'),
    enabled: !disabled,
    onSelect: insertNewline,
  });

  return (
    <div className="composer">
      {sending && <div className="composer-sending" aria-hidden="true" />}
      <span className="composer-sr" role="status">
        {sending ? t('mirror.sending') : ''}
      </span>
      {trigger && (
        <div className="assist-popover" role="listbox">
          <div className="assist-head">
            <span className="assist-title">
              {trigger.kind === 'file'
                ? t('mirror.assist.filesTitle')
                : trigger.kind === 'slash'
                  ? t('mirror.assist.commandsTitle')
                  : t('mirror.assist.skillsTitle')}
            </span>
            {trigger.kind === 'file' && filesState?.paneId === paneId && filesState.truncated && (
              <span className="assist-badge">{t('mirror.assist.truncated')}</span>
            )}
            <button
              type="button"
              className="assist-close"
              aria-label={t('mirror.assist.close')}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => setDismissedKey(triggerKey)}
            >
              ×
            </button>
          </div>
          <div className="assist-list">
            {assistError ? (
              <div className="assist-empty">{t(`mirror.assist.error.${assistError}`)}</div>
            ) : trigger.kind === 'file' ? (
              fileItems.length === 0 ? (
                <div className="assist-empty">
                  {assistLoading ? t('mirror.assist.loading') : t('mirror.assist.noFiles')}
                </div>
              ) : (
                fileItems.map((item, idx) => (
                  <button
                    key={item.path}
                    type="button"
                    role="option"
                    aria-selected={idx === activeIndex}
                    className={`assist-item${idx === activeIndex ? ' is-active' : ''}`}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => pickFile(item.path)}
                  >
                    <span className="assist-item-main">{item.path}</span>
                  </button>
                ))
              )
            ) : trigger.kind === 'slash' ? (
              slashItems.length === 0 ? (
                <div className="assist-empty">
                  {assistLoading ? t('mirror.assist.loading') : t('mirror.assist.noCommands')}
                </div>
              ) : (
                slashItems.map((entry, idx) =>
                  entry.kind === 'command' ? (
                    <button
                      key={`cmd:${entry.name}`}
                      type="button"
                      role="option"
                      aria-selected={idx === activeIndex}
                      className={`assist-item${idx === activeIndex ? ' is-active' : ''}`}
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => pickSlashEntry(entry)}
                    >
                      <div className="assist-item-top">
                        <span className="assist-item-main">/{entry.name}</span>
                        <span className="assist-source">{t('mirror.assist.sourceCommand')}</span>
                      </div>
                      {entry.description && (
                        <span className="assist-item-desc">{entry.description}</span>
                      )}
                    </button>
                  ) : (
                    <button
                      key={`skill:${entry.skill.source ?? ''}:${entry.skill.name}`}
                      type="button"
                      role="option"
                      aria-selected={idx === activeIndex}
                      className={`assist-item${idx === activeIndex ? ' is-active' : ''}`}
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => pickSlashEntry(entry)}
                    >
                      <div className="assist-item-top">
                        <span className="assist-item-main">
                          <span className="assist-item-prefix">/skill:</span>
                          {entry.skill.name}
                        </span>
                        {entry.skill.source && (
                          <span className="assist-source">
                            {skillSourceLabel(entry.skill.source)}
                          </span>
                        )}
                      </div>
                      {entry.skill.description && (
                        <span className="assist-item-desc">{entry.skill.description}</span>
                      )}
                    </button>
                  ),
                )
              )
            ) : matchedSkills.length === 0 ? (
              <div className="assist-empty">
                {assistLoading ? t('mirror.assist.loading') : t('mirror.assist.noSkills')}
              </div>
            ) : (
              matchedSkills.map((skill, idx) => (
                <button
                  key={`${skill.source ?? ''}:${skill.name}`}
                  type="button"
                  role="option"
                  aria-selected={idx === activeIndex}
                  className={`assist-item${idx === activeIndex ? ' is-active' : ''}`}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => pickSkill(skill)}
                >
                  <div className="assist-item-top">
                    <span className="assist-item-main">
                      <span className="assist-item-prefix">{skillPrefix}</span>
                      {skill.name}
                    </span>
                    {skill.source && (
                      <span className="assist-source">{skillSourceLabel(skill.source)}</span>
                    )}
                  </div>
                  {skill.description && <span className="assist-item-desc">{skill.description}</span>}
                </button>
              ))
            )}
          </div>
        </div>
      )}

      {notice && (
        <div className={`composer-receipt ${notice.tone}`} role="status">
          {notice.text}
        </div>
      )}
      {disabled && desktopOnline === false && (
        <div className="composer-hint">{t('mirror.offlineCannotSend')}</div>
      )}
      {!disabled && linkDown && (
        <div className="composer-hint">{t('mirror.linkDownCannotSend')}</div>
      )}
      {attachWaitingForLink && (
        <div className="composer-hint">{t('mirror.attach.resumeAfterReconnect')}</div>
      )}
      {!disabled && !attachWaitingForLink && sendGate === 'pending' && (
        <div className="composer-hint">{t('mirror.attach.waitBeforeSend')}</div>
      )}
      {!disabled && sendGate === 'failed' && (
        <div className="composer-hint is-warn">{t('mirror.attach.failedBeforeSend')}</div>
      )}
      <AttachmentStrip paneId={paneId} attachments={attachments} locked={sending} />
      <div className="composer-row">
        <ComposerMenu items={menuItems} draft={text} />
        <textarea
          ref={inputRef}
          className="composer-input"
          value={text}
          rows={1}
          enterKeyHint="send"
          placeholder={t(isAgentSession ? 'mirror.agentInputPlaceholder' : 'mirror.inputPlaceholder')}
          disabled={disabled}
          onChange={(e) => {
            setText(e.target.value);
            setCaret(e.target.selectionStart ?? e.target.value.length);
          }}
          onClick={(e) => setCaret(e.currentTarget.selectionStart ?? text.length)}
          onBlur={() => {
            shiftDown.current = false;
          }}
          onKeyUp={(e) => {
            if (e.key === 'Shift') shiftDown.current = false;
            setCaret(e.currentTarget.selectionStart ?? text.length);
          }}
          onKeyDown={(e) => {
            if (e.key === 'Shift') shiftDown.current = true;
            // 229 = 输入法占用的按键。Safari 用回车上屏拼音时 isComposing 已是 false,只能靠它认
            if (e.nativeEvent.isComposing || e.keyCode === 229) return;
            if (trigger) {
              if (e.key === 'Escape') {
                e.preventDefault();
                setDismissedKey(triggerKey);
                return;
              }
              if (candidateCount > 0) {
                if (e.key === 'ArrowDown') {
                  e.preventDefault();
                  setActiveIndex((prev) => (prev + 1) % candidateCount);
                  return;
                }
                if (e.key === 'ArrowUp') {
                  e.preventDefault();
                  setActiveIndex((prev) => (prev - 1 + candidateCount) % candidateCount);
                  return;
                }
                if (e.key === 'Tab') {
                  e.preventDefault();
                  pickActiveCandidate();
                  return;
                }
              }
            }
            if (e.key === 'Enter' && !shiftDown.current) {
              e.preventDefault();
              onEnter();
            }
          }}
        />
        {canStopAgent && (
          <button
            type="button"
            className="composer-stop"
            title={t('mirror.stopAria')}
            aria-label={t('mirror.stopAria')}
            onClick={() => interruptSession()}
          >
            {t('mirror.stop')}
          </button>
        )}
      </div>
      {supportsAttachments && (
        // 视觉隐藏而不是 display:none:老 iOS Safari 对 display:none 的 file input 调 click() 不弹选择器。
        // 不加 capture(系统选择器自带拍照 / 相册 / 文件三个来源)、不限 accept(图片与任意文件)
        <input
          ref={fileInputRef}
          type="file"
          multiple
          className="composer-file-input"
          tabIndex={-1}
          aria-hidden="true"
          onChange={onFilesPicked}
        />
      )}
    </div>
  );
});

const EMPTY_MESSAGES: MirrorMessage[] = [];

/**
 * 对话镜像页:按时间混排的桌面输入 / AI 回复 / 工具活动,上拉加载更早,实时追加,
 * 尾部挂 AI 工作中 / 等你处理的状态行。
 */
export function MirrorView() {
  const t = useT();
  // 细粒度订阅 mirror 渲染实际用到的字段:发指令回执 / answeredProgress 等变动不再驱动整页重渲染
  const hasMirror = useRelayStore((s) => s.mirror !== null);
  const paneId = useRelayStore((s) => s.mirror?.paneId ?? '');
  const title = useRelayStore((s) => s.mirror?.title ?? '');
  const closed = useRelayStore((s) => s.mirror?.closed ?? false);
  const hasMore = useRelayStore((s) => s.mirror?.hasMore ?? false);
  const loaded = useRelayStore((s) => s.mirror?.loaded ?? false);
  const loadingOlder = useRelayStore((s) => s.mirror?.loadingOlder ?? false);
  const messages = useRelayStore((s) => s.mirror?.messages ?? EMPTY_MESSAGES);
  const viewMode = useRelayStore((s) => s.mirror?.viewMode ?? 'chat');
  const supportsTerminalView = useRelayStore((s) => s.supportsTerminalView);
  const supportsQuestionBatch = useRelayStore((s) => s.supportsQuestionBatch);
  const desktopOnline = useRelayStore((s) => s.desktopOnline);
  const linkDown = useRelayStore(selectLinkDown);
  const paneStatus = useRelayStore(selectPaneStatus);
  const paneNeedsAttention = useRelayStore(selectPaneAttention);
  const paneSessionKind = useRelayStore(selectPaneSessionKind);
  const mirrorSessionKind = useRelayStore((s) => s.mirror?.sessionKind);
  const isAgentSession = mirrorSessionKind === 'agent' || paneSessionKind === 'agent';
  const canUseTerminal = supportsTerminalView && !isAgentSession;
  const scrollRef = useRef<HTMLDivElement>(null);
  const stickToBottom = useRef(true);
  // 加载更早历史的补偿锚点:head = 请求时的首条消息对象,height = 插入前的 scrollHeight
  const historyAnchor = useRef<{ head: MirrorMessage; height: number } | null>(null);
  // 上一轮已提交的渲染行,供 buildMirrorRows 结构共享
  const rowsCache = useRef<MirrorRow[]>([]);
  const [renaming, setRenaming] = useState(false);
  const [expandedTools, setExpandedTools] = useState<ReadonlySet<number>>(() => new Set());

  const rows = useMemo(() => buildMirrorRows(messages, rowsCache.current), [messages]);
  const activeApproval = useMemo(() => hasActiveApproval(rows), [rows]);
  const answerableQuestion = useMemo(
    () => hasAnswerableQuestion(rows, supportsQuestionBatch),
    [rows, supportsQuestionBatch],
  );
  const activity = resolveMirrorActivity({
    loaded,
    closed,
    desktopOffline: desktopOnline === false,
    paneStatus,
    needsAttention: paneNeedsAttention,
    hasAnswerableQuestion: answerableQuestion,
    hasActiveApproval: activeApproval,
    isAgentSession,
  });
  const isTerminalGuide = activity === 'terminalGuide' && !isAgentSession;
  const canOpenTerminal = canUseTerminal && !closed;
  const effectiveViewMode = canUseTerminal ? viewMode : 'chat';
  const showTerminalDot = effectiveViewMode === 'chat' && isTerminalGuide && canOpenTerminal;
  const showEmptyTerminalGuide = loaded && rows.length === 0 && isTerminalGuide;
  const showPinnedTerminalGuide =
    effectiveViewMode === 'chat' && isTerminalGuide && !showEmptyTerminalGuide;
  const scrollIndicator: ScrollIndicator | null =
    activity === 'working' || activity === 'answer' || activity === 'approval' ? activity : null;
  const openTerminalView = useCallback(() => setMirrorViewMode('terminal'), []);

  useLayoutEffect(() => {
    rowsCache.current = rows;
  }, [rows]);

  // 最近一次被点开/收起的工具组(首条 seq),供展开后的贴底判定认出是哪一行
  const lastToggledTools = useRef<number | null>(null);
  const toggleTools = useCallback((firstSeq: number) => {
    lastToggledTools.current = firstSeq;
    setExpandedTools((prev) => {
      const next = new Set(prev);
      if (!next.delete(firstSeq)) next.add(firstSeq);
      return next;
    });
  }, []);

  // 用户主动展开/收起某一行后按实际几何重算贴底。内容在视口下方长出来不会触发
  // scroll 事件,不重算的话 stickToBottom 还停在 true,下一条消息一来就把正在读的
  // 展开内容甩走。
  //
  // 例外:此前贴着底、动的又是最后一行(最常见的是展开正在跑的那组工具)。内容
  // 往视口下方长,按几何重算会判成离底,之后新到的工具与状态行就不再跟随,用户
  // 得自己往下翻 —— 这种情况继续贴底。此刻 stickToBottom 仍是展开前的值:下方长
  // 内容不改 scrollTop,不会有 scroll 事件先把它改掉。
  const syncStick = useCallback((rowKey: number) => {
    const el = scrollRef.current;
    if (!el) return;
    const committed = rowsCache.current;
    const isLastRow = committed.length > 0 && committed[committed.length - 1].key === rowKey;
    if (stickToBottom.current && isLastRow) {
      el.scrollTop = el.scrollHeight;
      return;
    }
    stickToBottom.current = isAtBottom(el);
  }, []);

  /** 上滑到顶 / 点「加载更早」:先记下锚点再发请求,插入后据此保持阅读位置 */
  const requestOlder = useCallback(() => {
    const el = scrollRef.current;
    const { mirror: m, phase } = useRelayStore.getState();
    if (phase !== 'connected') return;
    if (!el || !m || !m.hasMore || m.loadingOlder || m.messages.length === 0) return;
    historyAnchor.current = { head: m.messages[0], height: el.scrollHeight };
    loadOlderMirror();
  }, []);

  // 消息变化后的滚动位置。layout effect:在绘制前定位,不闪一帧错位。
  //
  // 头部插入了更早的历史 → 保持阅读位置:新 scrollTop = 新高 - 旧高 + 旧 scrollTop。
  // 「旧 scrollTop」直接读当前值——滚动容器设了 overflow-anchor:none,插入不改
  // scrollTop,读到的就是用户此刻的位置;请求发出后用户可能还在滑,请求时记下的
  // 值会过时。iOS Safari 的滚动锚定靠不住,所以全部自己做,也关掉浏览器那份免得
  // 重复补偿。
  //
  // 快照整体替换不补偿:旧首条对象已不在新数组里(快照是重新解析出来的新对象)。
  // 等待期间尾部追加了消息,则把基线刷新成追加后的高度,补偿量只算头部那一截。
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const anchor = historyAnchor.current;
    if (anchor) {
      if (messages[0] !== anchor.head) {
        historyAnchor.current = null;
        if (messages.includes(anchor.head)) {
          const height = el.scrollHeight;
          el.scrollTop += height - anchor.height;
          // 新插进来的长输入在它自己的 layout effect 里测高后才折叠,那次同步重渲染
          // 发生在本 effect 之后、绘制之前,头部会再缩一截;下一帧绘制前按差值补回
          requestAnimationFrame(() => {
            const node = scrollRef.current;
            if (node && node.scrollHeight !== height) {
              node.scrollTop += node.scrollHeight - height;
            }
          });
          return;
        }
      } else if (!loadingOlder) {
        historyAnchor.current = null; // 空页 / 请求作罢:没有插入,锚点作废
      } else {
        anchor.height = el.scrollHeight;
      }
    }
    // 新消息到达 / 状态行或底部常驻引导卡出现或消失时,若此前贴着底部则继续贴底(阅读历史时不打扰)
    if (stickToBottom.current) {
      el.scrollTop = el.scrollHeight;
    }
  }, [messages, loaded, loadingOlder, scrollIndicator, showPinnedTerminalGuide]);

  useLayoutEffect(() => {
    const key = lastToggledTools.current;
    if (key === null) return;
    lastToggledTools.current = null;
    syncStick(key);
  }, [expandedTools, syncStick]);

  const onScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    stickToBottom.current = isAtBottom(el);
    // 滚到顶部附近自动加载更早
    if (el.scrollTop < 30) requestOlder();
  }, [requestOlder]);

  if (!hasMirror) return null;

  return (
    <div className="mirror-view">
      <div className="mirror-header">
        <button className="mirror-back" onClick={closeMirror}>
          ‹ {t('mirror.back')}
        </button>
        {/* 标题即改名入口。会话已结束/桌面端离线/重连中时改不动:pane 没了或消息送不到 */}
        <button
          className="mirror-title"
          disabled={closed || desktopOnline === false || linkDown}
          title={t('sessions.rename.action')}
          onClick={() => setRenaming(true)}
        >
          {isAgentSession && (
            <span className="pane-kind-badge mirror-kind-badge">{t('sessions.guiBadge')}</span>
          )}
          <span className="mirror-title-text">{title}</span>
        </button>
        {canUseTerminal && (
          <div className="mirror-mode-switch" role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={effectiveViewMode === 'chat'}
              className={`mirror-mode-btn${effectiveViewMode === 'chat' ? ' is-active' : ''}`}
              onClick={() => setMirrorViewMode('chat')}
            >
              {t('mirror.view.chat')}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={effectiveViewMode === 'terminal'}
              className={`mirror-mode-btn${effectiveViewMode === 'terminal' ? ' is-active' : ''}${showTerminalDot ? ' is-attention' : ''}`}
              onClick={openTerminalView}
            >
              <span>{t('mirror.view.terminal')}</span>
              {showTerminalDot && <span className="mirror-mode-dot" aria-hidden="true" />}
            </button>
          </div>
        )}
      </div>

      {renaming && (
        <RenameSheet paneId={paneId} current={title} onClose={() => setRenaming(false)} />
      )}

      {desktopOnline === false && (
        <div className="offline-banner">
          <div className="offline-title">{t('sessions.offlineBanner')}</div>
        </div>
      )}

      {closed && (
        <div className="mirror-closed">
          <div className="mirror-closed-text">{t('mirror.paneClosed')}</div>
          <button className="mirror-closed-btn" onClick={closeMirror}>
            {t('mirror.backToList')}
          </button>
        </div>
      )}

      {effectiveViewMode === 'terminal' ? (
        <TerminalView />
      ) : (
        <>
          <div className="mirror-scroll" ref={scrollRef} onScroll={onScroll}>
            {hasMore && (
              <button
                className="mirror-load-older"
                onClick={requestOlder}
                disabled={loadingOlder || linkDown}
              >
                {loadingOlder ? t('mirror.loading') : t('mirror.loadOlder')}
              </button>
            )}
            {!loaded ? (
              // 骨架屏而不是一行「加载中…」：首屏要拉整段会话记录，纯文字会让人以为卡住了
              <MirrorSkeleton label={t('mirror.loading')} />
            ) : rows.length === 0 ? (
              showEmptyTerminalGuide ? (
                <TerminalGuideEmptyCard
                  canOpenTerminal={canOpenTerminal}
                  onOpenTerminal={openTerminalView}
                />
              ) : (
                <div className="mirror-empty">{t('mirror.empty')}</div>
              )
            ) : (
              <MirrorRowList
                rows={rows}
                expandedTools={expandedTools}
                onToggleTools={toggleTools}
                onUserResize={syncStick}
              />
            )}
            {scrollIndicator && (
              <ActivityIndicator key={scrollIndicator} kind={scrollIndicator} />
            )}
          </div>
          {showPinnedTerminalGuide && (
            <TerminalGuideBanner
              canOpenTerminal={canOpenTerminal}
              onOpenTerminal={openTerminalView}
            />
          )}
        </>
      )}

      {/* key = paneId:深链连调 closeMirror + openMirror 时 React 可能批处理成同一次渲染,
          不加 key 输入框不卸载,草稿与附件会被带到另一个 pane */}
      <CommandComposer key={paneId} />
    </div>
  );
}
