//! 输入框里的「Image #N」行内 chip（R1#18 / R2#33，orca `NativeChatImageReferencePill.tsx` +
//! `composer/editor/native-chat-composer-image-references.ts`）。编号、删改、标记的纯逻辑在
//! `mt_app_core::agent_session::image_refs`，这里只把它接到 `TextareaState` 与缩略图行上：
//!
//! - 附一张图（剪贴板位图 / 粘贴或拖入的图片文件 / `+` 选的图片）就在光标处插一个 chip，两侧按需
//!   补空格；同一路径已在缩略图行里时不另起缩略图（附件按路径去重），只多插一个指向它的 chip；
//! - chip 画成「图标 + Image #N」，N 是它的图此刻在缩略图行里的位置；图不在行里了画成
//!   「ImageOff + Image removed」。chip 没有点击动作（点一下只是选中它，与 orca 一致）；
//! - 移除缩略图连带删掉它的每个 chip（及其后一个空格），其余 chip 改号；删 chip 不动缩略图；
//! - 缺图卡「重新附加」换了文件，chip 跟着改指；
//! - 消息退回输入框（回到此处 / 投递失败「编辑」/ 排队编辑退回）时把正文里的 `[Image #k]` 还原成 chip。
//!
//! 删图 / 改指要改写已有文字，而 gpui-base 没有「不进撤销栈的编辑」，只能 `set_value` 整体换掉：
//! 撤销栈随之清空，光标 / 选区方向 / 滚动位置按改写映射回去。效果上对齐 orca 的
//! `addToHistory: false`——删掉的图的 chip 不会被撤销带回来。

use std::path::PathBuf;

use gpui::{Context, EntityInputHandler as _, SharedString, Window};
use gpui_component::input::InlineToken;
use mt_app_core::agent_session::{
    ChipRewrite, DraftInlineToken, MessageAttachment, image_chip_spacing, image_chip_token_id,
    image_prompt_marker, image_row, image_row_number, prompt_markers_to_image_chips,
    remove_image_chips, retarget_image_chips,
};
use mt_ui::icons::Shape;

use super::icons::{ICON_IMAGE, ICON_IMAGE_OFF};
use super::{AgentSessionView, build_input_content_from_draft, draft_tokens_of};
use crate::i18n::{t, tr};

/// chip 的说明文字（无障碍名，随草稿存下）；界面上的字由 [`image_chip_face`] 按当前编号现算。
pub(super) fn image_chip_label(number: usize) -> String {
    tr!("agentSession", "imageChipLabel", number = number)
}

/// chip 此刻该画的图标与文字（orca `NativeChatImageReferencePill`）：它的图在缩略图行里就是
/// 「Image #行内位置」，不在了是「Image removed」。
pub(super) fn image_chip_face(path: &str, row: &[String]) -> (&'static [Shape], SharedString) {
    match image_row_number(row, path) {
        Some(number) => (ICON_IMAGE, image_chip_label(number).into()),
        None => (ICON_IMAGE_OFF, t("agentSession", "imageChipRemoved").into()),
    }
}

impl AgentSessionView {
    /// 附上一批图片（按顺序进缩略图行，同一路径不重复），并在光标处为每一张插一个 chip。
    pub(super) fn attach_images_with_chips(
        &mut self,
        images: Vec<(PathBuf, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if images.is_empty() {
            return;
        }
        let mut chips = Vec::with_capacity(images.len());
        for (path, name) in images {
            chips.push((path.to_string_lossy().into_owned(), name.clone()));
            self.push_image_attachment(path, name);
        }
        self.insert_image_chips(&chips, window, cx);
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// 在光标处插 chip、替换选中的文字（orca `insertImageReferences`）：两侧按需补空格，几个 chip
    /// 之间隔一个空格，光标停在插入内容之后。输入法正在组字时不插（组字区里放不进原子 token）。
    fn insert_image_chips(
        &mut self,
        chips: &[(String, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = image_row(&self.attachments);
        let tokens: Vec<InlineToken> = chips
            .iter()
            .filter_map(|(path, name)| {
                let number = image_row_number(&row, path)?;
                Some(
                    InlineToken::new(image_chip_token_id(path, name), image_prompt_marker(number))
                        .with_label(image_chip_label(number)),
                )
            })
            .collect();
        if tokens.is_empty() {
            return;
        }
        self.composer_input.update(cx, |inp, cx| {
            if inp.marked_text_range(window, cx).is_some() {
                return;
            }
            let value = inp.value();
            let selected = inp.selected_range();
            let spacing = image_chip_spacing(&value[..selected.start], &value[selected.end..]);
            if spacing.leading || !selected.is_empty() {
                inp.replace(if spacing.leading { " " } else { "" }, window, cx);
            }
            for (i, token) in tokens.into_iter().enumerate() {
                if i > 0 {
                    inp.insert(" ", window, cx);
                }
                let _ = inp.replace_with_token(token, window, cx);
            }
            if spacing.trailing {
                inp.insert(" ", window, cx);
            }
        });
    }

    /// 附件区的 ×：移除这个附件；是图片的话连带删掉它的每个 chip，其余 chip 改号
    /// （orca `removeImageWithReferences`）。
    pub(super) fn remove_attachment(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.attachments.len() {
            return;
        }
        let removed = self.attachments.remove(index);
        if let MessageAttachment::LocalImage { path, .. } = &removed {
            let row = image_row(&self.attachments);
            let content = self.composer_input.read(cx).content();
            if let Some(rewrite) = remove_image_chips(
                content.text(),
                &draft_tokens_of(&content),
                path,
                &row,
                image_chip_label,
            ) {
                self.apply_chip_rewrite(rewrite, window, cx);
            }
        }
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// 缺图卡「重新附加」选好了文件：换掉第 `index` 个附件，指向旧图的 chip 跟着改指新图（编号不变）。
    pub(super) fn replace_image_attachment(
        &mut self,
        index: usize,
        attachment: MessageAttachment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = if index < self.attachments.len() {
            Some(std::mem::replace(&mut self.attachments[index], attachment))
        } else {
            self.attachments.push(attachment);
            None
        };
        if let (
            Some(MessageAttachment::LocalImage { path: from, .. }),
            Some(MessageAttachment::LocalImage { path: to, name }),
        ) = (previous, self.attachments.get(index).cloned())
        {
            let row = image_row(&self.attachments);
            let content = self.composer_input.read(cx).content();
            if let Some(rewrite) = retarget_image_chips(
                content.text(),
                &draft_tokens_of(&content),
                &from,
                &to,
                &name,
                &row,
                image_chip_label,
            ) {
                self.apply_chip_rewrite(rewrite, window, cx);
            }
        }
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// 把一条退回的消息整段放进输入框（回到此处 / 投递失败「编辑」）：附件换成它的，正文里这次发送
    /// 写的 `[Image #k]` 还原成 chip（orca `returnMessageToComposer`），光标停在末尾。
    pub(super) fn restore_message_to_composer(
        &mut self,
        text: &str,
        attachments: Vec<MessageAttachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attachments = attachments;
        let (text, tokens) = self.returned_text_with_chips(text, &self.attachments);
        let content = build_input_content_from_draft(&text, &tokens);
        self.suppress_history_exit = true;
        self.composer_input.update(cx, |inp, cx| {
            let end = text.len();
            inp.set_value(content, window, cx);
            inp.set_selected_range(end..end, cx);
        });
        self.suppress_history_exit = false;
    }

    /// 退回输入框的消息正文：它的 `[Image #k]` 换成指向它第 k 张图的 chip，chip 上的编号按那张图
    /// 此刻在缩略图行里的位置（它的图要先并进 `self.attachments`）。
    pub(super) fn returned_text_with_chips(
        &self,
        text: &str,
        message_attachments: &[MessageAttachment],
    ) -> (String, Vec<DraftInlineToken>) {
        let row = image_row(&self.attachments);
        prompt_markers_to_image_chips(text, message_attachments, &row, image_chip_label)
    }

    /// 把 chip 改写换进输入框：整体 `set_value`（撤销栈随之清空），光标 / 选区方向 / 滚动位置按
    /// 改写映射回去。`set_value` 不发 `Change`，草稿由调用方存。
    fn apply_chip_rewrite(
        &mut self,
        rewrite: ChipRewrite,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let content = build_input_content_from_draft(&rewrite.text, &rewrite.tokens);
        self.composer_input.update(cx, |inp, cx| {
            let selected = inp.selected_range();
            let reversed = inp.is_selection_reversed();
            let scroll = inp.scroll_offset();
            inp.set_value(content, window, cx);
            let range = rewrite.map_offset(selected.start)..rewrite.map_offset(selected.end);
            inp.set_selected_range_with_direction(range, reversed, cx);
            inp.set_scroll_offset(scroll, cx);
        });
    }
}
