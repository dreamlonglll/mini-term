//! `AppStore` 的类型化变更事件在 GPUI 壳层的接线与护栏测试。
//!
//! [`StoreEvent`]、[`ConfigSection`] 与全部细粒度过滤谓词已下沉至
//! [`mt_service::store::events`]；这里原样再导出并保留：
//! - `EventEmitter<StoreEvent>` 实现与 [`StoreChanged::changed`] 收口；
//! - GPUI 静默事件派发单测与 `store里没有裸notify` 机械护栏。

use gpui::{Context, EventEmitter};

pub use mt_service::store::events::{ConfigSection, StoreEvent};

use super::AppStore;

impl EventEmitter<StoreEvent> for AppStore {}

/// store 内部「改完了」的唯一收口：先发类型化事件，再照旧 notify（静默事件不 notify，
/// 见 [`StoreEvent::is_silent`]）。
pub(super) trait StoreChanged {
    fn changed(&mut self, event: StoreEvent);
}

impl StoreChanged for Context<'_, AppStore> {
    fn changed(&mut self, event: StoreEvent) {
        self.emit(event);
        if !event.is_silent() {
            self.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 收口 [`StoreChanged::changed`]：静默事件照样 emit、不 notify；其余事件 emit + notify。
    #[gpui::test]
    fn changed对静默事件只发不通知(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        use std::cell::Cell;
        use std::rc::Rc;

        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        let notified = Rc::new(Cell::new(0usize));
        let emitted = Rc::new(Cell::new(0usize));
        let _subs = cx.update(|cx| {
            let (n, e) = (notified.clone(), emitted.clone());
            (
                cx.observe(&store, move |_, _| n.set(n.get() + 1)),
                cx.subscribe(&store, move |_, _: &StoreEvent, _| e.set(e.get() + 1)),
            )
        });
        for event in [StoreEvent::PaneTitleChanged, StoreEvent::PaneRenamed] {
            notified.set(0);
            emitted.set(0);
            cx.update(|cx| store.update(cx, |_, cx| cx.changed(event)));
            cx.run_until_parked();
            assert_eq!(emitted.get(), 1, "{event:?} 要 emit");
            assert_eq!(
                notified.get(),
                usize::from(!event.is_silent()),
                "{event:?} 的 notify 次数"
            );
        }
    }

    /// 「每一次 notify 都带着事件」的机械护栏：store 目录下除本文件外，
    /// 非注释行里不许出现裸 `cx.notify()` —— 一律走 [`StoreChanged::changed`]。
    #[test]
    fn store里没有裸notify() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/store");
        let mut sources: Vec<(String, String)> = std::fs::read_dir(&dir)
            .expect("读 store 目录")
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .filter(|path| path.file_name().is_some_and(|name| name != "events.rs"))
            .map(|path| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                let text = std::fs::read_to_string(&path).expect("读 store 源码");
                (name, text)
            })
            .collect();
        sources.sort();
        assert!(
            sources.len() >= 10,
            "store 目录下的源码没扫全:只找到 {} 个",
            sources.len()
        );
        for (name, text) in sources {
            for (no, line) in text.lines().enumerate() {
                let code = line.trim_start();
                if code.starts_with("//") {
                    continue;
                }
                assert!(
                    !code.contains("cx.notify()"),
                    "{name}:{} 有裸 notify,改用 `cx.changed(StoreEvent::…)`:{line}",
                    no + 1
                );
            }
        }
    }
}
