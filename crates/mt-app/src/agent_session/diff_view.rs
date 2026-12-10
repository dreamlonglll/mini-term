//! 运行内编辑 diff 行与回合改动汇总卡（基于 `gpui_component::diff::Diff`）。
//!
//! 对照 orca `tools/diffs/NativeChatDiffCard.tsx`、`NativeChatDiffCardBody.tsx`、
//! `NativeChatTurnDiffRollup.tsx`、`files/NativeChatFileCard.tsx`、
//! `messages/disclosure/NativeChatCardHideButton.tsx`：
//! - **diff 行**（[`render_edit_diff_row`]）：一行、不是盒子 —— FilePlus2 / FileMinus2 / FilePen 14px
//!   弱色 + 弱色动词（Added / Deleted / Edited / Renamed）+ 文件名（改名时旧名删除线 + `→`；
//!   删除的不可点）+ `+N -M`（12px git 色，0 的一侧不显示）+ Diff truncated + `›`；行尾常显 24px
//!   复制按钮（✓ 1.5s）；整行悬停 fg 3.5% 底；展开体左缩进 24px、最高 288px、带框、统一视图、
//!   自动换行、hunk 之间细分隔线，行号只在补丁带真行号时显示（编辑工具合成的补丁不显示）；
//! - **回合汇总卡**（[`render_turn_diff_summary_card`]）：`rounded-lg border p-2 text-xs` 弱色；
//!   头「N changed files」+ `+A -R` + Partial diff + 悬停才出现的 EyeOff「隐藏」（写设置
//!   `chat_show_turn_diffs = false` + toast，设置 → 外观可恢复）；文件行 = 20px 类型徽标 + 文件名 +
//!   目录 + `+a -r · 类型`（删除的写「已删除」、不可点），点行打开文件，右侧独立 `›` 展开该文件
//!   每次编辑的 diff 行（默认展开）；超 20 个文件「Show N more」。
//!
//! 展开 / 折叠没有高度动画（GPUI 无布局驱动的高度过渡），箭头以 `›` / `⌄` 切换代替旋转。

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Entity, Hsla, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::diff::{
    Diff, DiffChangeIndicator, DiffFile, DiffHunkSeparator, DiffParseOptions, DiffState,
};
use mt_app_core::agent_session::{
    DiffChangeKind, DiffRowVerb, InlineFileDiff, TURN_DIFF_VISIBLE_FILE_LIMIT, TurnDiffAggregate,
    TurnDiffFileSummary, diff_body_height_px, diff_body_row_count, diff_file_base_name,
    diff_file_dir_label, diff_file_type_label, diff_line_counts, normalize_patch_for_diff_viewer,
    patch_has_real_line_numbers, turn_diff_file_edits,
};
use mt_ui::icons::FileIcon;
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::notify::ToastKind;
use crate::ui;

use super::AgentSessionView;
use super::icons::{
    ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT, ICON_COPY, ICON_EYE_OFF, ICON_FILE_MINUS,
    ICON_FILE_PEN, ICON_FILE_PLUS, icon,
};
use super::theme::{ChatTokens, ChatTypography};

/// 按 `(card_key, patch_hash)` 缓存已解析的 `DiffState`，避免每帧重解析补丁。
/// 第二项是 diff 体的渲染行数（增 / 删 / 上下文行 + hunk 分隔，见 [`diff_body_row_count`]），估高用。
#[derive(Default)]
pub(super) struct DiffStateCache {
    entries: HashMap<String, (u64, Entity<DiffState>, usize)>,
}

impl DiffStateCache {
    /// 确保指定 key 对应的 unified patch 已经缓存好 `DiffState`（解析失败时静默返回 `None`）。
    pub fn ensure(&mut self, key: &str, patch: &str, cx: &mut App) -> Option<(Entity<DiffState>, usize)> {
        if patch.trim().is_empty() {
            return None;
        }
        let hash = hash_str(patch);
        if let Some((cached_hash, state, line_count)) = self.entries.get(key)
            && *cached_hash == hash
        {
            return Some((state.clone(), *line_count));
        }
        let files = DiffFile::parse_with(patch, DiffParseOptions::default()).ok()?;
        if files.is_empty() {
            return None;
        }
        let line_count = diff_body_row_count(patch).max(1);
        let state = cx.new(|cx| DiffState::new(files, cx));
        self.entries.insert(key.to_string(), (hash, state.clone(), line_count));
        Some((state, line_count))
    }

    #[cfg(test)]
    pub fn get(&self, key: &str) -> Option<(Entity<DiffState>, usize)> {
        self.entries
            .get(key)
            .map(|(_, state, lines)| (state.clone(), *lines))
    }

    /// 清理不再需要的旧缓存，防止极长会话内存无限增长。
    pub fn retain_keys(&mut self, live: &HashSet<String>) {
        if self.entries.len() > 64 {
            self.entries.retain(|k, _| live.contains(k));
        }
    }
}

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn resolve_file(cwd: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { cwd.join(p) }
}

/// 元素 id 用的短哈希（展开 key 里有 `:` 与路径，直接拼进 id 太长）。
fn short_id(prefix: &str, key: &str) -> SharedString {
    SharedString::from(format!("{prefix}-{:x}", hash_str(key)))
}

/// orca `text-chat-foreground-faint`：本模块统一用 `text_muted`（fg 58%）当「弱色」。
fn faint(tokens: ChatTokens) -> Hsla {
    tokens.text_muted
}

/// orca diff 行悬停 `hover:bg-accent/20`：在 fg 上取 3.5% 透明度推导（不新增 token）。
fn row_hover_bg(tokens: ChatTokens) -> Hsla {
    ui::with_alpha(tokens.text_strong, 0.035)
}

fn verb_label(verb: DiffRowVerb) -> &'static str {
    match verb {
        DiffRowVerb::Added => t("agentSession", "diffAdded"),
        DiffRowVerb::Deleted => t("agentSession", "diffDeleted"),
        DiffRowVerb::Renamed => t("agentSession", "diffRenamed"),
        DiffRowVerb::Edited => t("agentSession", "diffEdited"),
    }
}

fn verb_icon(kind: DiffChangeKind) -> &'static [mt_ui::icons::Shape] {
    match kind {
        DiffChangeKind::Added => ICON_FILE_PLUS,
        DiffChangeKind::Deleted => ICON_FILE_MINUS,
        DiffChangeKind::Modified | DiffChangeKind::Renamed => ICON_FILE_PEN,
    }
}

/// orca `DiffLineCounts`：`+N`（新增色）与 `-M`（删除色）之间一个空格，0 的一侧不显示，全 0 不显示。
fn line_counts_el(added: usize, removed: usize, size: gpui::Pixels) -> Option<AnyElement> {
    let (add, del) = diff_line_counts(added, removed)?;
    Some(
        ui::mono(div())
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.0))
            .text_size(size)
            .when_some(add, |el, n| {
                el.child(div().text_color(ui::diff_add_text()).child(format!("+{n}")))
            })
            .when_some(del, |el, n| {
                el.child(div().text_color(ui::diff_del_text()).child(format!("-{n}")))
            })
            .into_any_element(),
    )
}

/// 一行 diff 的输入（运行内的编辑调用与汇总卡里的逐次编辑共用）。
struct DiffRowSpec<'a> {
    expand_key: &'a str,
    file_path: &'a str,
    old_path: Option<&'a str>,
    change_kind: DiffChangeKind,
    added: usize,
    removed: usize,
    truncated: bool,
    /// 已规范化的 unified patch（空 = 没有可展开的 diff 体）。
    patch: &'a str,
}

/// 运行内编辑调用 = 一行 diff（FilePlus2/FileMinus2/FilePen 14px 弱色、Added/Deleted/Edited/Renamed
/// 弱色动词、改名旧名删除线 + →、文件名可点（删除的不可点）、+N -M 12px git 色、Diff truncated、›、
/// 常显 24px 复制按钮 ✓1.5s、悬停 accent/20、展开体缩进 24px 最高 288px 带框）。
/// 点击行切换 `expand_key`（`view.update(cx, |this, cx| this.toggle_expanded(expand_key, cx))`）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_edit_diff_row(
    expand_key: &str,
    diff: &InlineFileDiff,
    cwd: &Path,
    expanded: bool,
    copied_msg_id: Option<&str>,
    cached_state: Option<(Entity<DiffState>, usize)>,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let normalized = normalize_patch_for_diff_viewer(
        &diff.file_path,
        diff.old_path.as_deref(),
        diff.change_kind,
        &diff.preview_patch,
    );
    render_diff_row(
        DiffRowSpec {
            expand_key,
            file_path: &diff.file_path,
            old_path: diff.old_path.as_deref(),
            change_kind: diff.change_kind,
            added: diff.added_lines,
            removed: diff.removed_lines,
            truncated: diff.truncated,
            patch: &normalized,
        },
        cwd,
        expanded,
        copied_msg_id,
        cached_state,
        tokens,
        typo,
        view,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_diff_row(
    spec: DiffRowSpec<'_>,
    cwd: &Path,
    expanded: bool,
    copied_msg_id: Option<&str>,
    cached_state: Option<(Entity<DiffState>, usize)>,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let key = spec.expand_key;
    let has_body = !spec.patch.trim().is_empty();
    let open = expanded && has_body;
    let faint = faint(tokens);
    let hover_bg = row_hover_bg(tokens);
    let name = diff_file_base_name(spec.file_path).to_string();
    let full_path = SharedString::from(spec.file_path.to_string());
    let openable = spec.change_kind != DiffChangeKind::Deleted;
    let open_path = resolve_file(cwd, spec.file_path);
    let copy_id = format!("diff-copy:{key}");
    let is_copied = copied_msg_id == Some(copy_id.as_str());

    // 文件名：可打开时是链接（悬停下划线、点开文件不切换展开），删除的只显示
    let target = div()
        .id(short_id("diff-row-open", key))
        .min_w_0()
        .truncate()
        .text_color(tokens.text_body)
        .tip(full_path.clone())
        .child(name)
        .when(openable, |el| {
            el.cursor_pointer()
                .hover(|s| s.underline())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let store = crate::store::AppStore::global(cx);
                    crate::workbench_area::open_active_file(
                        store,
                        open_path.clone(),
                        None,
                        window,
                        cx,
                    );
                })
        });

    let toggle_key = key.to_string();
    let view_toggle = view.clone();
    let row_button = div()
        .id(short_id("diff-row", key))
        .flex_1()
        .min_w_0()
        .min_h(px(26.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .text_size(px(typo.ui_px))
        .when(has_body, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, _window, cx| {
                    view_toggle.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                })
        })
        .child(
            div()
                .flex_none()
                .size(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(verb_icon(spec.change_kind), 14.0, faint)),
        )
        .child(
            div()
                .flex_none()
                .text_color(faint)
                .child(verb_label(DiffRowVerb::of(spec.change_kind))),
        )
        .when_some(spec.old_path, |el, old| {
            el.child(
                div()
                    .id(short_id("diff-row-old", key))
                    .min_w_0()
                    .truncate()
                    .text_color(faint)
                    .line_through()
                    .tip(SharedString::from(old.to_string()))
                    .child(diff_file_base_name(old).to_string()),
            )
            .child(div().flex_none().text_color(faint).child("→"))
        })
        .child(target)
        .when_some(
            line_counts_el(spec.added, spec.removed, typo.xs_size()),
            |el, counts| el.child(counts),
        )
        .when(spec.truncated, |el| {
            el.child(
                div()
                    .flex_none()
                    .text_size(typo.xs_size())
                    .text_color(faint)
                    .child(t("agentSession", "diffTruncated")),
            )
        })
        .when(has_body, |el| {
            el.child(icon(
                if open {
                    ICON_CHEVRON_DOWN
                } else {
                    ICON_CHEVRON_RIGHT
                },
                14.0,
                faint,
            ))
        });

    let copy_btn = has_body.then(|| {
        let patch_for_copy = spec.patch.to_string();
        let cid = copy_id.clone();
        let view_copy = view.clone();
        div()
            .id(short_id("diff-row-copy", key))
            .flex_none()
            .ml_auto()
            .size(px(24.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg))
            .tip(t("agentSession", "copyDiff"))
            .child(icon(
                if is_copied { ICON_CHECK } else { ICON_COPY },
                14.0,
                if is_copied { tokens.success } else { faint },
            ))
            .on_click(move |_, _window, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(patch_for_copy.clone()));
                view_copy.update(cx, |this, cx| {
                    this.mark_message_copied(cid.clone(), cx);
                });
            })
    });

    div()
        .w_full()
        .min_w_0()
        .my(px(4.0))
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(row_button)
                .when_some(copy_btn, |el, btn| el.child(btn)),
        )
        .when(open, |el| {
            el.child(render_diff_body(cached_state, spec.patch, tokens, typo))
        })
        .into_any_element()
}

/// 回合改动汇总卡（orca `NativeChatTurnDiffRollup`）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_turn_diff_summary_card(
    seq: u64,
    agg: &TurnDiffAggregate,
    cwd: &Path,
    expanded: &HashSet<String>,
    copied_msg_id: Option<&str>,
    diff_cache: &HashMap<String, (Entity<DiffState>, usize)>,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let faint = faint(tokens);
    let show_all_key = turn_diff_show_all_key(seq);
    let show_all = expanded.contains(&show_all_key);
    let total_files = agg.files.len();
    let visible_limit = if show_all {
        total_files
    } else {
        total_files.min(TURN_DIFF_VISIBLE_FILE_LIMIT)
    };
    let hidden_count = total_files.saturating_sub(visible_limit);
    let group_name = SharedString::from(format!("turn-diff-card-{seq}"));
    let small = px((typo.xxs_px - 1.0).max(9.0));

    let view_hide = view.clone();
    let header = div()
        .w_full()
        .min_w_0()
        .px(px(4.0))
        .pb(px(4.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(div().min_w_0().truncate().child(if total_files == 1 {
            tr!("agentSession", "changedFilesCountOne", count = total_files)
        } else {
            tr!("agentSession", "changedFilesCount", count = total_files)
        }))
        .when_some(
            line_counts_el(agg.total_added, agg.total_removed, small),
            |el, counts| el.child(counts),
        )
        .when(agg.is_partial, |el| {
            el.child(div().flex_none().child(t("agentSession", "partialDiff")))
        })
        // orca `NativeChatCardHideButton`：卡悬停才出现，`-my-1` 让头部仍是一行字高
        .child(
            div()
                .id(SharedString::from(format!("turn-diff-hide-{seq}")))
                .flex_none()
                .ml_auto()
                .my(px(-4.0))
                .size(px(24.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .opacity(0.0)
                .group_hover(group_name.clone(), |s| s.opacity(1.0))
                .hover(move |s| s.bg(tokens.hover_bg))
                .tip(t("agentSession", "turnDiffHide"))
                .child(icon(ICON_EYE_OFF, 14.0, faint))
                .on_click(move |_, _window, cx| {
                    cx.stop_propagation();
                    view_hide.update(cx, |this, cx| this.hide_turn_diff_summaries(cx));
                }),
        );

    let rows_el = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(
            agg.files
                .iter()
                .take(visible_limit)
                .enumerate()
                .map(|(fidx, file)| {
                    render_turn_diff_file_row(
                        seq,
                        fidx,
                        file,
                        cwd,
                        expanded,
                        copied_msg_id,
                        diff_cache,
                        tokens,
                        typo,
                        view.clone(),
                    )
                }),
        )
        .when(hidden_count > 0, |el| {
            let key = show_all_key.clone();
            let view_more = view.clone();
            el.child(
                div()
                    .id(SharedString::from(format!("turn-diff-show-more-{seq}")))
                    .flex_none()
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_body))
                    .text_color(faint)
                    .child(tr!("agentSession", "showMoreFiles", count = hidden_count))
                    .on_click(move |_, _window, cx| {
                        view_more.update(cx, |this, cx| this.toggle_expanded(&key, cx));
                    }),
            )
        });

    div()
        .id(SharedString::from(format!("turn-diff-card-wrap-{seq}")))
        .group(group_name)
        .w_full()
        .rounded(px(8.0))
        .border_1()
        .border_color(tokens.code_border)
        .p(px(8.0))
        .text_size(typo.xs_size())
        .text_color(faint)
        .flex()
        .flex_col()
        .child(header)
        .child(rows_el)
        .into_any_element()
}

/// 「Show N more」展开全部文件的 key（与 `TimelineRow::matches_expand_key` 对得上）。
pub(super) fn turn_diff_show_all_key(seq: u64) -> String {
    format!("turn-diff-all:{seq}")
}

/// 汇总卡某文件行「展开逐次编辑」的 key（集合里有 = 展开；默认收起）。
pub(super) fn turn_diff_file_open_key(seq: u64, fidx: usize) -> String {
    format!("turn-diff-file:{seq}:{fidx}")
}

/// 汇总卡里某次编辑的 diff 行：默认展开，所以展开集合里记的是「收起」（有 = 收起）。
pub(super) fn turn_diff_edit_closed_key(seq: u64, fidx: usize, eidx: usize) -> String {
    format!("turn-diff-file:{seq}:{fidx}:e{eidx}:closed")
}

/// 汇总卡里某次编辑的 `DiffState` 缓存 key。
pub(super) fn turn_diff_edit_cache_key(seq: u64, fidx: usize, eidx: usize) -> String {
    format!("turn-diff-file:{seq}:{fidx}:e{eidx}")
}

#[allow(clippy::too_many_arguments)]
fn render_turn_diff_file_row(
    seq: u64,
    fidx: usize,
    file: &TurnDiffFileSummary,
    cwd: &Path,
    expanded: &HashSet<String>,
    copied_msg_id: Option<&str>,
    diff_cache: &HashMap<String, (Entity<DiffState>, usize)>,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let faint = faint(tokens);
    let open_key = turn_diff_file_open_key(seq, fidx);
    let is_open = expanded.contains(&open_key);
    let deleted = file.change_kind == DiffChangeKind::Deleted;
    let name = diff_file_base_name(&file.file_path).to_string();
    let dir = diff_file_dir_label(&file.file_path, &cwd.to_string_lossy());
    let small = px((typo.xxs_px - 1.0).max(9.0));
    let type_label = if deleted {
        t("agentSession", "turnDiffFileDeleted").to_string()
    } else {
        diff_file_type_label(&file.file_path)
    };
    let open_path = resolve_file(cwd, &file.file_path);

    // orca `NativeChatFileCard` 的 row 形态：h-6、pl-1.5 pr-2、gap-2、xs 弱色；删除的文件不可点
    let card = div()
        .id(SharedString::from(format!("tdf-row-{seq}-{fidx}")))
        .flex_1()
        .min_w_0()
        .h(px(24.0))
        .pl(px(6.0))
        .pr(px(8.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .tip(SharedString::from(file.file_path.clone()))
        .child(
            div()
                .flex_none()
                .size(px(20.0))
                .rounded(px(4.0))
                .bg(tokens.code_bg)
                .flex()
                .items_center()
                .justify_center()
                .child(FileIcon::new(&name, false, false).size(px(14.0))),
        )
        .child(
            ui::mono(div())
                .min_w_0()
                .truncate()
                .text_color(tokens.text_body)
                .child(name),
        )
        .child(
            ui::mono(div())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_right()
                .child(dir),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.0))
                .whitespace_nowrap()
                .when_some(
                    line_counts_el(file.added_lines, file.removed_lines, small),
                    |el, counts| el.child(counts),
                )
                .child(div().child(format!("· {type_label}"))),
        )
        .when(!deleted, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_body))
                .on_click(move |_, window, cx| {
                    let store = crate::store::AppStore::global(cx);
                    crate::workbench_area::open_active_file(
                        store,
                        open_path.clone(),
                        None,
                        window,
                        cx,
                    );
                })
        });

    let toggle_key = open_key.clone();
    let view_toggle = view.clone();
    let chevron = div()
        .id(SharedString::from(format!("tdf-toggle-{seq}-{fidx}")))
        .flex_none()
        .size(px(24.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .tip(tr!(
            "agentSession",
            "turnDiffShowDiff",
            path = file.file_path.as_str()
        ))
        .child(icon(
            if is_open {
                ICON_CHEVRON_DOWN
            } else {
                ICON_CHEVRON_RIGHT
            },
            14.0,
            faint,
        ))
        .on_click(move |_, _window, cx| {
            view_toggle.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
        });

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(card)
                .child(chevron),
        )
        .when(is_open, |el| {
            let edits = turn_diff_file_edits(file);
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(8.0))
                    .flex()
                    .flex_col()
                    .children(edits.iter().enumerate().map(|(eidx, edit)| {
                        let closed_key = turn_diff_edit_closed_key(seq, fidx, eidx);
                        let edit_open = !expanded.contains(&closed_key);
                        let cached = diff_cache
                            .get(&turn_diff_edit_cache_key(seq, fidx, eidx))
                            .cloned();
                        render_diff_row(
                            DiffRowSpec {
                                expand_key: &closed_key,
                                file_path: &edit.file_path,
                                old_path: edit.old_path.as_deref(),
                                change_kind: edit.change_kind,
                                added: edit.added_lines,
                                removed: edit.removed_lines,
                                truncated: edit.truncated,
                                patch: &edit.patch,
                            },
                            cwd,
                            edit_open,
                            copied_msg_id,
                            cached,
                            tokens,
                            typo,
                            view.clone(),
                        )
                    })),
            )
        })
        .into_any_element()
}

/// diff 展开体：左缩进 24px、上 4px、`rounded-lg border bg-code py-1`、最高 288px（orca `max-h-72`）。
fn render_diff_body(
    cached_state: Option<(Entity<DiffState>, usize)>,
    raw_patch: &str,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    let frame = div()
        .ml(px(24.0))
        .mt(px(4.0))
        .min_w_0()
        .rounded(px(8.0))
        .overflow_hidden()
        .border_1()
        .border_color(tokens.code_border)
        .bg(tokens.code_bg)
        .py(px(4.0));

    if let Some((state, rows)) = cached_state {
        let height = diff_body_height_px(rows) - 8.0;
        return frame
            .child(
                div().w_full().h(px(height)).child(
                    Diff::new(&state)
                        .header_visible(false)
                        .line_number(patch_has_real_line_numbers(raw_patch))
                        .syntax_highlight(true)
                        .hunk_separator(DiffHunkSeparator::Simple)
                        .change_indicator(DiffChangeIndicator::Signs)
                        .soft_wrap(true)
                        .change_background(true),
                ),
            )
            .into_any_element();
    }

    // 补丁缺失或极简非标准格式时的安全回退视图（orca 高亮器加载失败时的 `NativeChatDiffView`）
    let lines: Vec<&str> = raw_patch
        .lines()
        .filter(|l| {
            !(l.starts_with("diff --git ")
                || l.starts_with("+++")
                || l.starts_with("---")
                || l.starts_with("new file mode")
                || l.starts_with("deleted file mode")
                || l.starts_with("rename "))
        })
        .take(60)
        .collect();
    frame
        .max_h(px(288.0))
        .px(px(8.0))
        .flex()
        .flex_col()
        .children(lines.into_iter().map(|line| {
            let (bg, fg, text) = if line.starts_with('+') {
                (ui::diff_add_bg(), ui::diff_add_text(), line.to_string())
            } else if line.starts_with('-') {
                (ui::diff_del_bg(), ui::diff_del_text(), line.to_string())
            } else if line.starts_with("@@") {
                (gpui::transparent_black(), tokens.text_subtle, "⋯".to_string())
            } else {
                (gpui::transparent_black(), tokens.text_body, line.to_string())
            };
            ui::mono(div())
                .w_full()
                .px(px(4.0))
                .bg(bg)
                .text_size(typo.code_size())
                .text_color(fg)
                .child(text)
        }))
        .into_any_element()
}

impl AgentSessionView {
    /// 回合汇总卡头「隐藏」（orca `hideNativeChatCardKind`）：写设置 → toast 说明去哪恢复。
    /// 设置变更发 `StoreEvent::Config`，会话视图据此重测行高，汇总行即刻消失。
    pub(super) fn hide_turn_diff_summaries(&mut self, cx: &mut gpui::Context<Self>) {
        self.store
            .update(cx, |store, cx| store.set_chat_show_turn_diffs(false, cx));
        self.toast(
            ToastKind::Info,
            t("agentSession", "turnDiffHiddenToast").to_string(),
            cx,
        );
    }
}
