//! 上传 / 下载:查同名 → 有就问一次 → 传 → 报结果。
//!
//! 一次一件。面板收起、终端关掉也照样跑完、照样有结果提示;连接断了就跟着断。叫停时面板当场放手
//! (马上能传下一件),没传完的临时文件在后台清,清不掉才再说一声。

use std::cell::Cell;
use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, AsyncWindowContext, Context, PathPromptOptions, WeakEntity, Window};
use mt_remote::{FileConflictStrategy, FileOperationSummary, RemoteFileKind, TransferControl};

use super::SshFilesPanel;
use crate::i18n::{t, tr};
use crate::notify::ToastKind;
use crate::pane::toast_for_pty;
use crate::prompt::{show_alert, show_file_conflict_choice};
use crate::store::AppStore;

/// 这么久一个字节都没动,就算停住了。
const STALLED_AFTER: Duration = Duration::from_secs(3);
/// 速度按最近这么久算,隔这么久更新一次(快了数字跳得看不清)。
const SPEED_SPAN: Duration = Duration::from_secs(3);
const SPEED_STEP: Duration = Duration::from_millis(500);

/// 盯着一个只增不减的字节数:多快、停了多久。
pub(super) struct Meter {
    samples: VecDeque<(Instant, u64)>,
    bytes: u64,
    moved_at: Instant,
}

impl Meter {
    pub fn new(now: Instant) -> Self {
        Self {
            samples: VecDeque::from([(now, 0)]),
            bytes: 0,
            moved_at: now,
        }
    }

    pub fn sample(&mut self, bytes: u64, now: Instant) {
        if bytes > self.bytes {
            self.bytes = bytes;
            self.moved_at = now;
        }
        let last = self.samples.back().map(|(at, _)| *at);
        if last.is_none_or(|at| now - at >= SPEED_STEP) {
            self.samples.push_back((now, self.bytes));
        }
        while self.samples.len() > 2 && now - self.samples[1].0 >= SPEED_SPAN {
            self.samples.pop_front();
        }
    }

    /// 每秒多少字节;还没动起来为 `None`。
    pub fn speed(&self) -> Option<u64> {
        let ((from, before), (to, after)) = (self.samples.front()?, self.samples.back()?);
        let moved = after - before;
        (moved > 0).then(|| (moved as f64 / (*to - *from).as_secs_f64()) as u64)
    }

    /// 停住了:停了几秒。
    pub fn stalled(&self, now: Instant) -> Option<u64> {
        let idle = now - self.moved_at;
        (idle >= STALLED_AFTER).then_some(idle.as_secs())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    /// 正在查同名。
    Checking,
    /// 有同名的,等用户选。
    Asking,
    Moving,
}

/// 占着传输位的那一件。
pub(super) struct Transfer {
    id: u64,
    pub uploading: bool,
    pub stage: Stage,
    pub control: TransferControl,
    pub meter: Meter,
}

/// 一件传输要做的事,`Run` 是选好同名怎么办之后真正去传的那一步。
struct Job<Run> {
    uploading: bool,
    /// 传到了哪(结果提示里的一句话)。
    done: String,
    /// 远端哪个目录的内容会变:面板正停在那儿就重列一遍。
    changes: Option<String>,
    run: Run,
}

impl SshFilesPanel {
    pub(super) fn choose_upload(
        &mut self,
        directories: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.current_dir() else {
            return;
        };
        let title = if directories {
            "upload.chooseFolderTitle"
        } else {
            "upload.chooseFilesTitle"
        };
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: !directories,
            prompt: Some(t("fileTree", title).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = prompt.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.upload(target, paths, window, cx);
                });
            }
        })
        .detach();
    }

    /// 把本机文件 / 文件夹传进远端目录 `target`。
    pub(super) fn upload(
        &mut self,
        target: String,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let files = self.files.clone();
        let scan = files.upload_conflicts(&target, &paths);
        let job = Job {
            uploading: true,
            done: tr!("sshFiles", "uploaded", path = target),
            changes: Some(target.clone()),
            run: move |strategy, control: &TransferControl| {
                files.upload(&target, &paths, strategy, control)
            },
        };
        self.transfer(job, scan, window, cx);
    }

    pub(super) fn download_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let picked: Vec<_> = page
            .selection
            .rows()
            .filter_map(|row| page.listing.entries.get(row))
            .filter(|entry| entry.kind != RemoteFileKind::Other)
            .collect();
        if picked.is_empty() {
            return;
        }
        let paths: Vec<String> = picked.iter().map(|entry| entry.path.clone()).collect();
        // 有文件夹在内就说不准一共多少
        let total: Option<u64> = picked
            .iter()
            .map(|entry| entry.size.filter(|_| entry.kind == RemoteFileKind::File))
            .sum();
        let config = AppStore::global(cx).read(cx).config();
        let download_dir = match config.resolved_download_dir() {
            Ok(dir) => dir,
            Err(error) => {
                let title = t("fileTree", "download.directoryErrorTitle");
                let message = format!("{error:#}");
                window.defer(cx, move |window, cx| {
                    show_alert(title, message, window, cx);
                });
                return;
            }
        };
        let (scan_dir, scan_paths) = (download_dir.clone(), paths.clone());
        let scan = cx.background_executor().spawn(async move {
            let paths: Vec<PathBuf> = scan_paths.iter().map(PathBuf::from).collect();
            mt_remote::download_conflicts(&scan_dir, &paths)
        });
        let files = self.files.clone();
        let location = download_dir.display();
        let job = Job {
            uploading: false,
            done: tr!("fileTree", "operation.downloadLocation", path = location),
            changes: None,
            run: move |strategy, control: &TransferControl| {
                let skips = strategy == FileConflictStrategy::Skip;
                control.set_total(total.filter(|_| !skips));
                files.download(&paths, &download_dir, strategy, control)
            },
        };
        self.transfer(job, scan, window, cx);
    }

    /// 已有一件在传就提示一句,不动手。
    fn transfer<Scan, Run, Moving>(
        &mut self,
        job: Job<Run>,
        scan: Scan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        Scan: Future<Output = Result<Vec<String>, String>> + 'static,
        Run: FnOnce(FileConflictStrategy, &TransferControl) -> Moving + 'static,
        Moving: Future<Output = Result<FileOperationSummary, String>> + 'static,
    {
        if self.transfer.is_some() {
            let message = t("fileTree", "operation.busyMessage").to_string();
            toast_for_pty(self.pty_id, ToastKind::Info, message, cx);
            return;
        }
        self.transfers += 1;
        let ticket = Ticket {
            panel: cx.weak_entity(),
            pty_id: self.pty_id,
            id: self.transfers,
            control: TransferControl::default(),
        };
        self.transfer = Some(Transfer {
            id: ticket.id,
            uploading: job.uploading,
            stage: Stage::Checking,
            control: ticket.control.clone(),
            meter: Meter::new(Instant::now()),
        });
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let Job {
                    done, changes, run, ..
                } = job;
                let moved = async {
                    let conflicts = scan.await?;
                    // 查同名要问服务器,等的时候可能已经叫停了:别再弹出来问
                    if ticket.control.is_cancelled() {
                        return Ok(None);
                    }
                    let strategy = if conflicts.is_empty() {
                        FileConflictStrategy::KeepBoth
                    } else {
                        ticket.enter(Stage::Asking, cx);
                        match ask_about_conflicts(conflicts, cx).await {
                            Some(strategy) => strategy,
                            None => return Ok(None),
                        }
                    };
                    ticket.enter(Stage::Moving, cx);
                    run(strategy, &ticket.control).await.map(Some)
                }
                .await;
                let _ = cx.update(|window, cx| {
                    ticket.release(changes, window, cx);
                    ticket.report(moved, done, window, cx);
                });
            })
            .detach();
    }

    /// 叫停正在传的那一件。
    pub(super) fn cancel_transfer(&mut self, cx: &mut Context<Self>) {
        if let Some(transfer) = self.transfer.take() {
            transfer.control.cancel();
            self.ended_transfer = Some(transfer);
            cx.notify();
        }
    }
}

/// 一件传输自己带着走的东西。面板可能中途没了,也可能已经在传下一件。
struct Ticket {
    panel: WeakEntity<SshFilesPanel>,
    pty_id: u32,
    id: u64,
    control: TransferControl,
}

impl Ticket {
    fn enter(&self, stage: Stage, cx: &mut AsyncWindowContext) {
        let _ = self.panel.update(cx, |panel, cx| {
            if let Some(transfer) = panel.transfer.as_mut().filter(|t| t.id == self.id) {
                transfer.stage = stage;
                transfer.meter = Meter::new(Instant::now());
                cx.notify();
            }
        });
    }

    /// 让出传输位;动过远端的,面板正停在那儿就重列一遍。
    fn release(&self, changes: Option<String>, window: &mut Window, cx: &mut App) {
        let _ = self.panel.update(cx, |panel, cx| {
            if panel.transfer.as_ref().is_some_and(|t| t.id == self.id) {
                panel.ended_transfer = panel.transfer.take();
                cx.notify();
            }
            if changes.is_some() && panel.current_dir() == changes {
                panel.refresh(window, cx);
            }
        });
    }

    fn report(
        &self,
        moved: Result<Option<FileOperationSummary>, String>,
        done: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cancelled = self.control.is_cancelled();
        let summary = match moved {
            Ok(Some(summary)) => summary,
            Ok(None) => return,
            Err(_) if cancelled => return,
            Err(error) => {
                let message = tr!("fileTree", "operation.failedMessage", error = error);
                toast_for_pty(self.pty_id, ToastKind::Error, message, cx);
                return;
            }
        };
        if cancelled {
            // 条子当场就收了,什么都没留下就不必再说
            if summary.completed > 0 || !summary.warnings.is_empty() {
                let mut lines = vec![tr!("sshFiles", "cancelled", count = summary.completed)];
                lines.extend(summary.warnings);
                toast_for_pty(self.pty_id, ToastKind::Info, lines.join("\n"), cx);
            }
            return;
        }
        let details = crate::file_tree::operation_summary(&summary).unwrap_or_default();
        if summary.failed == 0 && summary.warnings.is_empty() {
            let message = format!("{done}\n{details}");
            toast_for_pty(self.pty_id, ToastKind::Info, message, cx);
        } else {
            let title = t("fileTree", "operation.completeTitle");
            show_alert(title, format!("{details}\n\n{done}"), window, cx);
        }
    }
}

/// 问一次同名怎么办。取消(连同点遮罩、Esc、窗口没了)为 `None`。
async fn ask_about_conflicts(
    conflicts: Vec<String>,
    cx: &mut AsyncWindowContext,
) -> Option<FileConflictStrategy> {
    let (answer, answered) = futures::channel::oneshot::channel();
    let answer = Rc::new(Cell::new(Some(answer)));
    let dismissed = answer.clone();
    cx.update(|window, cx| {
        show_file_conflict_choice(
            conflicts,
            move |strategy, _, _| {
                if let Some(answer) = answer.take() {
                    let _ = answer.send(strategy);
                }
            },
            move |_, _| drop(dismissed.take()),
            window,
            cx,
        );
    })
    .ok()?;
    answered.await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 速度按最近几秒算_停住了说停了多久() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut meter = Meter::new(start);
        meter.sample(0, at(100));
        assert_eq!((meter.speed(), meter.stalled(at(100))), (None, None));

        // 头 4 秒每秒 1000 字节,之后每秒 100
        for ms in (100..=4000).step_by(100) {
            meter.sample(ms, at(ms));
        }
        assert_eq!(meter.speed(), Some(1000));
        for step in 1..=60 {
            meter.sample(4000 + step * 10, at(4000 + step * 100));
        }
        assert_eq!(meter.speed(), Some(100), "早先的快不算进来");
        assert_eq!(meter.stalled(at(10_000)), None);

        for ms in (10_100..=15_000).step_by(100) {
            meter.sample(4600, at(ms));
        }
        assert_eq!(meter.stalled(at(15_000)), Some(5));
        assert_eq!(meter.speed(), None);
        meter.sample(4601, at(15_100));
        assert_eq!(meter.stalled(at(15_100)), None);
    }
}
