//! GUI 会话输入框图片准备、缩放压缩与内容去重管线（对标 T3 Code）：
//! - `imageCompression.ts`：单图 2000px 长边等比缩放、10 MiB 单图上限分级压缩、50 MiB 源图上限、
//!   EXIF 方向校正、截断/损坏图片解码校验、GIF 动图保真、BMP/TIFF/ICO 转 PNG、真实魔数后缀对齐；
//! - `composerAttachmentFiles.ts`：字节级内容指纹去重（防同一截图连贴重复落盘与占槽）；
//! - `preparingComposerImages.ts`：后台准备占位槽位与等待就绪发送（Held Send）状态结构。

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Rgb, RgbImage};
use mt_app_core::agent_session::{
    AGENT_PASTE_FILE_PREFIX, IMAGE_ATTACHMENT_MAX_EDGE, ImageContentFingerprint,
    JPEG_QUALITY_STEPS, MAX_COMPRESSIBLE_IMAGE_SOURCE_BYTES, MAX_IMAGE_ATTACHMENT_BYTES,
    MessageAttachment, compression_target_edges, fingerprint_image_bytes,
    fit_image_attachment_size, image_ext_for_mime, image_mime_from_bytes, image_mime_from_path,
    is_pasted_image_path,
};

use super::{AGENT_CONVERTED_IMAGE_PREFIX, keep_pasted_file, new_agent_paste_path};

/// 后台图片准备失败原因（与 t3code `ImageCompressionFailureReason` 一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImagePrepareError {
    /// 文件不存在、0 字节、截断损坏或无法解码为受支持的图像。
    Unreadable,
    /// 源图超过 50 MiB，或按全套尺寸/质量阶梯压缩后仍超过 10 MiB。
    TooLarge,
}

/// 后台图片准备完成的落盘产物。
#[derive(Clone, Debug)]
pub(super) struct PreparedImage {
    /// 最终附进 `MessageAttachment::LocalImage::path` 的绝对路径。
    pub path: PathBuf,
    /// 展示名（保留原文件名；若发生格式转换仍保留原始辨识名或默认 `image.png`）。
    pub name: String,
    /// 最终文件字节数（用于单条消息 80 MiB 总量校验）。
    pub byte_len: u64,
    /// 源字节内容指纹（压缩前）。
    pub source_fingerprint: ImageContentFingerprint,
    /// 最终落盘字节内容指纹（压缩后）。
    pub prepared_fingerprint: ImageContentFingerprint,
    /// 是否由本次准备过程新建/挪入保留目录（取消/去重/超限时负责删掉，不留孤儿文件）。
    pub owned_temp_copy: bool,
}

/// 附件栏中正在后台准备的占位槽位（对齐 t3code `PreparingComposerImage`）。
#[derive(Clone, Debug)]
pub(super) struct PreparingImageSlot {
    pub id: u64,
    pub name: String,
    /// 该槽位在粘贴/选图瞬间捕获的文本插入锚点 id（0 表示未捕获，完成时插在当前光标处）。
    pub anchor_id: u64,
    /// 预判疑似重复粘贴：仍占槽等待核对，但不在附件条闪一张占位卡。
    pub hidden_duplicate: bool,
}

/// 图片尚未准备完时用户触发发送/排队：挂起发送意图，待全部准备完成后自动兑现
/// （对齐 t3code `holdComposerSend`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeldComposerSend {
    pub steer: bool,
    pub draft_revision: u64,
}

/// 草稿内图片附件的字节级指纹索引（对标 t3code `composerImageDedupKey`：文件名 + 字节指纹）：
/// - 剪贴板粘贴图共享统一的粘贴槽名（`""`），连贴两次同一张截图命中去重，不重复落盘也不多起缩略图；
/// - 磁盘命名文件同时比对文件名（大小写无关）与字节指纹，同文件重复附加命中去重，
///   而不同文件名的两张图（如 `before.png` 与 `after.png`）即使碰巧像素一致也各自保留独立缩略图。
#[derive(Clone, Debug, Default)]
pub(super) struct ImageFingerprintIndex {
    /// `attachment_path -> (dedup_name, source_fp, prepared_fp)`
    by_path: HashMap<String, (String, ImageContentFingerprint, ImageContentFingerprint)>,
}

fn image_dedup_name(path: &str, name: &str, is_pasted: bool) -> String {
    if is_pasted || is_pasted_image_path(path) {
        String::new()
    } else {
        name.to_ascii_lowercase()
    }
}

impl ImageFingerprintIndex {
    pub fn record(
        &mut self,
        path: String,
        name: &str,
        is_pasted: bool,
        source_fp: ImageContentFingerprint,
        prepared_fp: ImageContentFingerprint,
    ) {
        let dedup_name = image_dedup_name(&path, name, is_pasted);
        self.by_path
            .insert(path, (dedup_name, source_fp, prepared_fp));
    }

    pub fn remove_path(&mut self, path: &str) {
        self.by_path.remove(path);
    }

    pub fn clear(&mut self) {
        self.by_path.clear();
    }

    /// 查找当前 `attachments` 中是否已有与 `(name, is_pasted, source_fp, prepared_fp)` 重复的图片，
    /// 命中则返回该已有图片的路径。对重启后从草稿恢复、尚未建索引的图片会懒读一次磁盘。
    pub fn find_duplicate_path(
        &mut self,
        attachments: &[MessageAttachment],
        name: &str,
        is_pasted: bool,
        source_fp: ImageContentFingerprint,
        prepared_fp: ImageContentFingerprint,
    ) -> Option<String> {
        let wanted_name = if is_pasted {
            String::new()
        } else {
            name.to_ascii_lowercase()
        };
        for att in attachments {
            let MessageAttachment::LocalImage {
                path,
                name: att_name,
            } = att
            else {
                continue;
            };
            let entry = if let Some(cached) = self.by_path.get(path) {
                Some(cached.clone())
            } else if let Ok(bytes) = std::fs::read(path) {
                let fp = fingerprint_image_bytes(&bytes);
                let dn = image_dedup_name(path, att_name, false);
                let val = (dn, fp, fp);
                self.by_path.insert(path.clone(), val.clone());
                Some(val)
            } else {
                None
            };
            if let Some((existing_name, existing_src, existing_prep)) = entry
                && existing_name == wanted_name
                && (existing_src == source_fp
                    || existing_prep == prepared_fp
                    || existing_src == prepared_fp
                    || existing_prep == source_fp)
            {
                return Some(path.clone());
            }
        }
        None
    }
}

/// 准备单张本地或剪贴板图片供 AI 驱动发送（应在后台线程池执行，不阻塞 GPUI 主线程）：
/// 1. 校验非空与 50 MiB 源图上限；
/// 2. 完整解码校验防截断坏图，应用 EXIF 方向；
/// 3. GIF 在 10 MiB 内保真原样留存（不破坏动图帧）；
/// 4. 长边超过 2000px 时等比缩放（`resize = true`）；
/// 5. BMP / TIFF / ICO 等非标准视觉格式转 PNG；
/// 6. 超过 10 MiB 时按 t3code 质量 `[92,85,78,68]` × 缩放 `[1.0,0.75,0.55]` 阶梯垫白底压成 JPEG；
/// 7. 保证最终文件扩展名与真实字节魔数一致，且剪贴板临时文件挪入持久化保留目录。
pub(super) fn prepare_image_for_agent(
    source: &Path,
    display_name: Option<&str>,
    is_pasted: bool,
    resize: bool,
) -> Result<PreparedImage, ImagePrepareError> {
    let meta = std::fs::metadata(source).map_err(|_| ImagePrepareError::Unreadable)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(ImagePrepareError::Unreadable);
    }
    if meta.len() > MAX_COMPRESSIBLE_IMAGE_SOURCE_BYTES {
        return Err(ImagePrepareError::TooLarge);
    }

    let raw_bytes = std::fs::read(source).map_err(|_| ImagePrepareError::Unreadable)?;
    if raw_bytes.is_empty() {
        return Err(ImagePrepareError::Unreadable);
    }
    if raw_bytes.len() as u64 > MAX_COMPRESSIBLE_IMAGE_SOURCE_BYTES {
        return Err(ImagePrepareError::TooLarge);
    }

    let source_fp = fingerprint_image_bytes(&raw_bytes);
    let sniffed_mime = image_mime_from_bytes(&raw_bytes);
    let name = resolve_display_name(source, display_name);

    let reader = ImageReader::new(Cursor::new(&raw_bytes))
        .with_guessed_format()
        .map_err(|_| ImagePrepareError::Unreadable)?;
    let detected_format = reader.format().ok_or(ImagePrepareError::Unreadable)?;

    // GIF 动图在单图 10 MiB 上限内保真保留原始字节（仍做一次解码验坏图），避免重编码丢掉动画帧
    if detected_format == ImageFormat::Gif && raw_bytes.len() as u64 <= MAX_IMAGE_ATTACHMENT_BYTES {
        let decoder = reader
            .into_decoder()
            .map_err(|_| ImagePrepareError::Unreadable)?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 {
            return Err(ImagePrepareError::Unreadable);
        }
        // 确认帧数据可完整解码，防截断 GIF
        let _ = DynamicImage::from_decoder(decoder).map_err(|_| ImagePrepareError::Unreadable)?;
        return finalize_passthrough(source, &raw_bytes, "gif", name, is_pasted, source_fp);
    }

    // 完整解码以校验截断/损坏，并读取 EXIF 方向（手机竖拍照片不横过来）
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| ImagePrepareError::Unreadable)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|_| ImagePrepareError::Unreadable)?;
    let had_orientation = orientation != Orientation::NoTransforms;
    if had_orientation {
        img.apply_orientation(orientation);
    }
    let (orig_w, orig_h) = (img.width(), img.height());
    if orig_w == 0 || orig_h == 0 {
        return Err(ImagePrepareError::Unreadable);
    }

    let fitted = if resize {
        fit_image_attachment_size(orig_w, orig_h, IMAGE_ATTACHMENT_MAX_EDGE)
    } else {
        None
    };
    let exceeds_limit = raw_bytes.len() as u64 > MAX_IMAGE_ATTACHMENT_BYTES;

    // 1. 无需缩放、无 EXIF 旋转、未超 10 MiB 且已是四大标准视觉格式 → 原样直通（零质量损失）
    if let Some(mime) = sniffed_mime
        && !had_orientation
        && fitted.is_none()
        && !exceeds_limit
    {
        let canon_ext = image_ext_for_mime(mime).unwrap_or("png");
        return finalize_passthrough(source, &raw_bytes, canon_ext, name, is_pasted, source_fp);
    }

    // 2. 需要缩放、EXIF 方向归正，或 BMP/TIFF/ICO 转标准格式：
    //    先尝试保留原格式属性（JPEG 用 Q92，其余先试无损 PNG），满足 10 MiB 即止
    let base_img = if let Some((tw, th)) = fitted {
        img.resize_exact(tw, th, FilterType::Triangle)
    } else {
        img.clone()
    };

    if matches!(detected_format, ImageFormat::Jpeg) {
        if let Ok(encoded) = encode_jpeg_on_white(&base_img, JPEG_QUALITY_STEPS[0])
            && encoded.len() as u64 <= MAX_IMAGE_ATTACHMENT_BYTES
        {
            return write_prepared_bytes(source, &encoded, "jpg", name, is_pasted, source_fp);
        }
    } else if let Ok(encoded) = encode_png(&base_img)
        && encoded.len() as u64 <= MAX_IMAGE_ATTACHMENT_BYTES
    {
        return write_prepared_bytes(source, &encoded, "png", name, is_pasted, source_fp);
    }

    // 3. 仍超 10 MiB：进入分级压缩循环（尺寸阶梯 × JPEG 质量 [92, 85, 78, 68]，透明通道垫白底）
    for target_edge in compression_target_edges(orig_w, orig_h, resize) {
        let candidate = match fit_image_attachment_size(orig_w, orig_h, target_edge) {
            Some((tw, th)) => img.resize_exact(tw, th, FilterType::Triangle),
            None => img.clone(),
        };
        for quality in JPEG_QUALITY_STEPS {
            if let Ok(encoded) = encode_jpeg_on_white(&candidate, quality)
                && encoded.len() as u64 <= MAX_IMAGE_ATTACHMENT_BYTES
            {
                return write_prepared_bytes(source, &encoded, "jpg", name, is_pasted, source_fp);
            }
        }
    }

    Err(ImagePrepareError::TooLarge)
}

fn resolve_display_name(source: &Path, display_name: Option<&str>) -> String {
    if let Some(n) = display_name
        && !n.is_empty()
    {
        return n.to_string();
    }
    source
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("image.png")
        .to_string()
}

/// 原始字节满足所有约束时直通：
/// - 剪贴板临时图挪进持久化保留目录（`mt-paste-*.{canon_ext}`）；
/// - 磁盘原文件若后缀与真实格式一致则零拷贝复用原路径，若不一致（如伪 `.png` 实为 JPEG）则写一份
///   正确后缀的副本到保留目录（`mt-image-*.{canon_ext}`），确保 Codex 等按路径发图的驱动也不踩雷。
fn finalize_passthrough(
    source: &Path,
    raw_bytes: &[u8],
    canon_ext: &str,
    name: String,
    is_pasted: bool,
    source_fp: ImageContentFingerprint,
) -> Result<PreparedImage, ImagePrepareError> {
    let byte_len = raw_bytes.len() as u64;
    if is_pasted {
        let same_ext = source
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(canon_ext));
        if same_ext {
            let kept = keep_pasted_file(source);
            let final_name = kept
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&name)
                .to_string();
            return Ok(PreparedImage {
                path: kept,
                name: final_name,
                byte_len,
                source_fingerprint: source_fp,
                prepared_fingerprint: source_fp,
                owned_temp_copy: true,
            });
        }
        return write_prepared_bytes(source, raw_bytes, canon_ext, name, true, source_fp);
    }

    // 磁盘原文件：校验后缀是否与真实魔数匹配
    let ext_matches = image_mime_from_path(source)
        .and_then(image_ext_for_mime)
        .is_some_and(|ext| ext == canon_ext);
    if ext_matches {
        Ok(PreparedImage {
            path: source.to_path_buf(),
            name,
            byte_len,
            source_fingerprint: source_fp,
            prepared_fingerprint: source_fp,
            owned_temp_copy: false,
        })
    } else {
        write_prepared_bytes(source, raw_bytes, canon_ext, name, false, source_fp)
    }
}

/// 将新编码/规范化的图片字节写入数据目录 `agent-session-pastes/`，若是剪贴板临时源文件则清理旧临时文件。
fn write_prepared_bytes(
    source: &Path,
    bytes: &[u8],
    ext: &str,
    name: String,
    is_pasted: bool,
    source_fp: ImageContentFingerprint,
) -> Result<PreparedImage, ImagePrepareError> {
    let prefix = if is_pasted {
        AGENT_PASTE_FILE_PREFIX
    } else {
        AGENT_CONVERTED_IMAGE_PREFIX
    };
    let dest = new_agent_paste_path(prefix, ext).map_err(|_| ImagePrepareError::Unreadable)?;
    std::fs::write(&dest, bytes).map_err(|_| ImagePrepareError::Unreadable)?;
    if is_pasted && dest != source {
        let _ = std::fs::remove_file(source);
    }
    let final_name = if is_pasted {
        dest.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&name)
            .to_string()
    } else {
        name
    };
    let prepared_fp = fingerprint_image_bytes(bytes);
    Ok(PreparedImage {
        path: dest,
        name: final_name,
        byte_len: bytes.len() as u64,
        source_fingerprint: source_fp,
        prepared_fingerprint: prepared_fp,
        owned_temp_copy: true,
    })
}

fn encode_png(img: &DynamicImage) -> Result<Vec<u8>, image::ImageError> {
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)?;
    Ok(out)
}

/// 将图片合成在白底上再编码为指定质量的 JPEG（JPEG 不支持透明通道，透明像素垫白底而非变黑）。
fn encode_jpeg_on_white(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, image::ImageError> {
    let rgb = composite_on_white(img);
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
    enc.encode_image(&rgb)?;
    Ok(out)
}

fn composite_on_white(img: &DynamicImage) -> RgbImage {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut out = RgbImage::new(w, h);
    for (x, y, px) in rgba.enumerate_pixels() {
        let [r, g, b, a] = px.0;
        if a == 255 {
            out.put_pixel(x, y, Rgb([r, g, b]));
        } else if a == 0 {
            out.put_pixel(x, y, Rgb([255, 255, 255]));
        } else {
            let alpha = a as u16;
            let inv = 255 - alpha;
            let blend = |c: u8| ((c as u16 * alpha + 255 * inv + 127) / 255) as u8;
            out.put_pixel(x, y, Rgb([blend(r), blend(g), blend(b)]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-image-intake-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn downscales_oversized_png_to_2000px_long_edge() {
        let dir = temp_dir("downscale");
        let src = dir.join("4k-shot.png");
        let big = image::RgbaImage::from_pixel(2400, 12, image::Rgba([30, 120, 220, 255]));
        big.save_with_format(&src, ImageFormat::Png).unwrap();

        let prepared = prepare_image_for_agent(&src, None, false, true).expect("应成功缩放");
        assert!(prepared.owned_temp_copy, "缩放副本不应覆盖用户原文件");
        assert_ne!(prepared.path, src);
        let decoded = image::open(&prepared.path).expect("产物应可解码");
        assert_eq!((decoded.width(), decoded.height()), (2000, 10));

        let _ = std::fs::remove_file(&prepared.path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_empty_and_corrupted_images() {
        let dir = temp_dir("corrupt");
        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(
            prepare_image_for_agent(&empty, None, false, true).unwrap_err(),
            ImagePrepareError::Unreadable
        );

        let fake = dir.join("fake.png");
        std::fs::write(&fake, b"this is not a valid png file").unwrap();
        assert_eq!(
            prepare_image_for_agent(&fake, None, false, true).unwrap_err(),
            ImagePrepareError::Unreadable
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fixes_mismatched_extension_to_real_magic_mime() {
        let dir = temp_dir("mismatch");
        // 真实是 JPEG 字节，但文件后缀误标为 .png
        let src = dir.join("actually-jpeg.png");
        let rgb = RgbImage::from_pixel(16, 16, Rgb([200, 80, 40]));
        rgb.save_with_format(&src, ImageFormat::Jpeg).unwrap();

        let prepared = prepare_image_for_agent(&src, None, false, true).expect("应修正后缀");
        assert!(prepared.owned_temp_copy);
        assert_eq!(
            prepared.path.extension().and_then(|e| e.to_str()),
            Some("jpg"),
            "真实 JPEG 不应保留错误的 .png 后缀"
        );
        let bytes = std::fs::read(&prepared.path).unwrap();
        assert_eq!(image_mime_from_bytes(&bytes), Some("image/jpeg"));

        let _ = std::fs::remove_file(&prepared.path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn converts_bmp_and_passes_small_png_through_without_copying() {
        let dir = temp_dir("passthrough");
        let small = dir.join("small.png");
        image::RgbaImage::from_pixel(32, 32, image::Rgba([10, 200, 100, 255]))
            .save_with_format(&small, ImageFormat::Png)
            .unwrap();
        let prep_small = prepare_image_for_agent(&small, None, false, true).expect("小 PNG 应直通");
        assert_eq!(prep_small.path, small);
        assert!(!prep_small.owned_temp_copy);

        let bmp = dir.join("shot.bmp");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
            .save_with_format(&bmp, ImageFormat::Bmp)
            .unwrap();
        let prep_bmp = prepare_image_for_agent(&bmp, None, false, true).expect("BMP 应转 PNG");
        assert!(prep_bmp.owned_temp_copy);
        assert_eq!(
            prep_bmp.path.extension().and_then(|e| e.to_str()),
            Some("png")
        );

        let _ = std::fs::remove_file(&prep_bmp.path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fingerprint_index_dedupes_identical_pasted_images() {
        let dir = temp_dir("dedup");
        let a = dir.join("a.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([9, 9, 9, 255]))
            .save_with_format(&a, ImageFormat::Png)
            .unwrap();
        let bytes = std::fs::read(&a).unwrap();
        let fp = fingerprint_image_bytes(&bytes);
        let atts = vec![MessageAttachment::LocalImage {
            path: a.to_string_lossy().into_owned(),
            name: "a.png".into(),
        }];

        let mut idx = ImageFingerprintIndex::default();
        // 同名同字节：去重命中
        assert_eq!(
            idx.find_duplicate_path(&atts, "a.png", false, fp, fp),
            Some(a.to_string_lossy().into_owned())
        );
        // 不同文件名（如 b.png）即便像素相同也不合并
        assert_eq!(idx.find_duplicate_path(&atts, "b.png", false, fp, fp), None);

        // 剪贴板粘贴图按内容去重（即使落地文件名带不同时间戳）
        let pasted_path = dir.join("mt-paste-1.png");
        std::fs::copy(&a, &pasted_path).unwrap();
        let pasted_atts = vec![MessageAttachment::LocalImage {
            path: pasted_path.to_string_lossy().into_owned(),
            name: "mt-paste-1.png".into(),
        }];
        assert_eq!(
            idx.find_duplicate_path(&pasted_atts, "mt-paste-2.png", true, fp, fp),
            Some(pasted_path.to_string_lossy().into_owned())
        );

        let other = fingerprint_image_bytes(b"different");
        assert_eq!(
            idx.find_duplicate_path(&pasted_atts, "mt-paste-3.png", true, other, other),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
