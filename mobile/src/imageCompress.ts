/**
 * 附件图片压缩(DOM 相关,不进 node 单测;判定与尺寸计算在 `relay/uploadPlan.ts`)。
 *
 * jpeg / png / webp 长边 > 2048 或体积 > 2 MB 时:`createImageBitmap(file)` 解码 →
 * `<canvas>` 等比缩到长边 2048 → `toBlob('image/jpeg', 0.85)`。GIF 与其它类型不动;
 * 解码失败(如 Chrome 里的 HEIC)、结果为空、或结果不比原文件小,一律传原文件。
 *
 * 构建目标的事实下限是 Safari 16:不用 `OffscreenCanvas` 的 2D 上下文,也不用
 * `createImageBitmap` 的 resize 选项(Safari 不支持),缩放交给 `drawImage`。
 */
import {
  COMPRESS_QUALITY,
  acceptCompressedResult,
  compressedFileName,
  fitLongEdge,
  isCompressibleMime,
  shouldCompress,
} from './relay/uploadPlan';

export interface PreparedFile {
  blob: Blob;
  name: string;
  mime: string;
}

function original(file: File): PreparedFile {
  return { blob: file, name: file.name, mime: file.type };
}

function canvasToJpeg(canvas: HTMLCanvasElement): Promise<Blob | null> {
  return new Promise((resolve) => {
    try {
      canvas.toBlob((blob) => resolve(blob), 'image/jpeg', COMPRESS_QUALITY);
    } catch {
      resolve(null);
    }
  });
}

/** 需要时把图片压成 JPEG;任何一步不顺利都退回原文件,从不抛错。 */
export async function prepareUploadFile(file: File): Promise<PreparedFile> {
  if (!isCompressibleMime(file.type) || typeof createImageBitmap !== 'function') {
    return original(file);
  }
  let bitmap: ImageBitmap | null = null;
  let canvas: HTMLCanvasElement | null = null;
  try {
    bitmap = await createImageBitmap(file);
    if (!shouldCompress(file.type, file.size, bitmap.width, bitmap.height)) {
      return original(file);
    }
    const target = fitLongEdge(bitmap.width, bitmap.height);
    canvas = document.createElement('canvas');
    canvas.width = target.width;
    canvas.height = target.height;
    const ctx = canvas.getContext('2d');
    if (!ctx) return original(file);
    // JPEG 没有透明通道:PNG / WebP 的透明区垫白,别变成一片黑
    ctx.fillStyle = '#fff';
    ctx.fillRect(0, 0, target.width, target.height);
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(bitmap, 0, 0, target.width, target.height);
    const blob = await canvasToJpeg(canvas);
    if (!blob || !acceptCompressedResult(file.size, blob.size)) return original(file);
    return { blob, name: compressedFileName(file.name), mime: 'image/jpeg' };
  } catch {
    return original(file);
  } finally {
    bitmap?.close();
    if (canvas) {
      // iOS Safari 的 canvas 显存不随元素回收立即释放,累积几张大图就会画不出来:手动归零
      canvas.width = 0;
      canvas.height = 0;
    }
  }
}
