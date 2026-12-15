import { useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { useT } from './i18n';

export interface ComposerMenuItem {
  key: string;
  /** 图标;`@` / `/` 直接给字符,顺带告诉用户手动键入同一个字符也能呼出补全 */
  icon: ReactNode;
  label: string;
  enabled: boolean;
  /** 在点击事件里同步调用:打开系统文件选择器要求用户手势 */
  onSelect: () => void;
}

/**
 * 输入框左侧的「+」按钮:点开后菜单从按钮处向上弹出,再点 / 点外面 / Esc 收起。
 * 与原生 App 的 `composer_menu.dart` 同一套交互。
 *
 * - 菜单常驻 DOM、开合只切 `data-open`:进退场都走 CSS transition,开到一半反向点击会从
 *   当前位置往回走;收起后是 `visibility: hidden`,不进 Tab 序也不进读屏树;
 * - 各处 `onMouseDown` 里 preventDefault 只为不让输入框失焦(键盘不收起);
 * - 点外面由透明垫层接住,只收菜单、这一下不往下传:底下的对话里有审批 / 作答按钮;
 * - 输入内容一变(`draft`)就收起,不挡着补全浮层。
 */
export function ComposerMenu({ items, draft }: { items: ComposerMenuItem[]; draft: string }) {
  const t = useT();
  const menuId = useId();
  const buttonRef = useRef<HTMLButtonElement>(null);
  const [wantOpen, setWantOpen] = useState(false);
  const enabled = items.some((item) => item.enabled);
  // 断线 / 会话结束让所有项都不可用时,开着的菜单跟着收
  const open = wantOpen && enabled;

  useEffect(() => {
    if (!enabled) setWantOpen(false);
  }, [enabled]);

  useEffect(() => {
    setWantOpen(false);
  }, [draft]);

  useEffect(() => {
    if (!open) return;
    // 捕获阶段截下:Esc 只收菜单,不顺带关掉补全浮层
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      setWantOpen(false);
      if (document.activeElement?.closest('.composer-menu-panel')) buttonRef.current?.focus();
    };
    document.addEventListener('keydown', onKeyDown, true);
    return () => document.removeEventListener('keydown', onKeyDown, true);
  }, [open]);

  const label = t(open ? 'mirror.composerMenu.close' : 'mirror.composerMenu.open');

  return (
    <>
      {open && (
        <div
          className="composer-menu-backdrop"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => setWantOpen(false)}
        />
      )}
      <div className="composer-menu" data-open={open || undefined}>
        <button
          ref={buttonRef}
          type="button"
          className="composer-menu-btn"
          disabled={!enabled}
          title={label}
          aria-label={label}
          aria-expanded={open}
          aria-controls={menuId}
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => setWantOpen(!open)}
        >
          <svg
            className="composer-menu-plus"
            viewBox="0 0 24 24"
            width="20"
            height="20"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.2"
            strokeLinecap="round"
            aria-hidden="true"
          >
            <path d="M12 5v14M5 12h14" />
          </svg>
        </button>
        <div id={menuId} className="composer-menu-panel">
          {items.map((item) => (
            <button
              key={item.key}
              type="button"
              className="composer-menu-item"
              disabled={!item.enabled}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                setWantOpen(false);
                item.onSelect();
              }}
            >
              <span className="composer-menu-icon" aria-hidden="true">
                {item.icon}
              </span>
              <span className="composer-menu-label">{item.label}</span>
            </button>
          ))}
        </div>
      </div>
    </>
  );
}
