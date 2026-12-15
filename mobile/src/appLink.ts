/**
 * 「跳转到原生 App」引导的纯逻辑：拼深链、判平台、横幅关闭期限。
 *
 * 零运行时依赖、不碰 window / localStorage / import.meta（调用方把 location、UA、时间传进来），
 * 可被 Node 直接 import 做单测，与 `relay/mirrorMerge.ts` 等同一口径。
 *
 * ## 深链格式（权威在 `mobile-app/rust/src/pairing.rs`，两边必须一致）
 *
 * - 外层：`miniterm://open?url=<百分号编码的内层链接>`。App 的 `parse_custom_scheme_link`
 *   取 `url` 查询参数（form-urlencoded 解码，`+` 会被当成空格，所以用 `encodeURIComponent`，
 *   它把 `+` 编成 `%2B`）。内层的 `#` 编成 `%23`，不会被当成外层的片段。
 * - 内层：`<中转端点>?desktop=<桌面 id>[#pane=<pane id>]`，与 `pane_open_link` 同形，
 *   由 `parse_standard_link` 解析。首页横幅不带 `#pane=`。
 * - 中转端点必须与 App 配对时 `normalize_relay_endpoint` 规范化出的值**逐字一致**：App 按
 *   `desktop_storage_key(端点, 桌面 id)` 找本机已保存的桌面，对不上就报「未配对」。
 *   App 配对用的是桌面端二维码里的网页地址 `https://<中转>/<子路径>/?desktop=…#pair=…`，
 *   PWA 由中转托管、打开的正是这条地址（之后只改 search / hash，不改 pathname），所以按
 *   同一规则把当前页面地址规范化即可（见 `relayEndpointFromLocation`）。
 * - 已知限制：从主屏图标打开时（manifest `start_url: "/"`）页面路径是 `/`，中转部署在子路径下时
 *   拼出的端点不带子路径，与 App 扫码存下的对不上，App 会按「未配对」处理。从二维码 / 书签
 *   打开的页面不受影响。
 * - 契约测试两头锁：`mobile-app/rust/src/pairing.rs` 测试模块的 `PWA_OPEN_IN_APP_CASES`
 *   字面量是本文件的真实输出；`tests/mobilePureLogic.test.cjs`（「App 深链」那组）读取那张表，
 *   逐条核对本文件的输出。改任何一边的规则，另一边的测试都会失败，要同步更新字面量。
 *
 * ## Android
 *
 * Chrome 系浏览器用 `intent://open?url=…#Intent;scheme=miniterm;package=…;S.browser_fallback_url=…;end`：
 * Chrome 把 `#Intent` 之前的部分换回 `miniterm://` 交给 App，没装 App 时自己跳到下载页。
 * 其它浏览器（Firefox、各家 App 内置的 WebView）直接跳 `miniterm://`，由调用方在
 * `APP_OPEN_CHECK_MS` 后看页面是否仍可见，提示「没打开？去下载」。
 */

/** 原生 App 下载页（移动端 release 用 `mobile-v*` tag，不占「Latest」）。 */
export const APP_DOWNLOAD_URL =
  'https://github.com/dreamlonglll/mini-term/releases?q=mobile-v&expanded=true';

/** Android applicationId（`mobile-app/android/app/build.gradle.kts`）。 */
export const ANDROID_APP_PACKAGE = 'com.miniterm.mini_term_mobile';

/** 点「在 App 中打开」后等这么久页面仍可见，就当没打开（没装 App 或浏览器拦了）。 */
export const APP_OPEN_CHECK_MS = 1500;

/** 首页横幅关闭后多久内不再出现。 */
export const APP_BANNER_SNOOZE_MS = 7 * 24 * 60 * 60 * 1000;

/** 与 `pairing.rs::is_valid_desktop_id` 一致。 */
const DESKTOP_ID_RE = /^[A-Za-z0-9_-]{1,64}$/;
/** 与 `pairing.rs::is_valid_pane_id` 一致(冒号:GUI AI 会话的 id 是 `agent:<uuid>`)。 */
const PANE_ID_RE = /^[A-Za-z0-9_:-]{1,128}$/;

/** `window.location` 里用到的三个字段（单测里传普通对象）。 */
export interface LocationLike {
  protocol: string;
  host: string;
  pathname: string;
}

/**
 * 当前页面地址 → App 认的移动端中转端点（`ws[s]://<host>[:port]<子路径>/ws/mobile`）。
 *
 * 逐条对应 `pairing.rs::normalize_relay_endpoint`：
 * 1. scheme：`https` → `wss`，`http` → `ws`；其它（file: 等）拼不出来，返回 null。
 * 2. 主机与端口直接用 `location.host`。浏览器（WHATWG URL）已经把主机转小写、国际化域名转
 *    punycode、IPv6 加方括号，并在端口等于该 scheme 默认端口时省略它；Rust `url` crate 的
 *    `host_str()` / `port()` 是同一套规则。http↔ws、https↔wss 的默认端口相同（80 / 443），
 *    换 scheme 不影响端口要不要写。
 * 3. 子路径：去掉末尾所有 `/`；以 `/ws/mobile` 或 `/ws/desktop` 结尾的剥掉后再去一次末尾 `/`。
 *    多一条 PWA 侧的规则：先去掉末尾的 `index.html`（中转的静态目录也响应 `/index.html`，
 *    桌面端生成的链接从不带它，App 配对时看到的是去掉它之后的目录）。
 * 4. 拼成 `<scheme>://<host><子路径>/ws/mobile`。
 */
export function relayEndpointFromLocation(loc: LocationLike): string | null {
  const protocol = loc.protocol.toLowerCase();
  const scheme = protocol === 'https:' ? 'wss' : protocol === 'http:' ? 'ws' : null;
  if (!scheme || !loc.host) return null;
  let base = loc.pathname.replace(/(^|\/)index\.html$/, '$1').replace(/\/+$/, '');
  for (const suffix of ['/ws/mobile', '/ws/desktop']) {
    if (base.endsWith(suffix)) {
      base = base.slice(0, -suffix.length).replace(/\/+$/, '');
      break;
    }
  }
  return `${scheme}://${loc.host}${base}/ws/mobile`;
}

/**
 * 内层链接：`<端点>?desktop=<id>[#pane=<pane>]`（`pane_open_link` 同形）。
 * 不合法的 id 直接省略（App 那边同样会忽略）：没有桌面 id 时 App 按端点找唯一一台。
 */
export function buildAppInnerLink(
  endpoint: string,
  desktopId: string | null | undefined,
  paneId?: string | null,
): string {
  let link = endpoint;
  if (desktopId && DESKTOP_ID_RE.test(desktopId)) link += `?desktop=${desktopId}`;
  if (paneId && PANE_ID_RE.test(paneId)) link += `#pane=${paneId}`;
  return link;
}

/** `miniterm://open?url=<编码后的内层链接>`；页面地址拼不出端点时返回 null。 */
export function buildAppDeepLink(
  loc: LocationLike,
  desktopId: string | null | undefined,
  paneId?: string | null,
): string | null {
  const endpoint = relayEndpointFromLocation(loc);
  if (!endpoint) return null;
  return `miniterm://open?url=${encodeURIComponent(buildAppInnerLink(endpoint, desktopId, paneId))}`;
}

/**
 * `miniterm://…` 深链 → Android Chrome 的 intent 链接。
 * 深链里没有未编码的 `#`（内层的已编成 `%23`），`#Intent` 直接接在后面；
 * 回落地址整体 `encodeURIComponent`，其中的 `;` `#` `?` `&` 都会被编码，不会截断 intent 字段。
 */
export function toAndroidIntentLink(deepLink: string, fallbackUrl = APP_DOWNLOAD_URL): string {
  const prefix = 'miniterm://';
  const rest = deepLink.startsWith(prefix) ? deepLink.slice(prefix.length) : deepLink;
  return (
    `intent://${rest}#Intent;scheme=miniterm;package=${ANDROID_APP_PACKAGE};` +
    `S.browser_fallback_url=${encodeURIComponent(fallbackUrl)};end`
  );
}

export type AppOs = 'android' | 'ios' | 'other';

export interface AppPlatform {
  os: AppOs;
  /** 用 intent:// 唤起（Android 上的 Chrome 系浏览器；内置 WebView 不认，走 miniterm://） */
  useIntent: boolean;
}

/**
 * 按 UA 判平台。iPadOS 13+ 默认报桌面版 Safari 的 UA（`Macintosh`），靠触点数认出来。
 * Android 上的 WebView（UA 带 `; wv)`）与微信 / QQ / 微博 / 钉钉等内置浏览器多半不处理
 * intent://，一律走 miniterm:// + 超时提示。
 */
export function detectAppPlatform(ua: string, maxTouchPoints = 0): AppPlatform {
  if (/android/i.test(ua)) {
    const chromeLike = /Chrome\/\d+/.test(ua);
    const embedded = /; wv\)|MicroMessenger|QQ\/|MQQBrowser|Weibo|DingTalk|AlipayClient/i.test(ua);
    return { os: 'android', useIntent: chromeLike && !embedded };
  }
  if (/iPhone|iPad|iPod/.test(ua) || (/Macintosh/.test(ua) && maxTouchPoints > 1)) {
    return { os: 'ios', useIntent: false };
  }
  return { os: 'other', useIntent: false };
}

/** 点「在 App 中打开」实际跳转的地址：Android Chrome 系用 intent，其余用 miniterm://。 */
export function appOpenHref(deepLink: string, platform: AppPlatform): string {
  return platform.useIntent ? toAndroidIntentLink(deepLink) : deepLink;
}

/** localStorage 里存的关闭时刻（毫秒时间戳字符串）→ 数字；读不懂当没关过。 */
export function parseDismissedAt(raw: string | null | undefined): number | null {
  if (!raw) return null;
  const value = Number(raw);
  return Number.isFinite(value) && value > 0 ? value : null;
}

/**
 * 首页横幅此刻是否处于「已关闭」期内（关闭后 7 天）。
 * 关闭时刻晚于现在（改过系统时间）按失效处理，免得横幅被一个未来时间戳无限期藏起来。
 */
export function isAppBannerSnoozed(dismissedAt: number | null, now: number): boolean {
  if (dismissedAt === null) return false;
  const elapsed = now - dismissedAt;
  return elapsed >= 0 && elapsed < APP_BANNER_SNOOZE_MS;
}
