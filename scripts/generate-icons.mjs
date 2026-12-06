#!/usr/bin/env node
/**
 * Mini-Term 全平台应用图标一键生成脚本（零 npm 依赖）。
 *
 * 唯一设计源：方案 C「光缝棱镜 · Split Cursor」（同步写出 docs/icon.svg）。
 * 通过本机 Chromium / Edge headless（Skia 矢量引擎）按目标物理尺寸直接光栅化，
 * 并用 Node 标准库完成 iOS 24-bit RGB 剥离与 Windows 多帧 PNG-in-ICO 封装。
 *
 * 用法：
 *   node scripts/generate-icons.mjs
 *
 * 可选环境变量：
 *   CHROME_BIN   指定 Chrome / Edge / Chromium 可执行文件路径
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { execFile } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');

// ────────────────────────── 1. 矢量几何构建 ──────────────────────────

/** 连续曲率超椭圆（Apple macOS / iOS 风格 Squircle） */
function squirclePath(cx, cy, r) {
  const x0 = cx - r, x1 = cx + r;
  const y0 = cy - r, y1 = cy + r;
  const c = r * 0.448;
  const h = r * 0.146;
  return [
    `M ${cx} ${y0}`,
    `L ${x1 - c} ${y0}`,
    `C ${x1 - h} ${y0}, ${x1} ${y0 + h}, ${x1} ${y0 + c}`,
    `L ${x1} ${y1 - c}`,
    `C ${x1} ${y1 - h}, ${x1 - h} ${y1}, ${x1 - c} ${y1}`,
    `L ${x0 + c} ${y1}`,
    `C ${x0 + h} ${y1}, ${x0} ${y1 - h}, ${x0} ${y1 - c}`,
    `L ${x0} ${y0 + c}`,
    `C ${x0} ${y0 + h}, ${x0 + h} ${y0}, ${x0 + c} ${y0}`,
    'Z',
  ].join(' ');
}

/** 贴合外超椭圆曲率的分屏面板路径（外角严格同心，内接缝角取平滑圆角） */
function panePath(x0, y0, x1, y1, bounds, rIn = 28) {
  const { ix0, ix1, iy0, iy1, ic, ih } = bounds;
  const isL = Math.abs(x0 - ix0) < 1;
  const isR = Math.abs(x1 - ix1) < 1;
  const isT = Math.abs(y0 - iy0) < 1;
  const isB = Math.abs(y1 - iy1) < 1;

  const tlX = (isL && isT) ? x0 + ic : x0 + rIn;
  const trX = (isR && isT) ? x1 - ic : x1 - rIn;
  const trY = (isR && isT) ? y0 + ic : y0 + rIn;
  const brY = (isR && isB) ? y1 - ic : y1 - rIn;
  const brX = (isR && isB) ? x1 - ic : x1 - rIn;
  const blX = (isL && isB) ? x0 + ic : x0 + rIn;
  const blY = (isL && isB) ? y1 - ic : y1 - rIn;
  const tlY = (isL && isT) ? y0 + ic : y0 + rIn;

  const segTR = (isR && isT)
    ? `C ${x1 - ih} ${y0}, ${x1} ${y0 + ih}, ${x1} ${trY}`
    : `Q ${x1} ${y0} ${x1} ${trY}`;
  const segBR = (isR && isB)
    ? `C ${x1} ${y1 - ih}, ${x1 - ih} ${y1}, ${brX} ${y1}`
    : `Q ${x1} ${y1} ${brX} ${y1}`;
  const segBL = (isL && isB)
    ? `C ${x0 + ih} ${y1}, ${x0} ${y1 - ih}, ${x0} ${blY}`
    : `Q ${x0} ${y1} ${x0} ${blY}`;
  const segTL = (isL && isT)
    ? `C ${x0} ${y0 + ih}, ${x0 + ih} ${y0}, ${tlX} ${y0}`
    : `Q ${x0} ${y0} ${tlX} ${y0}`;

  return [
    `M ${tlX} ${y0}`,
    `L ${trX} ${y0}`,
    segTR,
    `L ${x1} ${brY}`,
    segBR,
    `L ${blX} ${y1}`,
    segBL,
    `L ${x0} ${tlY}`,
    segTL,
    'Z',
  ].join(' ');
}

function makeBounds(cx, cy, rInner) {
  return {
    ix0: cx - rInner,
    ix1: cx + rInner,
    iy0: cy - rInner,
    iy1: cy + rInner,
    ic: rInner * 0.448,
    ih: rInner * 0.146,
  };
}

/**
 * 构建方案 C「光缝棱镜 · Split Cursor」的 4 种平台变体 SVG：
 * - standard    : 带同心超椭圆外壳 + 柔阴影（docs/icon.svg / docs/icon.png / macOS / Linux / PWA / LaunchImage / ICO>=48）
 * - compact     : 饱满无投影、符号加粗（Windows ICO 16/24/32px 任务栏与资源管理器特化）
 * - fullbleed   : 无圆角满幅深曜石底（iOS AppIcon 24-bit RGB / apple-touch-icon）
 * - adaptive_fg : 透明底 + 严守 Android 66dp 安全区的前景双翼层（配 #141210 背景色）
 */
function buildIconSvg(variant) {
  if (variant === 'standard') {
    const cx = 512, cy = 504, rOuter = 440, rInner = 388;
    const sqOuter = squirclePath(cx, cy, rOuter);
    const sqRim = squirclePath(cx, cy, rOuter - 2);
    const sqWell = squirclePath(cx, cy, rInner + 8);
    const b = makeBounds(cx, cy, rInner);
    const leftPane = panePath(b.ix0, b.iy0, 536, b.iy1, b, 28);
    const rightPane = panePath(572, b.iy0, b.ix1, b.iy1, b, 28);

    return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <clipPath id="clipOuter"><path d="${sqOuter}"/></clipPath>
    <clipPath id="clipLeft"><path d="${leftPane}"/></clipPath>
    <clipPath id="clipRight"><path d="${rightPane}"/></clipPath>

    <filter id="dropShadow" x="-16%" y="-12%" width="132%" height="136%">
      <feDropShadow dx="0" dy="20" stdDeviation="22" flood-color="#000000" flood-opacity="0.44"/>
      <feDropShadow dx="0" dy="4" stdDeviation="6" flood-color="#000000" flood-opacity="0.28"/>
    </filter>

    <linearGradient id="baseGrad" x1="0.15" y1="0" x2="0.85" y2="1">
      <stop offset="0%" stop-color="#28231F"/>
      <stop offset="50%" stop-color="#141210"/>
      <stop offset="100%" stop-color="#0B0908"/>
    </linearGradient>

    <linearGradient id="rimGrad" x1="0.5" y1="0" x2="0.5" y2="1">
      <stop offset="0%" stop-color="#FFF4E8" stop-opacity="0.30"/>
      <stop offset="35%" stop-color="#FFE6CE" stop-opacity="0.11"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.04"/>
    </linearGradient>

    <radialGradient id="auroraAmber" cx="0.30" cy="0.50" r="0.54">
      <stop offset="0%" stop-color="#F28A4B" stop-opacity="0.24"/>
      <stop offset="55%" stop-color="#C8622C" stop-opacity="0.06"/>
      <stop offset="100%" stop-color="#C8622C" stop-opacity="0"/>
    </radialGradient>
    <radialGradient id="auroraGreen" cx="0.76" cy="0.46" r="0.48">
      <stop offset="0%" stop-color="#3AE896" stop-opacity="0.20"/>
      <stop offset="58%" stop-color="#1BB568" stop-opacity="0.05"/>
      <stop offset="100%" stop-color="#1BB568" stop-opacity="0"/>
    </radialGradient>

    <linearGradient id="wingLeft" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#2C241E"/>
      <stop offset="100%" stop-color="#161210"/>
    </linearGradient>
    <radialGradient id="leftGlow" cx="0.56" cy="0.50" r="0.58">
      <stop offset="0%" stop-color="#F48F50" stop-opacity="0.24"/>
      <stop offset="52%" stop-color="#DA7038" stop-opacity="0.07"/>
      <stop offset="100%" stop-color="#DA7038" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="wingLeftRim" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#FFD0A6" stop-opacity="0.38"/>
      <stop offset="55%" stop-color="#F08B4D" stop-opacity="0.16"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.05"/>
    </linearGradient>

    <linearGradient id="wingRight" x1="1" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#202320"/>
      <stop offset="100%" stop-color="#121211"/>
    </linearGradient>
    <radialGradient id="rightGlow" cx="0.52" cy="0.54" r="0.62">
      <stop offset="0%" stop-color="#45EB9B" stop-opacity="0.18"/>
      <stop offset="55%" stop-color="#1FB86A" stop-opacity="0.05"/>
      <stop offset="100%" stop-color="#1FB86A" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="wingRightRim" x1="1" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#80F6BC" stop-opacity="0.34"/>
      <stop offset="55%" stop-color="#38DF8C" stop-opacity="0.12"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.05"/>
    </linearGradient>

    <linearGradient id="spineGrad" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#FFD2A8" stop-opacity="0"/>
      <stop offset="16%" stop-color="#FFCA9A" stop-opacity="0.75"/>
      <stop offset="48%" stop-color="#F48F50" stop-opacity="1"/>
      <stop offset="82%" stop-color="#48EC9C" stop-opacity="0.85"/>
      <stop offset="100%" stop-color="#48EC9C" stop-opacity="0"/>
    </linearGradient>

    <linearGradient id="chevronGrad" x1="0.1" y1="0" x2="0.9" y2="1">
      <stop offset="0%" stop-color="#FFC794"/>
      <stop offset="46%" stop-color="#F38B4C"/>
      <stop offset="100%" stop-color="#C85D28"/>
    </linearGradient>

    <linearGradient id="cursorBarGrad" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0%" stop-color="#7AF7B9"/>
      <stop offset="55%" stop-color="#3BE08E"/>
      <stop offset="100%" stop-color="#1AB366"/>
    </linearGradient>
    <linearGradient id="greenDotGrad" x1="0.2" y1="0" x2="0.8" y2="1">
      <stop offset="0%" stop-color="#96FDCA"/>
      <stop offset="52%" stop-color="#3DE391"/>
      <stop offset="100%" stop-color="#19AD62"/>
    </linearGradient>
    <radialGradient id="haloGreen" cx="0.5" cy="0.5" r="0.5">
      <stop offset="0%" stop-color="#3DE391" stop-opacity="0.52"/>
      <stop offset="48%" stop-color="#22C55E" stop-opacity="0.18"/>
      <stop offset="100%" stop-color="#22C55E" stop-opacity="0"/>
    </radialGradient>

    <filter id="glowAmber" x="-45%" y="-45%" width="190%" height="190%">
      <feGaussianBlur stdDeviation="15" result="b"/>
      <feColorMatrix in="b" type="matrix" values="1 0 0 0 0  0 0.72 0 0 0  0 0 0.45 0 0  0 0 0 0.58 0" result="b2"/>
      <feMerge>
        <feMergeNode in="b2"/>
        <feMergeNode in="SourceGraphic"/>
      </feMerge>
    </filter>
    <filter id="softGreen" x="-80%" y="-80%" width="260%" height="260%">
      <feDropShadow dx="0" dy="0" stdDeviation="12" flood-color="#34E08C" flood-opacity="0.68"/>
    </filter>
    <filter id="glowSpine" x="-300%" y="-10%" width="700%" height="120%">
      <feGaussianBlur stdDeviation="8" result="b"/>
      <feMerge>
        <feMergeNode in="b"/>
        <feMergeNode in="SourceGraphic"/>
      </feMerge>
    </filter>
  </defs>

  <g filter="url(#dropShadow)">
    <path d="${sqOuter}" fill="url(#baseGrad)"/>
  </g>

  <g clip-path="url(#clipOuter)">
    <rect width="1024" height="1024" fill="url(#auroraAmber)"/>
    <rect width="1024" height="1024" fill="url(#auroraGreen)"/>

    <path d="${sqWell}" fill="#080706" fill-opacity="0.72"/>

    <path d="${leftPane}" fill="url(#wingLeft)"/>
    <g clip-path="url(#clipLeft)">
      <rect x="${b.ix0}" y="${b.iy0}" width="${536 - b.ix0}" height="${b.iy1 - b.iy0}" fill="url(#leftGlow)"/>
    </g>
    <path d="${leftPane}" fill="none" stroke="url(#wingLeftRim)" stroke-width="3"/>

    <path d="${rightPane}" fill="url(#wingRight)"/>
    <g clip-path="url(#clipRight)">
      <rect x="572" y="${b.iy0}" width="${b.ix1 - 572}" height="${b.iy1 - b.iy0}" fill="url(#rightGlow)"/>
    </g>
    <path d="${rightPane}" fill="none" stroke="url(#wingRightRim)" stroke-width="3"/>

    <g filter="url(#glowSpine)">
      <rect x="550" y="178" width="8" height="652" rx="4" fill="url(#spineGrad)"/>
    </g>

    <g filter="url(#glowAmber)">
      <path d="M 228 342 L 432 498 L 228 654" fill="none" stroke="url(#chevronGrad)" stroke-width="66" stroke-linecap="round" stroke-linejoin="round"/>
    </g>

    <circle cx="792" cy="228" r="60" fill="url(#haloGreen)"/>
    <circle cx="792" cy="228" r="28" fill="url(#greenDotGrad)" filter="url(#softGreen)"/>

    <g filter="url(#softGreen)">
      <rect x="642" y="618" width="184" height="58" rx="29" fill="url(#cursorBarGrad)"/>
    </g>

    <rect x="642" y="486" width="152" height="22" rx="11" fill="#E6F5EC" fill-opacity="0.16"/>
    <rect x="642" y="530" width="104" height="22" rx="11" fill="#E6F5EC" fill-opacity="0.09"/>

    <path d="${sqRim}" fill="none" stroke="url(#rimGrad)" stroke-width="4"/>
  </g>
</svg>`;
  }

  if (variant === 'compact') {
    // 专为 16 / 24 / 32px Windows 任务栏与文件管理器优化：撑满画布、无投影留白、线条加粗高对比
    const cx = 512, cy = 512, rOuter = 492, rInner = 446;
    const sqOuter = squirclePath(cx, cy, rOuter);
    const sqRim = squirclePath(cx, cy, rOuter - 8);
    const sqWell = squirclePath(cx, cy, rInner + 10);
    const b = makeBounds(cx, cy, rInner);
    const leftPane = panePath(b.ix0, b.iy0, 534, b.iy1, b, 34);
    const rightPane = panePath(586, b.iy0, b.ix1, b.iy1, b, 34);

    return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <clipPath id="clipOuter"><path d="${sqOuter}"/></clipPath>
    <linearGradient id="baseGrad" x1="0.15" y1="0" x2="0.85" y2="1">
      <stop offset="0%" stop-color="#2D2722"/>
      <stop offset="55%" stop-color="#171412"/>
      <stop offset="100%" stop-color="#0D0B0A"/>
    </linearGradient>
    <linearGradient id="rimGrad" x1="0.5" y1="0" x2="0.5" y2="1">
      <stop offset="0%" stop-color="#FFF4E8" stop-opacity="0.42"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.10"/>
    </linearGradient>
    <linearGradient id="wingLeft" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#312821"/>
      <stop offset="100%" stop-color="#191412"/>
    </linearGradient>
    <linearGradient id="wingRight" x1="1" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#232824"/>
      <stop offset="100%" stop-color="#141514"/>
    </linearGradient>
    <linearGradient id="spineGrad" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#FFD2A8" stop-opacity="0.15"/>
      <stop offset="22%" stop-color="#F7985A" stop-opacity="1"/>
      <stop offset="78%" stop-color="#48EC9C" stop-opacity="1"/>
      <stop offset="100%" stop-color="#48EC9C" stop-opacity="0.15"/>
    </linearGradient>
    <linearGradient id="chevronGrad" x1="0.1" y1="0" x2="0.9" y2="1">
      <stop offset="0%" stop-color="#FFD0A2"/>
      <stop offset="50%" stop-color="#F69050"/>
      <stop offset="100%" stop-color="#D2652C"/>
    </linearGradient>
    <linearGradient id="greenGrad" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#8DFCC4"/>
      <stop offset="100%" stop-color="#22C572"/>
    </linearGradient>
  </defs>

  <g clip-path="url(#clipOuter)">
    <path d="${sqOuter}" fill="url(#baseGrad)"/>
    <path d="${sqWell}" fill="#080706" fill-opacity="0.78"/>
    <path d="${leftPane}" fill="url(#wingLeft)" stroke="#FFCCA2" stroke-opacity="0.28" stroke-width="8"/>
    <path d="${rightPane}" fill="url(#wingRight)" stroke="#80F6BC" stroke-opacity="0.26" stroke-width="8"/>

    <!-- 加粗光刃，16px 下稳定占据可见亮线 -->
    <rect x="550" y="136" width="20" height="752" rx="10" fill="url(#spineGrad)"/>

    <!-- 饱满加粗 > -->
    <path d="M 192 318 L 434 512 L 192 706" fill="none" stroke="url(#chevronGrad)" stroke-width="88" stroke-linecap="round" stroke-linejoin="round"/>

    <!-- 右翼加粗翡翠状态灯 + 光标条（略去极细暗灰辅助线） -->
    <circle cx="806" cy="240" r="46" fill="url(#greenGrad)"/>
    <rect x="650" y="644" width="214" height="78" rx="39" fill="url(#greenGrad)"/>

    <path d="${sqRim}" fill="none" stroke="url(#rimGrad)" stroke-width="14"/>
  </g>
</svg>`;
  }

  if (variant === 'fullbleed') {
    // 专为 iOS AppIcon (纯 24-bit RGB，系统自动裁超椭圆) 与 apple-touch-icon 设计：全幅深曜石底，绝无四角黑边残留
    const cx = 512, cy = 512, rInner = 434;
    const sqWell = squirclePath(cx, cy, rInner + 10);
    const b = makeBounds(cx, cy, rInner);
    const leftPane = panePath(b.ix0, b.iy0, 538, b.iy1, b, 30);
    const rightPane = panePath(578, b.iy0, b.ix1, b.iy1, b, 30);

    return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <clipPath id="clipLeft"><path d="${leftPane}"/></clipPath>
    <clipPath id="clipRight"><path d="${rightPane}"/></clipPath>

    <linearGradient id="baseGrad" x1="0.15" y1="0" x2="0.85" y2="1">
      <stop offset="0%" stop-color="#28231F"/>
      <stop offset="50%" stop-color="#141210"/>
      <stop offset="100%" stop-color="#0B0908"/>
    </linearGradient>

    <radialGradient id="auroraAmber" cx="0.28" cy="0.50" r="0.56">
      <stop offset="0%" stop-color="#F28A4B" stop-opacity="0.24"/>
      <stop offset="55%" stop-color="#C8622C" stop-opacity="0.06"/>
      <stop offset="100%" stop-color="#C8622C" stop-opacity="0"/>
    </radialGradient>
    <radialGradient id="auroraGreen" cx="0.78" cy="0.46" r="0.50">
      <stop offset="0%" stop-color="#3AE896" stop-opacity="0.20"/>
      <stop offset="58%" stop-color="#1BB568" stop-opacity="0.05"/>
      <stop offset="100%" stop-color="#1BB568" stop-opacity="0"/>
    </radialGradient>

    <linearGradient id="wingLeft" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#2C241E"/>
      <stop offset="100%" stop-color="#161210"/>
    </linearGradient>
    <radialGradient id="leftGlow" cx="0.56" cy="0.50" r="0.58">
      <stop offset="0%" stop-color="#F48F50" stop-opacity="0.24"/>
      <stop offset="52%" stop-color="#DA7038" stop-opacity="0.07"/>
      <stop offset="100%" stop-color="#DA7038" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="wingLeftRim" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#FFD0A6" stop-opacity="0.38"/>
      <stop offset="55%" stop-color="#F08B4D" stop-opacity="0.16"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.05"/>
    </linearGradient>

    <linearGradient id="wingRight" x1="1" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#202320"/>
      <stop offset="100%" stop-color="#121211"/>
    </linearGradient>
    <radialGradient id="rightGlow" cx="0.52" cy="0.54" r="0.62">
      <stop offset="0%" stop-color="#45EB9B" stop-opacity="0.18"/>
      <stop offset="55%" stop-color="#1FB86A" stop-opacity="0.05"/>
      <stop offset="100%" stop-color="#1FB86A" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="wingRightRim" x1="1" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#80F6BC" stop-opacity="0.34"/>
      <stop offset="55%" stop-color="#38DF8C" stop-opacity="0.12"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.05"/>
    </linearGradient>

    <linearGradient id="spineGrad" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#FFD2A8" stop-opacity="0"/>
      <stop offset="15%" stop-color="#FFCA9A" stop-opacity="0.78"/>
      <stop offset="48%" stop-color="#F48F50" stop-opacity="1"/>
      <stop offset="82%" stop-color="#48EC9C" stop-opacity="0.88"/>
      <stop offset="100%" stop-color="#48EC9C" stop-opacity="0"/>
    </linearGradient>

    <linearGradient id="chevronGrad" x1="0.1" y1="0" x2="0.9" y2="1">
      <stop offset="0%" stop-color="#FFC794"/>
      <stop offset="46%" stop-color="#F38B4C"/>
      <stop offset="100%" stop-color="#C85D28"/>
    </linearGradient>
    <linearGradient id="cursorBarGrad" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0%" stop-color="#7AF7B9"/>
      <stop offset="55%" stop-color="#3BE08E"/>
      <stop offset="100%" stop-color="#1AB366"/>
    </linearGradient>
    <linearGradient id="greenDotGrad" x1="0.2" y1="0" x2="0.8" y2="1">
      <stop offset="0%" stop-color="#96FDCA"/>
      <stop offset="52%" stop-color="#3DE391"/>
      <stop offset="100%" stop-color="#19AD62"/>
    </linearGradient>
    <radialGradient id="haloGreen" cx="0.5" cy="0.5" r="0.5">
      <stop offset="0%" stop-color="#3DE391" stop-opacity="0.52"/>
      <stop offset="48%" stop-color="#22C55E" stop-opacity="0.18"/>
      <stop offset="100%" stop-color="#22C55E" stop-opacity="0"/>
    </radialGradient>

    <filter id="glowAmber" x="-45%" y="-45%" width="190%" height="190%">
      <feGaussianBlur stdDeviation="16" result="b"/>
      <feColorMatrix in="b" type="matrix" values="1 0 0 0 0  0 0.72 0 0 0  0 0 0.45 0 0  0 0 0 0.58 0" result="b2"/>
      <feMerge><feMergeNode in="b2"/><feMergeNode in="SourceGraphic"/></feMerge>
    </filter>
    <filter id="softGreen" x="-80%" y="-80%" width="260%" height="260%">
      <feDropShadow dx="0" dy="0" stdDeviation="13" flood-color="#34E08C" flood-opacity="0.68"/>
    </filter>
    <filter id="glowSpine" x="-300%" y="-10%" width="700%" height="120%">
      <feGaussianBlur stdDeviation="9" result="b"/>
      <feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge>
    </filter>
  </defs>

  <!-- 满幅暖曜石底板 -->
  <rect width="1024" height="1024" fill="url(#baseGrad)"/>
  <rect width="1024" height="1024" fill="url(#auroraAmber)"/>
  <rect width="1024" height="1024" fill="url(#auroraGreen)"/>

  <path d="${sqWell}" fill="#080706" fill-opacity="0.72"/>

  <path d="${leftPane}" fill="url(#wingLeft)"/>
  <g clip-path="url(#clipLeft)">
    <rect x="${b.ix0}" y="${b.iy0}" width="${538 - b.ix0}" height="${b.iy1 - b.iy0}" fill="url(#leftGlow)"/>
  </g>
  <path d="${leftPane}" fill="none" stroke="url(#wingLeftRim)" stroke-width="3.5"/>

  <path d="${rightPane}" fill="url(#wingRight)"/>
  <g clip-path="url(#clipRight)">
    <rect x="578" y="${b.iy0}" width="${b.ix1 - 578}" height="${b.iy1 - b.iy0}" fill="url(#rightGlow)"/>
  </g>
  <path d="${rightPane}" fill="none" stroke="url(#wingRightRim)" stroke-width="3.5"/>

  <g filter="url(#glowSpine)">
    <rect x="553" y="146" width="10" height="732" rx="5" fill="url(#spineGrad)"/>
  </g>

  <g filter="url(#glowAmber)">
    <path d="M 196 332 L 424 506 L 196 680" fill="none" stroke="url(#chevronGrad)" stroke-width="74" stroke-linecap="round" stroke-linejoin="round"/>
  </g>

  <circle cx="822" cy="206" r="68" fill="url(#haloGreen)"/>
  <circle cx="822" cy="206" r="32" fill="url(#greenDotGrad)" filter="url(#softGreen)"/>

  <g filter="url(#softGreen)">
    <rect x="656" y="638" width="206" height="64" rx="32" fill="url(#cursorBarGrad)"/>
  </g>

  <rect x="656" y="492" width="170" height="24" rx="12" fill="#E6F5EC" fill-opacity="0.16"/>
  <rect x="656" y="540" width="116" height="24" rx="12" fill="#E6F5EC" fill-opacity="0.09"/>
</svg>`;
  }

  if (variant === 'adaptive_fg') {
    // 专为 Android Adaptive Icon 前景层设计（108dp 画布，内容严守 66dp 安全圆 r≈312，配 #141210 背景色无缝融合）
    const cx = 512, cy = 512, rInner = 244;
    const sqWell = squirclePath(cx, cy, rInner + 6);
    const b = makeBounds(cx, cy, rInner);
    const leftPane = panePath(b.ix0, b.iy0, 526, b.iy1, b, 18);
    const rightPane = panePath(550, b.iy0, b.ix1, b.iy1, b, 18);

    return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <clipPath id="clipLeft"><path d="${leftPane}"/></clipPath>
    <clipPath id="clipRight"><path d="${rightPane}"/></clipPath>

    <!-- 柔和冷暖微光晕，平滑融入 #141210 背景层，绝不出现硬边 -->
    <radialGradient id="auroraAmber" cx="0.39" cy="0.50" r="0.40">
      <stop offset="0%" stop-color="#F28A4B" stop-opacity="0.26"/>
      <stop offset="55%" stop-color="#C8622C" stop-opacity="0.07"/>
      <stop offset="100%" stop-color="#C8622C" stop-opacity="0"/>
    </radialGradient>
    <radialGradient id="auroraGreen" cx="0.66" cy="0.48" r="0.36">
      <stop offset="0%" stop-color="#3AE896" stop-opacity="0.22"/>
      <stop offset="58%" stop-color="#1BB568" stop-opacity="0.05"/>
      <stop offset="100%" stop-color="#1BB568" stop-opacity="0"/>
    </radialGradient>

    <linearGradient id="wingLeft" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#2D251F"/>
      <stop offset="100%" stop-color="#171311"/>
    </linearGradient>
    <radialGradient id="leftGlow" cx="0.56" cy="0.50" r="0.58">
      <stop offset="0%" stop-color="#F48F50" stop-opacity="0.24"/>
      <stop offset="55%" stop-color="#DA7038" stop-opacity="0.06"/>
      <stop offset="100%" stop-color="#DA7038" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="wingLeftRim" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#FFD0A6" stop-opacity="0.42"/>
      <stop offset="55%" stop-color="#F08B4D" stop-opacity="0.18"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.06"/>
    </linearGradient>

    <linearGradient id="wingRight" x1="1" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#212522"/>
      <stop offset="100%" stop-color="#131312"/>
    </linearGradient>
    <radialGradient id="rightGlow" cx="0.52" cy="0.54" r="0.62">
      <stop offset="0%" stop-color="#45EB9B" stop-opacity="0.20"/>
      <stop offset="55%" stop-color="#1FB86A" stop-opacity="0.05"/>
      <stop offset="100%" stop-color="#1FB86A" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="wingRightRim" x1="1" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#80F6BC" stop-opacity="0.38"/>
      <stop offset="55%" stop-color="#38DF8C" stop-opacity="0.14"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.06"/>
    </linearGradient>

    <linearGradient id="spineGrad" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#FFD2A8" stop-opacity="0"/>
      <stop offset="16%" stop-color="#FFCA9A" stop-opacity="0.80"/>
      <stop offset="48%" stop-color="#F48F50" stop-opacity="1"/>
      <stop offset="82%" stop-color="#48EC9C" stop-opacity="0.88"/>
      <stop offset="100%" stop-color="#48EC9C" stop-opacity="0"/>
    </linearGradient>

    <linearGradient id="chevronGrad" x1="0.1" y1="0" x2="0.9" y2="1">
      <stop offset="0%" stop-color="#FFC794"/>
      <stop offset="46%" stop-color="#F38B4C"/>
      <stop offset="100%" stop-color="#C85D28"/>
    </linearGradient>
    <linearGradient id="cursorBarGrad" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0%" stop-color="#7AF7B9"/>
      <stop offset="55%" stop-color="#3BE08E"/>
      <stop offset="100%" stop-color="#1AB366"/>
    </linearGradient>
    <linearGradient id="greenDotGrad" x1="0.2" y1="0" x2="0.8" y2="1">
      <stop offset="0%" stop-color="#96FDCA"/>
      <stop offset="52%" stop-color="#3DE391"/>
      <stop offset="100%" stop-color="#19AD62"/>
    </linearGradient>
    <radialGradient id="haloGreen" cx="0.5" cy="0.5" r="0.5">
      <stop offset="0%" stop-color="#3DE391" stop-opacity="0.55"/>
      <stop offset="48%" stop-color="#22C55E" stop-opacity="0.18"/>
      <stop offset="100%" stop-color="#22C55E" stop-opacity="0"/>
    </radialGradient>

    <filter id="glowAmber" x="-45%" y="-45%" width="190%" height="190%">
      <feGaussianBlur stdDeviation="11" result="b"/>
      <feColorMatrix in="b" type="matrix" values="1 0 0 0 0  0 0.72 0 0 0  0 0 0.45 0 0  0 0 0 0.58 0" result="b2"/>
      <feMerge><feMergeNode in="b2"/><feMergeNode in="SourceGraphic"/></feMerge>
    </filter>
    <filter id="softGreen" x="-80%" y="-80%" width="260%" height="260%">
      <feDropShadow dx="0" dy="0" stdDeviation="9" flood-color="#34E08C" flood-opacity="0.68"/>
    </filter>
    <filter id="glowSpine" x="-300%" y="-10%" width="700%" height="120%">
      <feGaussianBlur stdDeviation="5" result="b"/>
      <feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge>
    </filter>
  </defs>

  <rect width="1024" height="1024" fill="url(#auroraAmber)"/>
  <rect width="1024" height="1024" fill="url(#auroraGreen)"/>

  <path d="${sqWell}" fill="#080706" fill-opacity="0.62"/>

  <path d="${leftPane}" fill="url(#wingLeft)"/>
  <g clip-path="url(#clipLeft)">
    <rect x="${b.ix0}" y="${b.iy0}" width="${526 - b.ix0}" height="${b.iy1 - b.iy0}" fill="url(#leftGlow)"/>
  </g>
  <path d="${leftPane}" fill="none" stroke="url(#wingLeftRim)" stroke-width="2.5"/>

  <path d="${rightPane}" fill="url(#wingRight)"/>
  <g clip-path="url(#clipRight)">
    <rect x="550" y="${b.iy0}" width="${b.ix1 - 550}" height="${b.iy1 - b.iy0}" fill="url(#rightGlow)"/>
  </g>
  <path d="${rightPane}" fill="none" stroke="url(#wingRightRim)" stroke-width="2.5"/>

  <g filter="url(#glowSpine)">
    <rect x="535" y="308" width="6" height="408" rx="3" fill="url(#spineGrad)"/>
  </g>

  <g filter="url(#glowAmber)">
    <path d="M 332 410 L 460 508 L 332 606" fill="none" stroke="url(#chevronGrad)" stroke-width="44" stroke-linecap="round" stroke-linejoin="round"/>
  </g>

  <circle cx="688" cy="340" r="40" fill="url(#haloGreen)"/>
  <circle cx="688" cy="340" r="18" fill="url(#greenDotGrad)" filter="url(#softGreen)"/>

  <g filter="url(#softGreen)">
    <rect x="594" y="584" width="116" height="38" rx="19" fill="url(#cursorBarGrad)"/>
  </g>

  <rect x="594" y="500" width="96" height="14" rx="7" fill="#E6F5EC" fill-opacity="0.16"/>
  <rect x="594" y="528" width="66" height="14" rx="7" fill="#E6F5EC" fill-opacity="0.09"/>
</svg>`;
  }

  throw new Error(`Unknown icon variant: ${variant}`);
}

// ────────────────────────── 2. 浏览器定位与渲染 ──────────────────────────

function findBrowser() {
  if (process.env.CHROME_BIN && fs.existsSync(process.env.CHROME_BIN)) {
    return process.env.CHROME_BIN;
  }
  const candidates = process.platform === 'win32'
    ? [
        'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
        'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
        'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
        'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
      ]
    : process.platform === 'darwin'
    ? [
        '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
        '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
        '/Applications/Chromium.app/Contents/MacOS/Chromium',
      ]
    : [
        '/usr/bin/google-chrome',
        '/usr/bin/chromium',
        '/usr/bin/chromium-browser',
        '/usr/bin/microsoft-edge',
      ];
  const found = candidates.find((p) => fs.existsSync(p));
  if (!found) {
    throw new Error('未找到 Chrome / Edge / Chromium，请安装浏览器或通过 CHROME_BIN 指定路径');
  }
  return found;
}

function renderSvgToPng(browser, svgText, size, tmpDir, tag, opaqueBg = null) {
  const htmlPath = path.join(tmpDir, `${tag}.html`);
  const pngPath = path.join(tmpDir, `${tag}.png`);
  const profileDir = path.join(tmpDir, `prof-${tag}`);
  const scaledSvg = svgText.replace(
    /width="1024"\s+height="1024"/,
    `width="${size}" height="${size}"`,
  );
  const bgCss = opaqueBg ? opaqueBg : 'transparent';
  fs.writeFileSync(
    htmlPath,
    `<!doctype html><html><body style="margin:0;padding:0;background:${bgCss};overflow:hidden;line-height:0">${scaledSvg}</body></html>`,
  );

  const args = [
    '--headless=new',
    '--no-sandbox',
    '--disable-gpu',
    '--disable-dev-shm-usage',
    '--hide-scrollbars',
    '--force-device-scale-factor=1',
    `--user-data-dir=${profileDir}`,
    `--window-size=${size},${size}`,
    `--screenshot=${pngPath}`,
  ];
  if (!opaqueBg) {
    args.push('--default-background-color=00000000');
  }
  args.push('file:///' + htmlPath.replace(/\\/g, '/'));

  return new Promise((resolve, reject) => {
    execFile(browser, args, { timeout: 30000 }, (err, _stdout, stderr) => {
      if (err) {
        reject(new Error(`渲染 ${tag} (${size}px) 失败: ${err.message}\n${stderr}`));
        return;
      }
      resolve(fs.readFileSync(pngPath));
    });
  });
}

// ────────────────────────── 3. PNG 24-bit RGB 剥离与 ICO 打包 ──────────────────────────

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function makePngChunk(type, data) {
  const typeBuf = Buffer.from(type, 'ascii');
  const lenBuf = Buffer.alloc(4);
  lenBuf.writeUInt32BE(data.length, 0);
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBuf, data])), 0);
  return Buffer.concat([lenBuf, typeBuf, data, crcBuf]);
}

function paethPredictor(a, b, c) {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

/**
 * 将标准 8-bit RGBA PNG 剥离透明通道，转为 Apple App Store 要求的真 24-bit RGB PNG。
 */
function stripPngAlpha(pngBuf, bgRgb = [0x14, 0x12, 0x10]) {
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  if (!pngBuf.subarray(0, 8).equals(sig)) {
    throw new Error('无效 PNG 文件头');
  }
  let width = 0, height = 0, bitDepth = 0, colorType = 0;
  const idatParts = [];
  let offset = 8;
  while (offset < pngBuf.length) {
    const len = pngBuf.readUInt32BE(offset);
    const type = pngBuf.subarray(offset + 4, offset + 8).toString('ascii');
    const data = pngBuf.subarray(offset + 8, offset + 8 + len);
    if (type === 'IHDR') {
      width = data.readUInt32BE(0);
      height = data.readUInt32BE(4);
      bitDepth = data[8];
      colorType = data[9];
    } else if (type === 'IDAT') {
      idatParts.push(data);
    } else if (type === 'IEND') {
      break;
    }
    offset += 12 + len;
  }
  if (colorType === 2 && bitDepth === 8) return pngBuf;
  if (colorType !== 6 || bitDepth !== 8) {
    throw new Error(`不支持的 PNG 格式: colorType=${colorType}, bitDepth=${bitDepth}`);
  }

  const raw = zlib.inflateSync(Buffer.concat(idatParts));
  const bpp = 4;
  const strideIn = width * bpp;
  const prevRow = Buffer.alloc(strideIn);
  const curRow = Buffer.alloc(strideIn);

  const strideOut = width * 3;
  const outRaw = Buffer.alloc(height * (1 + strideOut));

  for (let y = 0; y < height; y++) {
    const rowStart = y * (1 + strideIn);
    const filter = raw[rowStart];
    for (let i = 0; i < strideIn; i++) {
      const x = raw[rowStart + 1 + i];
      const a = i >= bpp ? curRow[i - bpp] : 0;
      const b = prevRow[i];
      const c = i >= bpp ? prevRow[i - bpp] : 0;
      let val = x;
      if (filter === 1) val = (x + a) & 0xff;
      else if (filter === 2) val = (x + b) & 0xff;
      else if (filter === 3) val = (x + ((a + b) >> 1)) & 0xff;
      else if (filter === 4) val = (x + paethPredictor(a, b, c)) & 0xff;
      curRow[i] = val;
    }

    // 使用 Sub(1) 滤波写出 3 通道 RGB 扫描线，体积小且无损
    const outRowStart = y * (1 + strideOut);
    outRaw[outRowStart] = 1;
    let prevR = 0, prevG = 0, prevB = 0;
    for (let px = 0; px < width; px++) {
      const r = curRow[px * 4];
      const g = curRow[px * 4 + 1];
      const bl = curRow[px * 4 + 2];
      const al = curRow[px * 4 + 3];
      const outR = al === 255 ? r : Math.round((r * al + bgRgb[0] * (255 - al)) / 255);
      const outG = al === 255 ? g : Math.round((g * al + bgRgb[1] * (255 - al)) / 255);
      const outB = al === 255 ? bl : Math.round((bl * al + bgRgb[2] * (255 - al)) / 255);
      outRaw[outRowStart + 1 + px * 3] = (outR - prevR) & 0xff;
      outRaw[outRowStart + 1 + px * 3 + 1] = (outG - prevG) & 0xff;
      outRaw[outRowStart + 1 + px * 3 + 2] = (outB - prevB) & 0xff;
      prevR = outR;
      prevG = outG;
      prevB = outB;
    }
    curRow.copy(prevRow);
  }

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 2; // truecolor RGB (no alpha)
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const compressed = zlib.deflateSync(outRaw, { level: 9 });
  return Buffer.concat([
    sig,
    makePngChunk('IHDR', ihdr),
    makePngChunk('IDAT', compressed),
    makePngChunk('IEND', Buffer.alloc(0)),
  ]);
}

/** 封装标准多分辨率 PNG-in-ICO 文件 */
function buildIco(entries) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2); // type = ICO
  header.writeUInt16LE(entries.length, 4);

  const dirBufs = [];
  let dataOffset = 6 + entries.length * 16;
  for (const { size, png } of entries) {
    const entry = Buffer.alloc(16);
    entry[0] = size >= 256 ? 0 : size;
    entry[1] = size >= 256 ? 0 : size;
    entry[2] = 0;
    entry[3] = 0;
    entry.writeUInt16LE(1, 4); // planes
    entry.writeUInt16LE(32, 6); // 32bpp RGBA
    entry.writeUInt32LE(png.length, 8);
    entry.writeUInt32LE(dataOffset, 12);
    dirBufs.push(entry);
    dataOffset += png.length;
  }

  return Buffer.concat([header, ...dirBufs, ...entries.map((e) => e.png)]);
}

// ────────────────────────── 4. 全平台资产清单 ──────────────────────────

const TARGETS = [
  // 桌面主图（README / macOS .icns / Linux hicolor 512 / 宣传片共用）
  { path: 'docs/icon.png', variant: 'standard', size: 512 },

  // 移动端 PWA
  { path: 'mobile/public/icons/icon-512.png', variant: 'standard', size: 512 },
  { path: 'mobile/public/icons/icon-192.png', variant: 'standard', size: 192 },
  { path: 'mobile/public/icons/apple-touch-icon.png', variant: 'fullbleed', size: 180, rgbOnly: true },

  // Flutter Android — Legacy Launcher
  { path: 'mobile-app/android/app/src/main/res/mipmap-mdpi/ic_launcher.png', variant: 'standard', size: 48 },
  { path: 'mobile-app/android/app/src/main/res/mipmap-hdpi/ic_launcher.png', variant: 'standard', size: 72 },
  { path: 'mobile-app/android/app/src/main/res/mipmap-xhdpi/ic_launcher.png', variant: 'standard', size: 96 },
  { path: 'mobile-app/android/app/src/main/res/mipmap-xxhdpi/ic_launcher.png', variant: 'standard', size: 144 },
  { path: 'mobile-app/android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png', variant: 'standard', size: 192 },

  // Flutter Android — Adaptive Foreground (API 26+)
  { path: 'mobile-app/android/app/src/main/res/mipmap-mdpi/ic_launcher_foreground.png', variant: 'adaptive_fg', size: 108 },
  { path: 'mobile-app/android/app/src/main/res/mipmap-hdpi/ic_launcher_foreground.png', variant: 'adaptive_fg', size: 162 },
  { path: 'mobile-app/android/app/src/main/res/mipmap-xhdpi/ic_launcher_foreground.png', variant: 'adaptive_fg', size: 216 },
  { path: 'mobile-app/android/app/src/main/res/mipmap-xxhdpi/ic_launcher_foreground.png', variant: 'adaptive_fg', size: 324 },
  { path: 'mobile-app/android/app/src/main/res/mipmap-xxxhdpi/ic_launcher_foreground.png', variant: 'adaptive_fg', size: 432 },

  // Flutter Android — Launch Screen
  { path: 'mobile-app/android/app/src/main/res/drawable-mdpi/launch_image.png', variant: 'standard', size: 96 },
  { path: 'mobile-app/android/app/src/main/res/drawable-hdpi/launch_image.png', variant: 'standard', size: 144 },
  { path: 'mobile-app/android/app/src/main/res/drawable-xhdpi/launch_image.png', variant: 'standard', size: 192 },
  { path: 'mobile-app/android/app/src/main/res/drawable-xxhdpi/launch_image.png', variant: 'standard', size: 288 },
  { path: 'mobile-app/android/app/src/main/res/drawable-xxxhdpi/launch_image.png', variant: 'standard', size: 384 },

  // Flutter iOS — Launch Screen
  { path: 'mobile-app/ios/Runner/Assets.xcassets/LaunchImage.imageset/LaunchImage.png', variant: 'standard', size: 128 },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/LaunchImage.imageset/LaunchImage@2x.png', variant: 'standard', size: 256 },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/LaunchImage.imageset/LaunchImage@3x.png', variant: 'standard', size: 384 },

  // Flutter iOS — AppIcon（全部强制 24-bit RGB 无透明通道）
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-20x20@1x.png', variant: 'fullbleed', size: 20, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-20x20@2x.png', variant: 'fullbleed', size: 40, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-20x20@3x.png', variant: 'fullbleed', size: 60, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-29x29@1x.png', variant: 'fullbleed', size: 29, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-29x29@2x.png', variant: 'fullbleed', size: 58, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-29x29@3x.png', variant: 'fullbleed', size: 87, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-40x40@1x.png', variant: 'fullbleed', size: 40, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-40x40@2x.png', variant: 'fullbleed', size: 80, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-40x40@3x.png', variant: 'fullbleed', size: 120, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-60x60@2x.png', variant: 'fullbleed', size: 120, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-60x60@3x.png', variant: 'fullbleed', size: 180, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-76x76@1x.png', variant: 'fullbleed', size: 76, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-76x76@2x.png', variant: 'fullbleed', size: 152, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-83.5x83.5@2x.png', variant: 'fullbleed', size: 167, rgbOnly: true },
  { path: 'mobile-app/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-1024x1024@1x.png', variant: 'fullbleed', size: 1024, rgbOnly: true },
];

const ICO_FRAMES = [
  { size: 16, variant: 'compact' },
  { size: 24, variant: 'compact' },
  { size: 32, variant: 'compact' },
  { size: 48, variant: 'standard' },
  { size: 64, variant: 'standard' },
  { size: 256, variant: 'standard' },
];

// ────────────────────────── 5. 主流程 ──────────────────────────

async function runPool(items, limit, worker) {
  let idx = 0;
  const runners = Array.from({ length: Math.min(limit, items.length) }, async () => {
    while (idx < items.length) {
      const current = items[idx++];
      await worker(current);
    }
  });
  await Promise.all(runners);
}

async function main() {
  const browser = findBrowser();
  console.log(`Using browser: ${browser}`);

  const svgs = {
    standard: buildIconSvg('standard'),
    compact: buildIconSvg('compact'),
    fullbleed: buildIconSvg('fullbleed'),
    adaptive_fg: buildIconSvg('adaptive_fg'),
  };

  // 1. 写出矢量源文件 docs/icon.svg
  const svgOut = path.join(ROOT, 'docs', 'icon.svg');
  fs.writeFileSync(svgOut, svgs.standard + '\n', 'utf8');
  console.log(`wrote docs/icon.svg (${svgs.standard.length} chars)`);

  // 2. 收集去重后的全部渲染任务 (variant, size)
  const uniqueJobs = new Map();
  for (const t of TARGETS) {
    uniqueJobs.set(`${t.variant}:${t.size}`, { variant: t.variant, size: t.size });
  }
  for (const f of ICO_FRAMES) {
    uniqueJobs.set(`${f.variant}:${f.size}`, { variant: f.variant, size: f.size });
  }

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'mini-term-icons-'));
  const cache = new Map();

  try {
    const jobs = [...uniqueJobs.values()];
    console.log(`Rendering ${jobs.length} unique raster targets...`);
    await runPool(jobs, 4, async ({ variant, size }) => {
      const key = `${variant}:${size}`;
      const opaqueBg = variant === 'fullbleed' ? '#141210' : null;
      const png = await renderSvgToPng(
        browser,
        svgs[variant],
        size,
        tmpDir,
        `${variant}_${size}`,
        opaqueBg,
      );
      cache.set(key, png);
    });

    // 3. 写出全部目标 PNG
    const rgbCache = new Map();
    for (const t of TARGETS) {
      const key = `${t.variant}:${t.size}`;
      let buf = cache.get(key);
      if (t.rgbOnly) {
        if (!rgbCache.has(key)) {
          rgbCache.set(key, stripPngAlpha(buf));
        }
        buf = rgbCache.get(key);
      }
      const absPath = path.join(ROOT, t.path);
      fs.mkdirSync(path.dirname(absPath), { recursive: true });
      fs.writeFileSync(absPath, buf);
    }
    console.log(`wrote ${TARGETS.length} PNG icon assets`);

    // 4. 封装 Windows icon.ico
    const icoEntries = ICO_FRAMES.map(({ size, variant }) => ({
      size,
      png: cache.get(`${variant}:${size}`),
    }));
    const icoBuf = buildIco(icoEntries);
    const icoOut = path.join(ROOT, 'crates', 'mt-app', 'resources', 'icon.ico');
    fs.writeFileSync(icoOut, icoBuf);
    console.log(`wrote crates/mt-app/resources/icon.ico (${icoBuf.length} bytes, ${icoEntries.length} frames)`);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
