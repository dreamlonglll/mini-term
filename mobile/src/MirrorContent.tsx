import { memo, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { answerQuestionBatch, replyApproval, setMirrorViewMode, useRelayStore } from './relay';
import { useT } from './i18n';
import { Markdown } from './MirrorMarkdown';
import type { MirrorRow } from './mirrorRows';
import type {
  ApprovalAction,
  MirrorMessage,
  MirrorQuestionItem,
  QuestionAnswerItem,
} from './protocol';

function sourceKey(source: string): string {
  switch (source) {
    case 'assistant':
      return 'mirror.source.assistant';
    case 'mobile':
      return 'mirror.source.mobile';
    default:
      return 'mirror.source.desktop';
  }
}

/**
 * ISO 8601 → 本地时钟「月-日 时:分:秒」。
 * 与桌面端会话查看同一口径(`session_panel::format_message_time`)。
 */
export function formatMessageTime(raw: string): string | null {
  if (!raw) return null;
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return null;
  const p = (n: number) => String(n).padStart(2, '0');
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

/** 距底部多近算「贴着底」:留点余量,手指轻微回弹不至于脱离跟随 */
export function isAtBottom(el: HTMLElement): boolean {
  return el.scrollHeight - el.scrollTop - el.clientHeight < 40;
}

/** 输入内容超过这个高度才折叠;折叠后的高度由样式 `.input-clip.is-collapsed` 定 */
const COLLAPSE_THRESHOLD = 320;

/**
 * 模块级共享的单个 ResizeObserver:长对话里有几十上百条用户输入时,不再为每条
 * CollapsibleInput 各自创建 observer 实例,统一按 WeakMap 分发并在 unmount 时退订。
 */
const resizeListeners = new WeakMap<Element, () => void>();
let sharedResizeObserver: ResizeObserver | null = null;

function observeElementResize(el: Element, onResize: () => void): (() => void) | undefined {
  if (typeof ResizeObserver === 'undefined') return undefined;
  if (!sharedResizeObserver) {
    sharedResizeObserver = new ResizeObserver((entries) => {
      for (const entry of entries) {
        resizeListeners.get(entry.target)?.();
      }
    });
  }
  resizeListeners.set(el, onResize);
  sharedResizeObserver.observe(el);
  return () => {
    sharedResizeObserver?.unobserve(el);
    resizeListeners.delete(el);
  };
}

const CollapsibleInput = memo(function CollapsibleInput({
  content,
  rowKey,
  onUserResize,
}: {
  content: string;
  rowKey: number;
  onUserResize?: (rowKey: number) => void;
}) {
  const t = useT();
  const preRef = useRef<HTMLPreElement>(null);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const userToggled = useRef(false);
  const [tall, setTall] = useState(false);
  const [expanded, setExpanded] = useState(false);

  useLayoutEffect(() => {
    const el = preRef.current;
    if (!el) return;
    const measure = () => setTall(el.offsetHeight > COLLAPSE_THRESHOLD);
    measure();
    return observeElementResize(el, measure);
  }, []);

  useLayoutEffect(() => {
    if (!userToggled.current) return;
    userToggled.current = false;
    if (!expanded) toggleRef.current?.scrollIntoView({ block: 'nearest' });
    onUserResize?.(rowKey);
  }, [expanded, rowKey, onUserResize]);

  const collapsed = tall && !expanded;
  return (
    <>
      <div className={`input-clip${collapsed ? ' is-collapsed' : ''}`}>
        <pre ref={preRef} className="plain-input">
          {content}
        </pre>
      </div>
      {tall && (
        <button
          ref={toggleRef}
          type="button"
          className="input-toggle"
          aria-expanded={expanded}
          onClick={() => {
            userToggled.current = true;
            setExpanded((v) => !v);
          }}
        >
          {t(expanded ? 'mirror.input.collapse' : 'mirror.input.expand')}
        </button>
      )}
    </>
  );
});

export const MessageRow = memo(function MessageRow({
  msg,
  onUserResize,
}: {
  msg: MirrorMessage;
  onUserResize?: (rowKey: number) => void;
}) {
  const t = useT();
  const isAssistant = msg.source === 'assistant';
  const time = formatMessageTime(msg.timestamp);
  return (
    <div className={`mirror-msg ${isAssistant ? 'from-assistant' : 'from-input'}`}>
      <div className="mirror-msg-source">
        <span>{t(sourceKey(msg.source))}</span>
        {time && <time className="mirror-msg-time">{time}</time>}
      </div>
      <div className="mirror-msg-body">
        {isAssistant ? (
          <div className="markdown">
            <Markdown content={msg.content} />
          </div>
        ) : (
          <CollapsibleInput content={msg.content} rowKey={msg.seq} onUserResize={onUserResize} />
        )}
      </div>
    </div>
  );
});

/** 打断标记:居中的灰色小提示 */
export const InterruptRow = memo(function InterruptRow({ msg }: { msg: MirrorMessage }) {
  const t = useT();
  const time = formatMessageTime(msg.timestamp);
  return (
    <div className="mirror-interrupt" role="note">
      <span>{t('mirror.interrupted')}</span>
      {time && <time className="mirror-msg-time">{time}</time>}
    </div>
  );
});

/**
 * 桌面端追加在单选题尾部、选中后 TUI 进文本输入态的自定义兜底项(Claude / agy「Other」、
 * OMP「Other (type your own)」、Grok「Type your answer here」)。Codex 的「None of the above」
 * 选中即提交、没有输入态,是普通选项,不在此列。
 */
function isCustomFallbackOption(item: MirrorQuestionItem, oi: number): boolean {
  if (item.multiSelect || item.options.length === 0 || oi !== item.options.length - 1) {
    return false;
  }
  const label = item.options[oi].label;
  return label === 'Other' || label === 'Other (type your own)' || label === 'Type your answer here';
}

function isFreeTextQuestion(item: MirrorQuestionItem): boolean {
  return item.options.length === 0 && item.allowOther === true;
}

function hasVirtualOtherOption(item: MirrorQuestionItem): boolean {
  return (
    item.options.length > 0 &&
    item.allowOther === true &&
    !isCustomFallbackOption(item, item.options.length - 1)
  );
}

/**
 * agent 提问卡片:借鉴 t3code 的本地草稿表单交互——单选/多选/Other 自定义文本/GUI 纯填空题
 * 均在本地即时切换高亮、支持随时改选,填齐后由底部「提交回答」一次性提交。
 * `readOnly` 模式(历史会话预览)只做只读展示。
 */
export const QuestionCard = memo(function QuestionCard({
  msg,
  active,
  marker,
  readOnly = false,
}: {
  msg: MirrorMessage;
  active: boolean;
  marker: MirrorMessage | null;
  readOnly?: boolean;
}) {
  const t = useT();
  const answered = marker != null;
  // 历史/已答/只读卡片永远不可交互:条件短路返回稳定常量,避免发指令或切在线态时惊动全部旧卡片
  const interactive = !readOnly && active && !answered;
  const mirrorOpen = useRelayStore((s) => interactive && s.mirror !== null && !s.mirror.closed);
  const isAgentSession = useRelayStore((s) => interactive && s.mirror?.sessionKind === 'agent');
  const sending = useRelayStore((s) => interactive && s.mirror?.pendingCommandId != null);
  const progress = useRelayStore((s) =>
    interactive ? (s.mirror?.answeredProgress[msg.seq] ?? 0) : 0,
  );
  const desktopOnline = useRelayStore((s) => (interactive ? s.desktopOnline : true));
  // 重连中作答发不出去:置灰,别让人以为点上了
  const linkUp = useRelayStore((s) => (interactive ? s.phase === 'connected' : true));
  const supportsTerminalView = useRelayStore((s) => interactive && s.supportsTerminalView);
  const supportsQuestionBatch = useRelayStore((s) => interactive && s.supportsQuestionBatch);
  const canOpenTerminal = supportsTerminalView && !isAgentSession;
  const chosen = marker?.labels ?? [];
  const canAnswer = interactive && mirrorOpen && desktopOnline !== false && linkUp;
  const time = formatMessageTime(msg.timestamp);
  const items = msg.questions ?? [];
  const total = items.length;
  const questionId = msg.questionId ?? '';

  const [selectedByQ, setSelectedByQ] = useState<Record<number, number[]>>({});
  const [otherSelectedByQ, setOtherSelectedByQ] = useState<Record<number, boolean>>({});
  const [customByQ, setCustomByQ] = useState<Record<number, string>>({});
  const [submittedDraft, setSubmittedDraft] = useState(false);
  const prevSendingRef = useRef(sending);

  // 提问身份变更时重置本地草稿
  useEffect(() => {
    setSelectedByQ({});
    setOtherSelectedByQ({});
    setCustomByQ({});
    setSubmittedDraft(false);
  }, [msg.seq, questionId]);

  useEffect(() => {
    if (answered) {
      setSubmittedDraft(false);
    } else if (prevSendingRef.current && !sending && progress < total) {
      // 提交失败或超时:保留草稿允许直接重试
      setSubmittedDraft(false);
    }
    prevSendingRef.current = sending;
  }, [answered, sending, progress, total]);

  const waitingConfirm = !answered && (submittedDraft || (total > 0 && progress >= total));
  const editable = canAnswer && !sending && !waitingConfirm && Boolean(questionId);
  const hasBlockedMulti = !supportsQuestionBatch && items.some((it) => it.multiSelect === true);

  // 该题选中的是会进输入态的兜底项(终端 CLI 样式)
  const fallbackPicked = (qi: number): boolean => {
    const picked = selectedByQ[qi];
    return picked?.length === 1 && isCustomFallbackOption(items[qi], picked[0]);
  };
  // 降级逐题作答(旧桌面 / 旧中转)时非末题的兜底项:文本送不过去,下一题的按键还会灌进
  // TUI 打开的输入框。末题仍允许(随后在底部指令框接着打字)
  const legacyFallbackBlocked = (qi: number): boolean =>
    interactive && !supportsQuestionBatch && qi < total - 1 && fallbackPicked(qi);

  let completedCount = 0;
  // 整组作答时选了兜底项或虚拟「其他」项就必须填自定义回答
  let customMissing = false;
  let legacyCustomBlocked = false;
  for (let qi = 0; qi < total; qi++) {
    const item = items[qi];
    const trimmedCustom = (customByQ[qi] ?? '').trim();
    if (isFreeTextQuestion(item)) {
      if (trimmedCustom.length > 0) completedCount++;
    } else {
      const pickedLen = selectedByQ[qi]?.length ?? 0;
      const pickedOther = otherSelectedByQ[qi] === true;
      if (pickedLen > 0 || pickedOther) completedCount++;
      if (pickedOther && !trimmedCustom) {
        customMissing = true;
      }
      if (supportsQuestionBatch && fallbackPicked(qi) && !trimmedCustom) {
        customMissing = true;
      }
      if (legacyFallbackBlocked(qi)) legacyCustomBlocked = true;
    }
  }
  const allSelected = total > 0 && completedCount === total && !hasBlockedMulti;
  const allReady = allSelected && !customMissing && !legacyCustomBlocked;

  const toggleOption = (qi: number, item: MirrorQuestionItem, oi: number) => {
    if (!item.multiSelect) {
      setOtherSelectedByQ((prev) => (prev[qi] ? { ...prev, [qi]: false } : prev));
    }
    setSelectedByQ((prev) => {
      const cur = prev[qi] ?? [];
      if (item.multiSelect) {
        const next = cur.includes(oi)
          ? cur.filter((x) => x !== oi)
          : [...cur, oi].sort((a, b) => a - b);
        return { ...prev, [qi]: next };
      }
      return { ...prev, [qi]: [oi] };
    });
  };

  const toggleVirtualOther = (qi: number, item: MirrorQuestionItem) => {
    if (!item.multiSelect) {
      setSelectedByQ((prev) => ((prev[qi]?.length ?? 0) > 0 ? { ...prev, [qi]: [] } : prev));
      setOtherSelectedByQ((prev) => ({ ...prev, [qi]: true }));
    } else {
      setOtherSelectedByQ((prev) => ({ ...prev, [qi]: !prev[qi] }));
    }
  };

  const handleSubmit = () => {
    if (!editable || !allReady) return;
    const payload: QuestionAnswerItem[] = [];
    for (let qi = 0; qi < total; qi++) {
      const item = items[qi];
      if (isFreeTextQuestion(item)) {
        const trimmed = (customByQ[qi] ?? '').trim();
        if (!trimmed) return;
        payload.push({ optionIndices: [], customText: trimmed });
        continue;
      }
      const indices = [...(selectedByQ[qi] ?? [])].sort((a, b) => a - b);
      const pickedOther = otherSelectedByQ[qi] === true;
      if (indices.length === 0 && !pickedOther) return;
      let customText: string | undefined;
      if (pickedOther) {
        const trimmed = (customByQ[qi] ?? '').trim();
        if (!trimmed) return;
        customText = trimmed;
      } else if (
        !item.multiSelect &&
        supportsQuestionBatch &&
        indices.length === 1 &&
        isCustomFallbackOption(item, indices[0])
      ) {
        const trimmed = (customByQ[qi] ?? '').trim();
        if (trimmed) customText = trimmed;
      }
      payload.push(customText ? { optionIndices: indices, customText } : { optionIndices: indices });
    }
    setSubmittedDraft(true);
    if (!answerQuestionBatch(msg.seq, questionId, payload)) {
      setSubmittedDraft(false);
    }
  };

  return (
    <div className="mirror-msg from-assistant">
      <div className="mirror-msg-source question-source-bar">
        <div className="question-source-left">
          <span>{t('mirror.source.question')}</span>
          {time && <time className="mirror-msg-time">{time}</time>}
          {interactive && total > 1 && (
            <span className={`question-progress-pill${allReady ? ' ready' : ''}`}>
              {t('mirror.question.progressBadge', { answered: completedCount, total })}
            </span>
          )}
        </div>
        {canAnswer && canOpenTerminal && (
          <button
            type="button"
            className="question-terminal-link"
            onClick={() => setMirrorViewMode('terminal')}
          >
            {t('mirror.question.terminalShortcut')}
          </button>
        )}
      </div>
      <div className={`question-card${canAnswer ? '' : ' inactive'}`}>
        {items.length === 0 ? (
          <pre className="plain-input">{msg.content}</pre>
        ) : (
          items.map((item, qi) => {
            const blockedMulti = item.multiSelect === true && !supportsQuestionBatch;
            const itemEditable = editable && !blockedMulti;
            const freeText = isFreeTextQuestion(item);
            const virtualOther = hasVirtualOtherOption(item);
            const picked = selectedByQ[qi] ?? [];
            const pickedOther = otherSelectedByQ[qi] === true;
            const itemDone =
              answered ||
              (freeText
                ? (customByQ[qi] ?? '').trim().length > 0
                : picked.length > 0 || (pickedOther && (customByQ[qi] ?? '').trim().length > 0));
            return (
              <div key={qi} className={`question-item${qi > 0 ? ' with-divider' : ''}`}>
                <div className="question-item-meta">
                  {total > 1 && (
                    <span className={`question-step-num${itemDone ? ' done' : ''}`}>
                      {itemDone ? '✓' : qi + 1}
                    </span>
                  )}
                  {item.header && <span className="question-header">{item.header}</span>}
                  <span className={`question-mode-tag${item.multiSelect ? ' multi' : ''}`}>
                    {freeText
                      ? t('mirror.question.textTag')
                      : item.multiSelect
                        ? t('mirror.question.multiTag')
                        : t('mirror.question.singleTag')}
                  </span>
                </div>
                <div className="question-text">{item.question}</div>
                {freeText ? (
                  <input
                    type="text"
                    className="question-custom-input"
                    disabled={!itemEditable}
                    value={customByQ[qi] ?? ''}
                    placeholder={item.placeholder || t('mirror.question.customPlaceholder')}
                    onChange={(e) =>
                      setCustomByQ((prev) => ({ ...prev, [qi]: e.target.value }))
                    }
                  />
                ) : (
                  <div className="question-options">
                    {item.options.map((opt, oi) => {
                      const confirmedChosen = answered && chosen.includes(opt.label);
                      const draftChosen = !answered && picked.includes(oi);
                      const isHighlighted = confirmedChosen || draftChosen;
                      const showCustomInput =
                        draftChosen && supportsQuestionBatch && isCustomFallbackOption(item, oi);
                      return (
                        <div key={oi} className="question-option-wrap">
                          <button
                            type="button"
                            className={`question-option${confirmedChosen ? ' chosen' : draftChosen ? ' selected' : ''}`}
                            disabled={!itemEditable}
                            onClick={() => toggleOption(qi, item, oi)}
                          >
                            <span
                              className={`question-indicator${item.multiSelect ? ' checkbox' : ' radio'}${isHighlighted ? ' checked' : ''}`}
                              aria-hidden="true"
                            >
                              {isHighlighted ? '✓' : ''}
                            </span>
                            <span className="question-option-body">
                              <span className="question-option-label">{opt.label}</span>
                              {opt.description && (
                                <span className="question-option-desc">{opt.description}</span>
                              )}
                            </span>
                          </button>
                          {showCustomInput && (
                            <input
                              type="text"
                              className="question-custom-input"
                              disabled={!itemEditable}
                              value={customByQ[qi] ?? ''}
                              placeholder={item.placeholder || t('mirror.question.customPlaceholder')}
                              onChange={(e) =>
                                setCustomByQ((prev) => ({ ...prev, [qi]: e.target.value }))
                              }
                            />
                          )}
                        </div>
                      );
                    })}
                    {virtualOther && supportsQuestionBatch && (
                      <div className="question-option-wrap">
                        <button
                          type="button"
                          className={`question-option${pickedOther ? ' selected' : ''}`}
                          disabled={!itemEditable}
                          onClick={() => toggleVirtualOther(qi, item)}
                        >
                          <span
                            className={`question-indicator${item.multiSelect ? ' checkbox' : ' radio'}${pickedOther ? ' checked' : ''}`}
                            aria-hidden="true"
                          >
                            {pickedOther ? '✓' : ''}
                          </span>
                          <span className="question-option-body">
                            <span className="question-option-label">
                              {t('mirror.question.otherOptionLabel')}
                            </span>
                          </span>
                        </button>
                        {pickedOther && (
                          <input
                            type="text"
                            className="question-custom-input"
                            disabled={!itemEditable}
                            value={customByQ[qi] ?? ''}
                            placeholder={item.placeholder || t('mirror.question.customPlaceholder')}
                            onChange={(e) =>
                              setCustomByQ((prev) => ({ ...prev, [qi]: e.target.value }))
                            }
                          />
                        )}
                      </div>
                    )}
                  </div>
                )}
                {interactive && blockedMulti && (
                  <div className="question-hint-row">
                    <span className="question-hint">
                      {canAnswer && canOpenTerminal
                        ? t('mirror.question.multiSelectTerminalHint')
                        : t('mirror.question.multiSelectHint')}
                    </span>
                    {canAnswer && canOpenTerminal && (
                      <button
                        type="button"
                        className="question-terminal-btn"
                        onClick={() => setMirrorViewMode('terminal')}
                      >
                        {t('mirror.question.openTerminal')}
                      </button>
                    )}
                  </div>
                )}
                {legacyFallbackBlocked(qi) && (
                  <div className="question-hint-row">
                    <span className="question-hint">
                      {canAnswer && canOpenTerminal
                        ? t('mirror.question.customLegacyTerminalHint')
                        : t('mirror.question.customLegacyHint')}
                    </span>
                    {canAnswer && canOpenTerminal && (
                      <button
                        type="button"
                        className="question-terminal-btn"
                        onClick={() => setMirrorViewMode('terminal')}
                      >
                        {t('mirror.question.openTerminal')}
                      </button>
                    )}
                  </div>
                )}
              </div>
            );
          })
        )}
        {interactive && total > 0 && questionId && !hasBlockedMulti && (
          <button
            type="button"
            className={`question-submit-btn${sending || waitingConfirm ? ' busy' : ''}`}
            disabled={!editable || !allReady}
            onClick={handleSubmit}
          >
            {sending
              ? t('mirror.question.submitting')
              : waitingConfirm
                ? t('mirror.question.waitingConfirm')
                : allReady
                  ? total === 1
                    ? t('mirror.question.submitSingle')
                    : t('mirror.question.submitAll', { total })
                  : !allSelected
                    ? total === 1
                      ? t('mirror.question.selectHint')
                      : t('mirror.question.remainingHint', { answered: completedCount, total })
                    : customMissing
                      ? t('mirror.question.customRequired')
                      : t('mirror.question.customLegacyBlocked')}
          </button>
        )}
        {answered ? (
          <div className="question-state answered">
            {chosen.length > 0
              ? `${t('mirror.question.answered')}: ${chosen.join(', ')}`
              : t('mirror.question.handled')}
          </div>
        ) : !readOnly && !active ? (
          <div className="question-state stale">{t('mirror.question.expired')}</div>
        ) : null}
      </div>
    </div>
  );
});

/** PC 原生 GUI 会话的工具权限审批 / 计划审批卡片。 */
export const ApprovalCard = memo(function ApprovalCard({
  msg,
  active,
  readOnly = false,
}: {
  msg: MirrorMessage;
  active: boolean;
  readOnly?: boolean;
}) {
  const t = useT();
  const approval = msg.approval;
  const interactive = !readOnly && active && Boolean(approval);
  const mirrorOpen = useRelayStore((s) => interactive && s.mirror !== null && !s.mirror.closed);
  const sending = useRelayStore((s) => interactive && s.mirror?.pendingCommandId != null);
  const desktopOnline = useRelayStore((s) => (interactive ? s.desktopOnline : true));
  const linkUp = useRelayStore((s) => (interactive ? s.phase === 'connected' : true));
  const canAct = interactive && mirrorOpen && desktopOnline !== false && linkUp && !sending;
  const [reason, setReason] = useState('');

  useEffect(() => {
    setReason('');
  }, [approval?.requestId]);

  if (!approval) return null;
  const isPlan = approval.approvalKind === 'plan';
  const time = formatMessageTime(msg.timestamp);
  const allowedActions = approval.availableDecisions ?? [];
  const hasAction = (a: ApprovalAction) =>
    allowedActions.length === 0 || allowedActions.includes(a);

  const act = (action: ApprovalAction, suggestionPayload?: string) => {
    if (!canAct) return;
    replyApproval(
      approval.requestId,
      action,
      action === 'deny' ? reason : undefined,
      suggestionPayload,
    );
  };

  return (
    <div className="mirror-msg from-assistant">
      <div className="mirror-msg-source">
        <span>{t(isPlan ? 'mirror.source.planApproval' : 'mirror.source.approval')}</span>
        {time && <time className="mirror-msg-time">{time}</time>}
      </div>
      <div className={`approval-card${isPlan ? ' is-plan' : ''}${canAct ? '' : ' inactive'}`}>
        <div className="approval-head">
          {!isPlan && approval.toolName && (
            <span className="approval-tool-badge">{approval.toolName}</span>
          )}
          <span className="approval-title">{approval.title}</span>
        </div>
        {approval.path && (
          <div className="approval-meta">
            <span className="approval-meta-label">{t('mirror.approval.targetLabel')}:</span>
            <code className="approval-meta-value">{approval.path}</code>
          </div>
        )}
        {approval.reason && (
          <div className="approval-meta">
            <span className="approval-meta-label">{t('mirror.approval.reasonLabel')}:</span>
            <span className="approval-meta-value">{approval.reason}</span>
          </div>
        )}
        {approval.detail &&
          (isPlan ? (
            <div className="approval-plan-body markdown">
              <Markdown content={approval.detail} />
            </div>
          ) : (
            <pre className="approval-detail">{approval.detail}</pre>
          ))}
        {interactive && (
          <>
            <input
              type="text"
              className="question-custom-input approval-reason-input"
              disabled={!canAct}
              value={reason}
              placeholder={t(
                isPlan
                  ? 'mirror.approval.planReasonPlaceholder'
                  : 'mirror.approval.reasonPlaceholder',
              )}
              onChange={(e) => setReason(e.target.value)}
            />
            <div className="approval-actions">
              {isPlan ? (
                <>
                  <button
                    type="button"
                    className="approval-btn is-primary"
                    disabled={!canAct}
                    onClick={() => act('allowOnce')}
                  >
                    {sending ? t('mirror.approval.submitting') : t('mirror.approval.approvePlan')}
                  </button>
                  <button
                    type="button"
                    className="approval-btn"
                    disabled={!canAct}
                    onClick={() => act('deny')}
                  >
                    {t('mirror.approval.revisePlan')}
                  </button>
                  <button
                    type="button"
                    className="approval-btn is-danger"
                    disabled={!canAct}
                    onClick={() => act('cancelTurn')}
                  >
                    {t('mirror.approval.cancelTurn')}
                  </button>
                </>
              ) : (
                <>
                  {hasAction('allowOnce') && (
                    <button
                      type="button"
                      className="approval-btn is-primary"
                      disabled={!canAct}
                      onClick={() => act('allowOnce')}
                    >
                      {sending ? t('mirror.approval.submitting') : t('mirror.approval.allowOnce')}
                    </button>
                  )}
                  {hasAction('allowForSession') && (
                    <button
                      type="button"
                      className="approval-btn is-secondary"
                      disabled={!canAct}
                      onClick={() => act('allowForSession')}
                    >
                      {t('mirror.approval.allowSession')}
                    </button>
                  )}
                  {(approval.suggestions ?? []).map((s, idx) => (
                    <button
                      key={idx}
                      type="button"
                      className="approval-btn is-secondary"
                      disabled={!canAct}
                      onClick={() => act('allowWithSuggestion', s.payloadJson)}
                    >
                      {s.label}
                    </button>
                  ))}
                  {hasAction('deny') && (
                    <button
                      type="button"
                      className="approval-btn is-danger"
                      disabled={!canAct}
                      onClick={() => act('deny')}
                    >
                      {t('mirror.approval.deny')}
                    </button>
                  )}
                  {hasAction('cancelTurn') && (
                    <button
                      type="button"
                      className="approval-btn is-ghost"
                      disabled={!canAct}
                      onClick={() => act('cancelTurn')}
                    >
                      {t('mirror.approval.cancelTurn')}
                    </button>
                  )}
                </>
              )}
            </div>
          </>
        )}
      </div>
    </div>
  );
});

/** 已处理的审批记录摘要行 */
export const ApprovalResolvedRow = memo(function ApprovalResolvedRow({
  msg,
}: {
  msg: MirrorMessage;
}) {
  const t = useT();
  const outcome = msg.approvalOutcome ?? 'allowed';
  const tone =
    outcome === 'allowed' || outcome === 'allowedForSession' || outcome === 'approved'
      ? 'is-ok'
      : outcome === 'denied'
        ? 'is-denied'
        : 'is-muted';
  const time = formatMessageTime(msg.timestamp);
  return (
    <div className={`approval-resolved ${tone}`} role="note">
      <span className="approval-resolved-badge">
        {t(`mirror.approval.resolved.${outcome}`)}
      </span>
      {msg.toolName && <span className="approval-resolved-tool">{msg.toolName}</span>}
      <span className="approval-resolved-text">{msg.toolTarget || msg.content}</span>
      {time && <time className="mirror-msg-time">{time}</time>}
    </div>
  );
});

/** PC 原生 GUI 会话的思考过程折叠块 */
export const ThinkingRow = memo(function ThinkingRow({
  msg,
  onUserResize,
}: {
  msg: MirrorMessage;
  onUserResize?: (rowKey: number) => void;
}) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const toggle = () => {
    setExpanded((v) => !v);
    requestAnimationFrame(() => onUserResize?.(msg.seq));
  };
  return (
    <div className={`thinking-block${expanded ? ' is-expanded' : ''}`}>
      <button
        type="button"
        className="thinking-head"
        aria-expanded={expanded}
        onClick={toggle}
      >
        <span className="tool-group-chevron" aria-hidden="true">
          ›
        </span>
        <span className="thinking-title">{t('mirror.thinking.summary')}</span>
        <span className="thinking-chars">
          {t('mirror.thinking.chars', { count: msg.content.length })}
        </span>
      </button>
      {expanded && (
        <div className="thinking-body">
          <pre className="plain-input thinking-text">{msg.content}</pre>
        </div>
      )}
    </div>
  );
});

/** PC 原生 GUI 会话的任务计划卡片 */
export const PlanRow = memo(function PlanRow({ msg }: { msg: MirrorMessage }) {
  const t = useT();
  const time = formatMessageTime(msg.timestamp);
  return (
    <div className="mirror-msg from-assistant">
      <div className="mirror-msg-source">
        <span>{t('mirror.source.plan')}</span>
        {time && <time className="mirror-msg-time">{time}</time>}
      </div>
      <div className="plan-card markdown">
        <Markdown content={msg.content} />
      </div>
    </div>
  );
});

/** PC 原生 GUI 会话的系统提示 / 独立已答提问摘要 */
export const NoticeRow = memo(function NoticeRow({ msg }: { msg: MirrorMessage }) {
  const t = useT();
  const time = formatMessageTime(msg.timestamp);
  const isAnswered = msg.kind === 'questionAnswered';
  return (
    <div className={`mirror-notice${isAnswered ? ' is-answered' : ''}`} role="note">
      {isAnswered && (
        <span className="approval-resolved-badge">{t('mirror.question.answered')}</span>
      )}
      <span className="mirror-notice-text">{msg.content}</span>
      {time && <time className="mirror-msg-time">{time}</time>}
    </div>
  );
});

function toolLabel(m: MirrorMessage): string {
  if (!m.toolName) return m.content;
  return m.toolTarget ? `${m.toolName} ${m.toolTarget}` : m.toolName;
}

export const ToolGroupRow = memo(function ToolGroupRow({
  firstSeq,
  tools,
  expanded,
  onToggle,
}: {
  firstSeq: number;
  tools: readonly MirrorMessage[];
  expanded: boolean;
  onToggle: (firstSeq: number) => void;
}) {
  const t = useT();
  const latest = tools[tools.length - 1];
  return (
    <div className={`tool-group${expanded ? ' is-expanded' : ''}`}>
      <button
        type="button"
        className="tool-group-head"
        aria-expanded={expanded}
        onClick={() => onToggle(firstSeq)}
      >
        <span className="tool-group-chevron" aria-hidden="true">
          ›
        </span>
        {latest.toolStatus && (
          <span
            className={`tool-status-dot is-${latest.toolStatus}`}
            aria-label={t(`mirror.tools.status.${latest.toolStatus}`)}
          />
        )}
        <span className="tool-group-count">
          {t('mirror.tools.summary', { count: tools.length })}
        </span>
        <span className="tool-group-latest">
          · {t('mirror.tools.latest', { tool: toolLabel(latest) })}
        </span>
      </button>
      {expanded && (
        <ol className="tool-group-list">
          {tools.map((m) => (
            <li key={m.seq} className="tool-item">
              {m.toolStatus && (
                <span
                  className={`tool-status-dot is-${m.toolStatus}`}
                  title={t(`mirror.tools.status.${m.toolStatus}`)}
                />
              )}
              {m.toolName ? (
                <>
                  <span className="tool-name">{m.toolName}</span>
                  {m.toolTarget && <span className="tool-target">{m.toolTarget}</span>}
                </>
              ) : (
                <span className="tool-target">{m.content}</span>
              )}
            </li>
          ))}
        </ol>
      )}
    </div>
  );
});

/**
 * 对话行列表主体:单独 memo 隔离外层视图的标题/状态灯/弹层/分页按钮重渲染,
 * 长对话里这些外层状态变化时不必整表重走 `rows.map`。
 */
export const MirrorRowList = memo(function MirrorRowList({
  rows,
  expandedTools,
  onToggleTools,
  onUserResize,
  readOnly = false,
}: {
  rows: readonly MirrorRow[];
  expandedTools: ReadonlySet<number>;
  onToggleTools: (firstSeq: number) => void;
  onUserResize?: (rowKey: number) => void;
  readOnly?: boolean;
}) {
  return (
    <>
      {rows.map((row) => {
        switch (row.kind) {
          case 'question':
            // 作答状态由后续的 questionAnswered 标记回推;标记本身不单独成行
            return (
              <QuestionCard
                key={row.key}
                msg={row.msg}
                active={readOnly ? false : row.active}
                marker={row.marker}
                readOnly={readOnly}
              />
            );
          case 'approval':
            return (
              <ApprovalCard
                key={row.key}
                msg={row.msg}
                active={readOnly ? false : row.active}
                readOnly={readOnly}
              />
            );
          case 'approvalResolved':
            return <ApprovalResolvedRow key={row.key} msg={row.msg} />;
          case 'thinking':
            return (
              <ThinkingRow
                key={row.key}
                msg={row.msg}
                onUserResize={readOnly ? undefined : onUserResize}
              />
            );
          case 'plan':
            return <PlanRow key={row.key} msg={row.msg} />;
          case 'notice':
            return <NoticeRow key={row.key} msg={row.msg} />;
          case 'tools':
            return (
              <ToolGroupRow
                key={row.key}
                firstSeq={row.key}
                tools={row.tools}
                expanded={expandedTools.has(row.key)}
                onToggle={onToggleTools}
              />
            );
          case 'interrupt':
            return <InterruptRow key={row.key} msg={row.msg} />;
          default:
            return (
              <MessageRow
                key={row.key}
                msg={row.msg}
                onUserResize={readOnly ? undefined : onUserResize}
              />
            );
        }
      })}
    </>
  );
});

export function MirrorSkeleton({ label }: { label: string }) {
  return (
    <div className="mirror-skeleton" aria-label={label} aria-busy="true">
      {[0, 1, 2].map((i) => (
        <div key={i} className={`skeleton-msg ${i % 2 ? 'from-input' : 'from-assistant'}`}>
          <div className="skeleton-line w-40" />
          <div className="skeleton-line w-full" />
          <div className="skeleton-line w-75" />
        </div>
      ))}
    </div>
  );
}
