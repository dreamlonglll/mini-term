//! 输入框里的「Image #N」行内 chip（R1#18 / R2#33，orca `NativeChatImageReferencePill.tsx` +
//! `composer/editor/native-chat-composer-image-references.ts`）。编号、删改、标记的纯逻辑在
//! `mt_app_core::agent_session::image_refs`，这里只把它接到 `TextareaState` 与缩略图行上：
//!
//! - 附一张图（剪贴板位图 / 粘贴或拖入的图片文件 / `+` 选的图片）就在粘贴当下捕获的锚点处插一个
//!   chip，两侧按需补空格（闭合代码围栏后自动换新行，紧邻 ASCII 空格时吸收该空格避免双空格并让
//!   光标停在空格后）；用户在后台准备期间继续打字或移开光标时，chip 仍精准落回原粘贴点，且实时
//!   光标与选区方向/滚动位置保持原处不被抢走（对齐 t3code `composerAttachmentInsertion.ts`）；
//! - IME 正在组字时不丢弃 chip，暂存到延迟队列，组字提交或发送前自动按锚点补插；
//! - chip 画成「图标 + Image #N」，N 是它的图此刻在缩略图行里的位置，悬停显示图片名、点击打开
//!   大图预览（对齐 t3code `ImageContextChip`）；图不在行里了画成「ImageOff + Image removed」（不可点）；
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
    ChipRewrite, DraftInlineToken, MessageAttachment, image_chip_token_id, image_prompt_marker,
    image_row, image_row_number, map_selection_across_edit, plan_image_chip_insertion,
    prompt_markers_to_image_chips, remove_image_chips, retarget_image_chips,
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

/// 等待中文 IME 组字结束后再按原锚点补插的行内图片 chip 队列条目。
#[derive(Clone, Debug)]
pub(super) struct DeferredImageChipInsertion {
    pub anchor_id: Option<u64>,
    pub chips: Vec<(String, String)>,
}

impl AgentSessionView {
    /// 附上一批图片（按顺序进缩略图行，同一路径不重复），并在指定粘贴锚点（若未提供或已失效则回落到
    /// 当前光标）处为每一张插一个 chip，同时不抢走用户后续打字的实时光标。
    pub(super) fn attach_images_with_chips_at(
        &mut self,
        images: Vec<(PathBuf, String)>,
        anchor_id: Option<u64>,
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
        let _ = self.insert_image_chips_at(&chips, anchor_id, window, cx);
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// 在指定锚点（若锚点已失效或未提供则回落到当前光标/选区）插 chip：
    /// - 闭合代码围栏后自动换新行，防破坏围栏闭合；
    /// - 吸收紧邻的单个 ASCII 空格并补尾随空格，防双空格且继续打字不与 chip 粘连；
    /// - 若用户贴图后继续打字或移开了光标，插完后按编辑偏移还原用户的实时光标/选区方向与滚动位置；
    /// - 若此刻正处于 IME 组字中，暂存到 `deferred_image_chips`，组字结束时自动补插不丢 chip。
    ///
    /// 返回 `true` 表示本次已实际完成插入或无需插入，`false` 表示因 IME 组字已暂存延迟补插。
    fn insert_image_chips_at(
        &mut self,
        chips: &[(String, String)],
        anchor_id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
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
            return true;
        }

        let ime_composing = self
            .composer_input
            .update(cx, |inp, cx| inp.marked_text_range(window, cx).is_some());
        if ime_composing {
            self.deferred_image_chips.push(DeferredImageChipInsertion {
                anchor_id,
                chips: chips.to_vec(),
            });
            return false;
        }

        let (value, live_sel, live_reversed, live_scroll) = {
            let inp = self.composer_input.read(cx);
            (
                inp.value().to_string(),
                inp.selected_range(),
                inp.is_selection_reversed(),
                inp.scroll_offset(),
            )
        };
        let (anchor, caret_at_anchor) =
            match anchor_id.and_then(|id| self.pending_image_insertions.resolve(id, &value)) {
                Some(range) => {
                    let at_anchor = live_sel == range;
                    (range, at_anchor)
                }
                None => (live_sel.clone(), true),
            };

        let plan = plan_image_chip_insertion(&value, anchor);
        let target_range = plan.replace_start..plan.replace_end;
        let leading = plan.leading.as_str();

        self.joining_prepared_image = true;
        let (new_len, next_text) = self.composer_input.update(cx, |inp, cx| {
            if inp.selected_range() != target_range {
                inp.set_selected_range(target_range.clone(), cx);
            }
            if !leading.is_empty() {
                inp.replace(leading, window, cx);
            }
            for (i, token) in tokens.into_iter().enumerate() {
                if i > 0 {
                    inp.insert(" ", window, cx);
                }
                let _ = inp.replace_with_token(token, window, cx);
            }
            if plan.trailing_space {
                inp.insert(" ", window, cx);
            }
            let inserted_end = inp.cursor();
            let new_len = inserted_end.saturating_sub(target_range.start);
            if !caret_at_anchor {
                let mapped = map_selection_across_edit(live_sel, target_range.clone(), new_len);
                inp.set_selected_range_with_direction(mapped, live_reversed, cx);
                inp.set_scroll_offset(live_scroll, cx);
            }
            (new_len, inp.value().to_string())
        });
        self.joining_prepared_image = false;

        self.last_composer_text = next_text.clone();
        if let Some(id) = anchor_id {
            self.pending_image_insertions.on_anchor_inserted(
                id,
                target_range.start,
                target_range.end,
                new_len,
            );
        } else if !self.pending_image_insertions.is_empty() {
            self.pending_image_insertions
                .on_text_edit(&value, &next_text);
        }
        true
    }

    /// IME 组字结束或提交前：将此前因组字暂存的行内图片 chip 按原锚点依次补插回输入框。
    pub(super) fn flush_deferred_image_chips(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.deferred_image_chips.is_empty() {
            return;
        }
        let ime_composing = self
            .composer_input
            .update(cx, |inp, cx| inp.marked_text_range(window, cx).is_some());
        if ime_composing {
            return;
        }
        let queued = std::mem::take(&mut self.deferred_image_chips);
        let row = image_row(&self.attachments);
        for entry in queued {
            let valid: Vec<(String, String)> = entry
                .chips
                .into_iter()
                .filter(|(path, _)| image_row_number(&row, path).is_some())
                .collect();
            if !valid.is_empty() {
                let _ = self.insert_image_chips_at(&valid, entry.anchor_id, window, cx);
            }
            if let Some(id) = entry.anchor_id {
                self.release_anchor_if_unused(id);
            }
        }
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
        self.bump_composer_draft_revision();
        if let MessageAttachment::LocalImage { path, .. } = &removed {
            self.image_fingerprints.remove_path(path);
            for pending in &mut self.deferred_image_chips {
                pending.chips.retain(|(p, _)| p != path);
            }
            self.deferred_image_chips.retain(|p| !p.chips.is_empty());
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
        self.bump_composer_draft_revision();
        if let (
            Some(MessageAttachment::LocalImage { path: from, .. }),
            Some(MessageAttachment::LocalImage { path: to, name }),
        ) = (previous, self.attachments.get(index).cloned())
        {
            self.image_fingerprints.remove_path(&from);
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
        self.cancel_all_preparing_images();
        self.image_fingerprints.clear();
        self.bump_composer_draft_revision();
        self.attachments = attachments;
        let (text, tokens) = self.returned_text_with_chips(text, &self.attachments);
        let content = build_input_content_from_draft(&text, &tokens);
        self.suppress_history_exit = true;
        self.composer_input.update(cx, |inp, cx| {
            let end = text.len();
            inp.set_value(content, window, cx);
            inp.set_selected_range(end..end, cx);
        });
        self.last_composer_text = text;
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
        if !self.pending_image_insertions.is_empty() {
            self.pending_image_insertions
                .map_with(|offset| rewrite.map_offset(offset));
        }
        self.last_composer_text = rewrite.text;
    }
}
