//! 工具编辑 diff 卡与回合 diff 汇总卡（基于 `gpui_component::diff::Diff`，§5.3）。
//!
//! 特性：
//! - 新增 / 修改 / 删除 / 改名独立图标与文案，改名展示「旧路径删除线 → 新路径」；
//! - 右侧 `+N −M` 等宽统计、`Diff truncated` / `Partial diff` 徽标、悬停「复制 diff」（✓ 1.5s）；
//! - 展开态复用 `DiffState` 缓存驱动 `gpui_component::diff::Diff`（含语法高亮与滚动），
//!   解析失败时优雅回退行级红绿着色；
//! - 回合 diff 汇总卡超 20 文件自动折叠并显示 `Show N more`。

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Entity, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::diff::{Diff, DiffFile, DiffParseOptions, DiffState};
use mt_app_core::agent_session::{
    DiffChangeKind, InlineFileDiff, TURN_DIFF_VISIBLE_FILE_LIMIT, TurnDiffAggregate,
    TurnDiffFileSummary, normalize_patch_for_diff_viewer,
};

use crate::i18n::{t, tr};
use crate::ui;

use super::AgentSessionView;
use super::icons::{
    ICON_ARROW_RIGHT, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT, ICON_COPY, ICON_DIFF,
    ICON_EDIT, ICON_PLUS, ICON_TRASH, icon,
};
use super::theme::{ChatTokens, ChatTypography};

/// 按 `(card_key, patch_hash)` 缓存已解析的 `DiffState`，避免每帧重解析补丁。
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
        let line_count = patch.lines().count();
        let state = cx.new(|cx| DiffState::new(files, cx));
        self.entries.insert(key.to_string(), (hash, state.clone(), line_count));
        Some((state, line_count))
    }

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

pub(super) fn diff_change_visual(
    kind: DiffChangeKind,
    tokens: ChatTokens,
) -> (&'static [mt_ui::icons::Shape], &'static str, gpui::Hsla) {
    match kind {
        DiffChangeKind::Added => (ICON_PLUS, t("agentSession", "diffAdded"), ui::diff_add_text()),
        DiffChangeKind::Modified => (ICON_EDIT, t("agentSession", "diffModified"), tokens.accent),
        DiffChangeKind::Deleted => (ICON_TRASH, t("agentSession", "diffDeleted"), ui::diff_del_text()),
        DiffChangeKind::Renamed => (
            ICON_ARROW_RIGHT,
            t("agentSession", "diffRenamed"),
            tokens.warning,
        ),
    }
}

fn shorten_path(raw: &str, cwd: &Path) -> String {
    let p = Path::new(raw);
    if let Ok(rel) = p.strip_prefix(cwd) {
        let s = rel.to_string_lossy().replace('\\', "/");
        if !s.is_empty() {
            return s;
        }
    }
    raw.replace('\\', "/")
}

fn resolve_file(cwd: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { cwd.join(p) }
}

/// 渲染工具内联单文件编辑 diff 卡（头部信息 + 悬停复制 + `gpui_component::diff::Diff` 展开体）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_inline_diff_card(
    cache_key: &str,
    diff: &InlineFileDiff,
    cwd: &Path,
    copied_msg_id: Option<&str>,
    cached_state: Option<(Entity<DiffState>, usize)>,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let (kind_icon, kind_label, kind_color) = diff_change_visual(diff.change_kind, tokens);
    let display_path = shorten_path(&diff.file_path, cwd);
    let old_display = diff.old_path.as_deref().map(|o| shorten_path(o, cwd));
    let normalized = normalize_patch_for_diff_viewer(
        &diff.file_path,
        diff.old_path.as_deref(),
        diff.change_kind,
        &diff.preview_patch,
    );
    let copy_id = format!("diff-copy:{cache_key}");
    let is_copied = copied_msg_id == Some(copy_id.as_str());
    let group_name = SharedString::from(format!("diff-card-grp-{cache_key}"));
    let open_path = resolve_file(cwd, &diff.file_path);

    let header = div()
        .w_full()
        .px(px(10.0))
        .py(px(6.0))
        .bg(tokens.code_header_bg)
        .border_b_1()
        .border_color(tokens.code_border)
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(icon(kind_icon, 12.0, kind_color))
        .child(
            div()
                .flex_none()
                .text_size(typo.xxs_size())
                .text_color(kind_color)
                .child(kind_label),
        )
        .when_some(old_display, |el, old_p| {
            el.child(
                ui::mono(div())
                    .text_size(typo.xxs_size())
                    .text_color(tokens.text_subtle)
                    .line_through()
                    .child(old_p),
            )
            .child(icon(ICON_ARROW_RIGHT, 10.5, tokens.text_subtle))
        })
        .child(
            div()
                .id(SharedString::from(format!("diff-open-file-{cache_key}")))
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .hover(move |s| s.underline())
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
                .child(
                    ui::mono(div())
                        .truncate()
                        .text_size(typo.xxs_size())
                        .text_color(tokens.text_strong)
                        .child(display_path),
                ),
        )
        .when(diff.truncated, |el| {
            el.child(
                div()
                    .flex_none()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(tokens.pill_bg)
                    .text_size(typo.xxs_size())
                    .text_color(tokens.warning)
                    .child(t("agentSession", "diffTruncated")),
            )
        })
        .child(
            ui::mono(div())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(typo.xxs_size())
                .child(div().text_color(ui::diff_add_text()).child(format!("+{}", diff.added_lines)))
                .child(div().text_color(ui::diff_del_text()).child(format!("−{}", diff.removed_lines))),
        )
        .when(!normalized.is_empty(), |el| {
            let patch_for_copy = normalized.clone();
            let cid = copy_id.clone();
            let view_copy = view.clone();
            el.child(
                div()
                    .id(SharedString::from(format!("diff-copy-btn-{cache_key}")))
                    .flex_none()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .opacity(if is_copied { 1.0 } else { 0.0 })
                    .group_hover(group_name.clone(), |s| s.opacity(1.0))
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(typo.xxs_size())
                    .text_color(if is_copied {
                        tokens.success
                    } else {
                        tokens.text_muted
                    })
                    .child(icon(
                        if is_copied { ICON_CHECK } else { ICON_COPY },
                        11.0,
                        if is_copied {
                            tokens.success
                        } else {
                            tokens.text_muted
                        },
                    ))
                    .child(if is_copied {
                        t("agentSession", "copied")
                    } else {
                        t("agentSession", "copyDiff")
                    })
                    .on_click(move |_, _window, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(ClipboardItem::new_string(patch_for_copy.clone()));
                        view_copy.update(cx, |this, cx| {
                            this.mark_message_copied(cid.clone(), cx);
                        });
                    }),
            )
        });

    let body = render_diff_body(cached_state, &normalized, tokens, typo);

    div()
        .id(SharedString::from(format!("inline-diff-card-{cache_key}")))
        .group(group_name)
        .w_full()
        .rounded(px(8.0))
        .overflow_hidden()
        .bg(tokens.code_bg)
        .border_1()
        .border_color(tokens.code_border)
        .flex()
        .flex_col()
        .child(header)
        .child(body)
        .into_any_element()
}

/// 渲染回合级多文件 diff 汇总卡（`N changed files +A −R`、`Partial diff`、>20 折叠 `Show N more`）。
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
    let show_all_key = format!("turn-diff-all:{seq}");
    let show_all = expanded.contains(&show_all_key);
    let total_files = agg.files.len();
    let visible_limit = if show_all {
        total_files
    } else {
        total_files.min(TURN_DIFF_VISIBLE_FILE_LIMIT)
    };
    let hidden_count = total_files.saturating_sub(visible_limit);

    let header = div()
        .w_full()
        .px(px(12.0))
        .py(px(7.0))
        .bg(tokens.code_header_bg)
        .border_b_1()
        .border_color(tokens.border_soft)
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(icon(ICON_DIFF, 13.0, tokens.accent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(typo.xs_size())
                .text_color(tokens.text_strong)
                .child(tr!(
                    "agentSession",
                    "changedFilesCount",
                    count = total_files
                )),
        )
        .when(agg.is_partial, |el| {
            el.child(
                div()
                    .flex_none()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(tokens.pill_bg)
                    .text_size(typo.xxs_size())
                    .text_color(tokens.warning)
                    .child(t("agentSession", "partialDiff")),
            )
        })
        .child(
            ui::mono(div())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(typo.xxs_size())
                .child(
                    div()
                        .text_color(ui::diff_add_text())
                        .child(format!("+{}", agg.total_added)),
                )
                .child(
                    div()
                        .text_color(ui::diff_del_text())
                        .child(format!("−{}", agg.total_removed)),
                ),
        );

    let rows_el = div()
        .w_full()
        .flex()
        .flex_col()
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
                    .w_full()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_t_1()
                    .border_color(tokens.border_soft)
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .text_size(typo.xxs_size())
                    .text_color(tokens.link)
                    .child(tr!(
                        "agentSession",
                        "showMoreFiles",
                        count = hidden_count
                    ))
                    .on_click(move |_, _window, cx| {
                        view_more.update(cx, |this, cx| this.toggle_expanded(&key, cx));
                    }),
            )
        });

    div()
        .w_full()
        .rounded(px(10.0))
        .overflow_hidden()
        .bg(tokens.card_bg)
        .border_1()
        .border_color(tokens.border_card)
        .flex()
        .flex_col()
        .child(header)
        .child(rows_el)
        .into_any_element()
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
    let row_expand_key = format!("turn-diff-file:{seq}:{fidx}");
    let is_open = expanded.contains(&row_expand_key);
    let (kind_icon, _, kind_color) = diff_change_visual(file.change_kind, tokens);
    let display_path = shorten_path(&file.file_path, cwd);
    let old_display = file.old_path.as_deref().map(|o| shorten_path(o, cwd));
    let copy_id = format!("diff-copy:{row_expand_key}");
    let is_copied = copied_msg_id == Some(copy_id.as_str());
    let group_name = SharedString::from(format!("tdf-grp-{seq}-{fidx}"));
    let open_path = resolve_file(cwd, &file.file_path);

    let toggle_key = row_expand_key.clone();
    let view_toggle = view.clone();

    div()
        .id(SharedString::from(format!("tdf-wrap-{seq}-{fidx}")))
        .group(group_name.clone())
        .w_full()
        .when(fidx > 0, |el| el.border_t_1().border_color(tokens.border_soft))
        .flex()
        .flex_col()
        .child(
            div()
                .id(SharedString::from(format!("tdf-row-{seq}-{fidx}")))
                .w_full()
                .px(px(12.0))
                .py(px(5.5))
                .cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg))
                .flex()
                .items_center()
                .gap(px(6.0))
                .on_click(move |_, _window, cx| {
                    view_toggle.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                })
                .child(icon(
                    if is_open {
                        ICON_CHEVRON_DOWN
                    } else {
                        ICON_CHEVRON_RIGHT
                    },
                    11.0,
                    tokens.text_muted,
                ))
                .child(icon(kind_icon, 12.0, kind_color))
                .when_some(old_display, |el, old_p| {
                    el.child(
                        ui::mono(div())
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_subtle)
                            .line_through()
                            .child(old_p),
                    )
                    .child(icon(ICON_ARROW_RIGHT, 10.0, tokens.text_subtle))
                })
                .child(
                    div()
                        .id(SharedString::from(format!("tdf-open-{seq}-{fidx}")))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .cursor_pointer()
                        .hover(move |s| s.underline())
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
                        .child(
                            ui::mono(div())
                                .truncate()
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_body)
                                .child(display_path),
                        ),
                )
                .when(file.truncated, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .text_size(typo.xxs_size())
                            .text_color(tokens.warning)
                            .child(t("agentSession", "diffTruncated")),
                    )
                })
                .when(!file.patch.is_empty(), |el| {
                    let patch_copy = file.patch.clone();
                    let cid = copy_id.clone();
                    let view_copy = view.clone();
                    el.child(
                        div()
                            .id(SharedString::from(format!("tdf-copy-{seq}-{fidx}")))
                            .flex_none()
                            .px(px(4.0))
                            .py(px(1.5))
                            .rounded(px(4.0))
                            .opacity(if is_copied { 1.0 } else { 0.0 })
                            .group_hover(group_name, |s| s.opacity(1.0))
                            .hover(move |s| s.bg(tokens.hover_bg))
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .text_size(typo.xxs_size())
                            .text_color(if is_copied {
                                tokens.success
                            } else {
                                tokens.text_muted
                            })
                            .child(icon(
                                if is_copied { ICON_CHECK } else { ICON_COPY },
                                10.5,
                                if is_copied {
                                    tokens.success
                                } else {
                                    tokens.text_muted
                                },
                            ))
                            .on_click(move |_, _window, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    patch_copy.clone(),
                                ));
                                view_copy.update(cx, |this, cx| {
                                    this.mark_message_copied(cid.clone(), cx);
                                });
                            }),
                    )
                })
                .child(
                    ui::mono(div())
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(typo.xxs_size())
                        .child(
                            div()
                                .text_color(ui::diff_add_text())
                                .child(format!("+{}", file.added_lines)),
                        )
                        .child(
                            div()
                                .text_color(ui::diff_del_text())
                                .child(format!("−{}", file.removed_lines)),
                        ),
                ),
        )
        .when(is_open, |el| {
            let cached = diff_cache.get(&row_expand_key).cloned();
            el.child(
                div()
                    .w_full()
                    .border_t_1()
                    .border_color(tokens.code_border)
                    .bg(tokens.code_bg)
                    .child(render_diff_body(cached, &file.patch, tokens, typo)),
            )
        })
        .into_any_element()
}

fn render_diff_body(
    cached_state: Option<(Entity<DiffState>, usize)>,
    raw_patch: &str,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    if let Some((state, line_count)) = cached_state {
        let height = ((line_count.clamp(2, 14) as f32) * 20.0 + 14.0).min(280.0);
        return div()
            .w_full()
            .h(px(height))
            .child(
                Diff::new(&state)
                    .header_visible(false)
                    .line_number(true)
                    .syntax_highlight(true)
                    .change_background(true),
            )
            .into_any_element();
    }

    // 补丁缺失或极简非标准格式时的安全回退视图
    let lines: Vec<&str> = raw_patch.lines().take(60).collect();
    div()
        .w_full()
        .max_h(px(240.0))
        .px(px(8.0))
        .py(px(6.0))
        .flex()
        .flex_col()
        .children(lines.into_iter().map(|line| {
            let (bg, fg) = if line.starts_with('+') && !line.starts_with("+++") {
                (ui::diff_add_bg(), ui::diff_add_text())
            } else if line.starts_with('-') && !line.starts_with("---") {
                (ui::diff_del_bg(), ui::diff_del_text())
            } else if line.starts_with("@@") {
                (tokens.pill_bg, tokens.accent)
            } else {
                (gpui::transparent_black(), tokens.text_muted)
            };
            ui::mono(div())
                .w_full()
                .px(px(4.0))
                .bg(bg)
                .text_size(typo.xxs_size())
                .text_color(fg)
                .child(line.to_string())
        }))
        .into_any_element()
}
