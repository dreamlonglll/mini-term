/**
 * 「跳转到原生 App」引导：首页横幅 + 终端视图顶部常驻提示。
 *
 * 拼链接、判平台、关闭期限这些纯逻辑在 `appLink.ts`（规则与 `mobile-app/rust/src/pairing.rs`
 * 对齐的说明也在那里）；本文件只管读 location / UA / localStorage 与界面。
 *
 * 只在手机上出现（Android / iOS，含报桌面 UA 的 iPadOS）：电脑浏览器没有 App 可装。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useT } from './i18n';
import { useRelayStore } from './relay';
import {
  APP_DOWNLOAD_URL,
  APP_OPEN_CHECK_MS,
  type AppPlatform,
  appOpenHref,
  buildAppDeepLink,
  detectAppPlatform,
  isAppBannerSnoozed,
  parseDismissedAt,
} from './appLink';

const BANNER_DISMISSED_KEY = 'mt-mobile-app-banner-dismissed-at';

function readPlatform(): AppPlatform {
  try {
    return detectAppPlatform(navigator.userAgent, navigator.maxTouchPoints ?? 0);
  } catch {
    return { os: 'other', useIntent: false };
  }
}

/** UA 在页面生命周期内不变,判一次即可。 */
const PLATFORM = readPlatform();

function readBannerSnoozed(): boolean {
  try {
    return isAppBannerSnoozed(parseDismissedAt(localStorage.getItem(BANNER_DISMISSED_KEY)), Date.now());
  } catch {
    return false;
  }
}

function writeBannerDismissed() {
  try {
    localStorage.setItem(BANNER_DISMISSED_KEY, String(Date.now()));
  } catch {
    /* 私密浏览等存不下:本次会话内照样收起,下次打开再出现 */
  }
}

/**
 * 「在 App 中打开」的跳转地址与「没打开」判定。
 *
 * 跳转用原生 `<a href>`(用户手势里的导航,intent 的 browser_fallback_url 要求这一点),
 * 点击时开始计时:`APP_OPEN_CHECK_MS` 内页面一直可见就当没打开(没装 App / 浏览器拦了 /
 * 系统弹的确认框还没点),亮出「没打开?去下载」;之后页面一旦转入后台(App 起来了)就收起提示。
 */
function useOpenInApp(paneId: string | null) {
  const desktopId = useRelayStore((s) => s.currentDesktopId);
  const href = useMemo(() => {
    const deepLink = buildAppDeepLink(window.location, desktopId, paneId);
    return deepLink ? appOpenHref(deepLink, PLATFORM) : null;
  }, [desktopId, paneId]);
  const [notOpened, setNotOpened] = useState(false);
  const stopWatching = useRef<(() => void) | null>(null);

  useEffect(() => () => stopWatching.current?.(), []);

  const onOpen = useCallback(() => {
    stopWatching.current?.();
    setNotOpened(false);
    let left = false;
    const onLeave = () => {
      left = true;
      setNotOpened(false);
    };
    const onVisibility = () => {
      if (document.visibilityState === 'hidden') onLeave();
    };
    document.addEventListener('visibilitychange', onVisibility);
    window.addEventListener('pagehide', onLeave);
    const timer = setTimeout(() => {
      if (!left && document.visibilityState === 'visible') setNotOpened(true);
    }, APP_OPEN_CHECK_MS);
    stopWatching.current = () => {
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', onVisibility);
      window.removeEventListener('pagehide', onLeave);
      stopWatching.current = null;
    };
  }, []);

  return { href, onOpen, notOpened };
}

function DownloadLink({ className, label }: { className?: string; label: string }) {
  return (
    <a className={className} href={APP_DOWNLOAD_URL} target="_blank" rel="noopener noreferrer">
      {label}
    </a>
  );
}

function NotOpenedHint() {
  const t = useT();
  return (
    <div className="app-promo-missed" role="status">
      <span>{t('appLink.notOpened')}</span>
      <DownloadLink
        label={t(PLATFORM.os === 'ios' ? 'appLink.notOpenedDownloadIos' : 'appLink.notOpenedDownload')}
      />
    </div>
  );
}

/** 首页(会话列表)顶部横幅:可关闭,关闭后 7 天内不再出现。 */
export function AppBanner() {
  const t = useT();
  const [snoozed, setSnoozed] = useState(readBannerSnoozed);
  const { href, onOpen, notOpened } = useOpenInApp(null);

  if (PLATFORM.os === 'other' || snoozed) return null;

  const dismiss = () => {
    writeBannerDismissed();
    setSnoozed(true);
  };

  return (
    <section className="app-promo" aria-label={t('appLink.banner.title')}>
      <div className="app-promo-head">
        <img className="app-promo-icon" src="/icons/icon-192.png" alt="" aria-hidden="true" />
        <div className="app-promo-text">
          <div className="app-promo-title">{t('appLink.banner.title')}</div>
          <div className="app-promo-body">{t('appLink.banner.body')}</div>
        </div>
        <button
          type="button"
          className="app-promo-close"
          aria-label={t('appLink.banner.dismiss')}
          title={t('appLink.banner.dismiss')}
          onClick={dismiss}
        >
          ✕
        </button>
      </div>
      <div className="app-promo-actions">
        {href && (
          <a className="app-promo-btn is-primary" href={href} onClick={onOpen}>
            {t('appLink.open')}
          </a>
        )}
        <DownloadLink
          className="app-promo-btn"
          label={t(PLATFORM.os === 'ios' ? 'appLink.downloadIos' : 'appLink.download')}
        />
      </div>
      {notOpened && <NotOpenedHint />}
    </section>
  );
}

/** 终端视图顶部常驻的一行:网页版只有最近一屏左右,完整回看去 App(深链直达当前 pane)。 */
export function TerminalAppHint({ paneId }: { paneId: string | null }) {
  const t = useT();
  const { href, onOpen, notOpened } = useOpenInApp(paneId);

  if (PLATFORM.os === 'other') return null;

  return (
    <div className="term-app-hint">
      <div className="term-app-hint-row">
        <span className="term-app-hint-text">{t('appLink.terminal.hint')}</span>
        {href ? (
          <a className="term-app-hint-btn" href={href} onClick={onOpen}>
            {t('appLink.open')}
          </a>
        ) : (
          <DownloadLink
            className="term-app-hint-btn"
            label={t(PLATFORM.os === 'ios' ? 'appLink.downloadIos' : 'appLink.download')}
          />
        )}
      </div>
      {notOpened && <NotOpenedHint />}
    </div>
  );
}
