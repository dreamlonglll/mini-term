#!/usr/bin/env node
/**
 * Mini-Term 全平台应用图标一键生成脚本（零 npm 依赖）。
 *
 * 唯一设计源：方案 C「断笔留白 · Open Corner Brackets」（简约线条风，同步写出 docs/icon.svg）。
 * 通过本机 Chromium / Edge headless（Skia 矢量引擎）按目标物理尺寸直接光栅化，
 * 并用 Node 标准库完成像素非空校验、iOS 24-bit RGB 剥离与 Windows 多帧 PNG-in-ICO 封装。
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

// 品牌色板（哑光炭黑 + 暖白等宽线条 + 琥珀提示符 + 翡翠状态点）
const BG_HEX = '#121215';
const BG_RGB = [0x12, 0x12, 0x15];
const STROKE_WHITE = '#F2F1EC';
const ACCENT_AMBER = '#F08C4B';
const ACCENT_EMERALD = '#34D399';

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

/**
 * 构建方案 C「断笔留白 · Open Corner Brackets」的 4 种平台变体 SVG：
 * - standard    : 哑光超椭圆外壳 + 轻盈柔影（docs/icon.svg / docs/icon.png / macOS / Linux / PWA / LaunchImage / ICO>=48）
 * - compact     : 满幅超椭圆无阴影、线条光学加粗（Windows ICO 16/24/32px 任务栏与资源管理器特化）
 * - fullbleed   : 无圆角满幅哑光底（iOS AppIcon 24-bit RGB / apple-touch-icon）
 * - adaptive_fg : 透明底 + 严守 Android 66dp 安全圆的纯线前景层（配 #121215 背景色）
 */
function buildIconSvg(variant) {
  if (variant === 'standard') {
    const sqOuter = squirclePath(512, 512, 440);
    const sqBorder = squirclePath(512, 512, 438);
    return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <filter id="softShadow" x="-12%" y="-10%" width="124%" height="128%">
      <feDropShadow dx="0" dy="14" stdDeviation="16" flood-color="#000000" flood-opacity="0.22"/>
    </filter>
  </defs>
  <g filter="url(#softShadow)">
    <path d="${sqOuter}" fill="${BG_HEX}"/>
  </g>
  <path d="${sqBorder}" fill="none" stroke="#FFFFFF" stroke-opacity="0.13" stroke-width="4"/>
  <path d="M 480 236 H 286 A 92 92 0 0 0 194 328 V 696 A 92 92 0 0 0 286 788 H 480" fill="none" stroke="${STROKE_WHITE}" stroke-width="28" stroke-linecap="round"/>
  <path d="M 564 236 H 686" fill="none" stroke="${STROKE_WHITE}" stroke-width="28" stroke-linecap="round"/>
  <path d="M 830 374 V 696 A 92 92 0 0 1 738 788 H 564" fill="none" stroke="${STROKE_WHITE}" stroke-width="28" stroke-linecap="round"/>
  <circle cx="792" cy="274" r="30" fill="${ACCENT_EMERALD}"/>
  <path d="M 314 406 L 434 512 L 314 618" fill="none" stroke="${ACCENT_AMBER}" stroke-width="36" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="608" y1="618" x2="722" y2="618" stroke="${STROKE_WHITE}" stroke-width="34" stroke-linecap="round"/>
</svg>`;
  }

  if (variant === 'compact') {
    // 专为 16 / 24 / 32px Windows 任务栏与文件管理器特化：撑满画布无投影、线条光学加粗保清晰度
    const sqOuter = squirclePath(512, 512, 492);
    const sqBorder = squirclePath(512, 512, 484);
    return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <path d="${sqOuter}" fill="${BG_HEX}"/>
  <path d="${sqBorder}" fill="none" stroke="#FFFFFF" stroke-opacity="0.22" stroke-width="14"/>
  <path d="M 476 176 H 242 A 104 104 0 0 0 138 280 V 744 A 104 104 0 0 0 242 848 H 476" fill="none" stroke="${STROKE_WHITE}" stroke-width="58" stroke-linecap="round"/>
  <path d="M 580 176 H 696" fill="none" stroke="${STROKE_WHITE}" stroke-width="58" stroke-linecap="round"/>
  <path d="M 886 364 V 744 A 104 104 0 0 1 782 848 H 580" fill="none" stroke="${STROKE_WHITE}" stroke-width="58" stroke-linecap="round"/>
  <circle cx="834" cy="228" r="54" fill="${ACCENT_EMERALD}"/>
  <path d="M 284 374 L 438 512 L 284 650" fill="none" stroke="${ACCENT_AMBER}" stroke-width="76" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="604" y1="648" x2="754" y2="648" stroke="${STROKE_WHITE}" stroke-width="68" stroke-linecap="round"/>
</svg>`;
  }

  if (variant === 'fullbleed') {
    // 专为 iOS AppIcon（纯 24-bit RGB，系统自动裁超椭圆）与 apple-touch-icon 设计：全幅哑光炭黑底，无四角黑边
    return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <rect width="1024" height="1024" fill="${BG_HEX}"/>
  <path d="M 478 206 H 262 A 98 98 0 0 0 164 304 V 720 A 98 98 0 0 0 262 818 H 478" fill="none" stroke="${STROKE_WHITE}" stroke-width="32" stroke-linecap="round"/>
  <path d="M 566 206 H 700" fill="none" stroke="${STROKE_WHITE}" stroke-width="32" stroke-linecap="round"/>
  <path d="M 860 356 V 720 A 98 98 0 0 1 762 818 H 566" fill="none" stroke="${STROKE_WHITE}" stroke-width="32" stroke-linecap="round"/>
  <circle cx="818" cy="248" r="34" fill="${ACCENT_EMERALD}"/>
  <path d="M 294 396 L 426 512 L 294 628" fill="none" stroke="${ACCENT_AMBER}" stroke-width="40" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="614" y1="628" x2="740" y2="628" stroke="${STROKE_WHITE}" stroke-width="38" stroke-linecap="round"/>
</svg>`;
  }

  if (variant === 'adaptive_fg') {
    // 专为 Android Adaptive Icon 前景层设计（108dp 画布，内容严守 66dp 安全圆 r<=312，配 #121215 背景无缝融合）
    return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <path d="M 488 302 H 346 A 68 68 0 0 0 278 370 V 654 A 68 68 0 0 0 346 722 H 488" fill="none" stroke="${STROKE_WHITE}" stroke-width="22" stroke-linecap="round"/>
  <path d="M 552 302 H 640" fill="none" stroke="${STROKE_WHITE}" stroke-width="22" stroke-linecap="round"/>
  <path d="M 746 404 V 654 A 68 68 0 0 1 678 722 H 552" fill="none" stroke="${STROKE_WHITE}" stroke-width="22" stroke-linecap="round"/>
  <circle cx="718" cy="330" r="23" fill="${ACCENT_EMERALD}"/>
  <path d="M 366 432 L 456 512 L 366 592" fill="none" stroke="${ACCENT_AMBER}" stroke-width="28" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="588" y1="592" x2="672" y2="592" stroke="${STROKE_WHITE}" stroke-width="26" stroke-linecap="round"/>
</svg>`;
  }

  throw new Error(`Unknown icon variant: ${variant}`);
}

// ────────────────────────── 2. PNG 解码 / 校验 / 24-bit RGB 剥离 / ICO 打包 ──────────────────────────

const PNG_SIG = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);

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

/** 解码 8-bit RGB / RGBA PNG，返回 { width, height, colorType, pixels }（pixels 长度 = w*h*bpp） */
function decodePng(pngBuf) {
  if (pngBuf.length < 24 || !pngBuf.subarray(0, 8).equals(PNG_SIG)) {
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
  if (bitDepth !== 8 || (colorType !== 6 && colorType !== 2)) {
    throw new Error(`不支持的 PNG 格式: colorType=${colorType}, bitDepth=${bitDepth}`);
  }
  const bpp = colorType === 6 ? 4 : 3;
  const raw = zlib.inflateSync(Buffer.concat(idatParts));
  const stride = width * bpp;
  const pixels = Buffer.alloc(height * stride);
  const prevRow = Buffer.alloc(stride);

  for (let y = 0; y < height; y++) {
    const rowStart = y * (1 + stride);
    const filter = raw[rowStart];
    const outOff = y * stride;
    for (let i = 0; i < stride; i++) {
      const x = raw[rowStart + 1 + i];
      const a = i >= bpp ? pixels[outOff + i - bpp] : 0;
      const b = prevRow[i];
      const c = i >= bpp ? prevRow[i - bpp] : 0;
      let val = x;
      if (filter === 1) val = (x + a) & 0xff;
      else if (filter === 2) val = (x + b) & 0xff;
      else if (filter === 3) val = (x + ((a + b) >> 1)) & 0xff;
      else if (filter === 4) val = (x + paethPredictor(a, b, c)) & 0xff;
      pixels[outOff + i] = val;
    }
    pixels.copy(prevRow, 0, outOff, outOff + stride);
  }
  return { width, height, colorType, bpp, pixels };
}

/** 校验渲染出的 PNG 尺寸正确且绝非空白透明/纯背景错帧 */
function assertNonBlankRender(pngBuf, expectedSize, variant) {
  const { width, height, bpp, pixels } = decodePng(pngBuf);
  if (width !== expectedSize || height !== expectedSize) {
    throw new Error(`尺寸不符: 期望 ${expectedSize}x${expectedSize}，实得 ${width}x${height}`);
  }
  const total = width * height;
  let inkCount = 0;
  let opaqueCount = 0;
  for (let i = 0; i < total; i++) {
    const off = i * bpp;
    const r = pixels[off], g = pixels[off + 1], b = pixels[off + 2];
    const a = bpp === 4 ? pixels[off + 3] : 255;
    if (a > 32) opaqueCount++;
    const diffBg = Math.abs(r - BG_RGB[0]) + Math.abs(g - BG_RGB[1]) + Math.abs(b - BG_RGB[2]);
    if (a > 32 && diffBg > 40) inkCount++;
  }
  const inkRatio = inkCount / total;
  const opaqueRatio = opaqueCount / total;
  // adaptive_fg 只有安全区内的细线（占比约 2%~6%），其余变体线条占比更高
  const minInk = variant === 'adaptive_fg' ? 0.012 : 0.03;
  const minOpaque = variant === 'adaptive_fg' ? 0.012 : 0.60;
  if (inkRatio < minInk || opaqueRatio < minOpaque) {
    throw new Error(
      `疑似空白/未完成渲染 (${variant}@${expectedSize}): ink=${(inkRatio * 100).toFixed(2)}%, opaque=${(opaqueRatio * 100).toFixed(2)}%`,
    );
  }
}

/** 将标准 8-bit RGBA 像素缓冲编码为无损 PNG（支持 4 通道 RGBA 或 3 通道 RGB） */
function encodePng(width, height, pixels, colorType) {
  const bpp = colorType === 6 ? 4 : 3;
  const stride = width * bpp;
  const outRaw = Buffer.alloc(height * (1 + stride));

  for (let y = 0; y < height; y++) {
    const outRowStart = y * (1 + stride);
    outRaw[outRowStart] = 1; // Sub 滤波
    const rowOff = y * stride;
    for (let i = 0; i < stride; i++) {
      const cur = pixels[rowOff + i];
      const left = i >= bpp ? pixels[rowOff + i - bpp] : 0;
      outRaw[outRowStart + 1 + i] = (cur - left) & 0xff;
    }
  }

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = colorType;
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const compressed = zlib.deflateSync(outRaw, { level: 9 });
  return Buffer.concat([
    PNG_SIG,
    makePngChunk('IHDR', ihdr),
    makePngChunk('IDAT', compressed),
    makePngChunk('IEND', Buffer.alloc(0)),
  ]);
}

/** 从更大窗口截图中无损裁出左上角 (0, 0, targetW, targetH) 区域 */
function cropPngTopLeft(pngBuf, targetW, targetH) {
  const { width, height, colorType, bpp, pixels } = decodePng(pngBuf);
  if (width === targetW && height === targetH) return pngBuf;
  if (width < targetW || height < targetH) {
    throw new Error(`截图尺寸 ${width}x${height} 小于目标 ${targetW}x${targetH}`);
  }
  const srcStride = width * bpp;
  const dstStride = targetW * bpp;
  const cropped = Buffer.alloc(targetH * dstStride);
  for (let y = 0; y < targetH; y++) {
    pixels.copy(cropped, y * dstStride, y * srcStride, y * srcStride + dstStride);
  }
  return encodePng(targetW, targetH, cropped, colorType);
}

/** 将标准 8-bit RGBA PNG 剥离透明通道，转为 Apple App Store 要求的真 24-bit RGB PNG */
function stripPngAlpha(pngBuf, bgRgb = BG_RGB) {
  const { width, height, colorType, pixels } = decodePng(pngBuf);
  if (colorType === 2) return pngBuf;

  const rgb = Buffer.alloc(width * height * 3);
  for (let i = 0; i < width * height; i++) {
    const r = pixels[i * 4];
    const g = pixels[i * 4 + 1];
    const bl = pixels[i * 4 + 2];
    const al = pixels[i * 4 + 3];
    rgb[i * 3] = al === 255 ? r : Math.round((r * al + bgRgb[0] * (255 - al)) / 255);
    rgb[i * 3 + 1] = al === 255 ? g : Math.round((g * al + bgRgb[1] * (255 - al)) / 255);
    rgb[i * 3 + 2] = al === 255 ? bl : Math.round((bl * al + bgRgb[2] * (255 - al)) / 255);
  }
  return encodePng(width, height, rgb, 2);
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

// ────────────────────────── 3. 浏览器定位与可靠渲染 ──────────────────────────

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

function renderOnce(browser, htmlPath, pngPath, profileDir, size, opaqueBg) {
  // Windows 上 Chrome headless 对 ~90-120px 等小窗口尺寸存在空白帧缺陷，
  // 统一给足 >= 512px 安全视口，把 SVG 精确放在 (0,0) 按目标物理像素渲染后再无损裁切。
  const winSize = Math.max(size, 512);
  const args = [
    '--headless=new',
    '--no-sandbox',
    '--disable-gpu',
    '--disable-dev-shm-usage',
    '--hide-scrollbars',
    '--force-device-scale-factor=1',
    '--virtual-time-budget=1500',
    `--user-data-dir=${profileDir}`,
    `--window-size=${winSize},${winSize}`,
    `--screenshot=${pngPath}`,
  ];
  if (!opaqueBg) {
    args.push('--default-background-color=00000000');
  }
  args.push('file:///' + htmlPath.replace(/\\/g, '/'));

  return new Promise((resolve, reject) => {
    execFile(browser, args, { timeout: 30000 }, (err, _stdout, stderr) => {
      if (err) {
        reject(new Error(`Chrome 退出失败: ${err.message}\n${stderr}`));
        return;
      }
      const rawBuf = fs.readFileSync(pngPath);
      resolve(cropPngTopLeft(rawBuf, size, size));
    });
  });
}

async function renderSvgToPng(browser, svgText, variant, size, tmpDir, opaqueBg = null) {
  const tag = `${variant}_${size}`;
  const htmlPath = path.join(tmpDir, `${tag}.html`);
  const scaledSvg = svgText.replace(
    /width="1024"\s+height="1024"/,
    `width="${size}" height="${size}"`,
  );
  const bgCss = opaqueBg ? opaqueBg : 'transparent';
  fs.writeFileSync(
    htmlPath,
    `<!doctype html><html><body style="margin:0;padding:0;background:${bgCss};overflow:hidden;line-height:0">${scaledSvg}</body></html>`,
  );

  let lastErr = null;
  for (let attempt = 1; attempt <= 3; attempt++) {
    const pngPath = path.join(tmpDir, `${tag}_try${attempt}.png`);
    const profileDir = path.join(tmpDir, `prof-${tag}-${attempt}`);
    try {
      const buf = await renderOnce(browser, htmlPath, pngPath, profileDir, size, opaqueBg);
      assertNonBlankRender(buf, size, variant);
      return buf;
    } catch (err) {
      lastErr = err;
    } finally {
      try {
        fs.rmSync(profileDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
      } catch {
        // Windows 上 Chrome 退出后短暂持有 profile 句柄，不影响渲染结果
      }
    }
  }
  throw new Error(`渲染 ${tag} (${size}px) 连续 3 次失败: ${lastErr?.message}`);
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
    console.log(`Rendering ${jobs.length} unique raster targets (with non-blank pixel verification)...`);
    // 保守并发 2 + virtual-time-budget + 非空像素断言与自动重试，避免 Windows Chrome 竞态出空白帧
    await runPool(jobs, 2, async ({ variant, size }) => {
      const key = `${variant}:${size}`;
      const opaqueBg = variant === 'fullbleed' ? BG_HEX : null;
      const png = await renderSvgToPng(
        browser,
        svgs[variant],
        variant,
        size,
        tmpDir,
        opaqueBg,
      );
      cache.set(key, png);
    });

    // 3. 写出全部目标 PNG 并复检
    const rgbCache = new Map();
    for (const t of TARGETS) {
      const key = `${t.variant}:${t.size}`;
      let buf = cache.get(key);
      if (t.rgbOnly) {
        if (!rgbCache.has(key)) {
          rgbCache.set(key, stripPngAlpha(buf, BG_RGB));
        }
        buf = rgbCache.get(key);
      }
      const absPath = path.join(ROOT, t.path);
      fs.mkdirSync(path.dirname(absPath), { recursive: true });
      fs.writeFileSync(absPath, buf);
    }
    console.log(`wrote and verified ${TARGETS.length} PNG icon assets`);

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
    try {
      fs.rmSync(tmpDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    } catch {
      // 忽略 Windows 临时目录延迟释放句柄
    }
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
