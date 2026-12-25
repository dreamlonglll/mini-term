//! 面板的视图测试:真的画出来,用鼠标键盘事件驱动。不联网:连接的主机名是空的(列目录马上报错),或者
//! 指向本机一个只收不答的端口(模拟网络卡死);要看的内容直接塞进面板。

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    VisualTestContext, div, px,
};
use mt_app_core::ai::AiBridge;
use mt_config::SshConnection;
use mt_remote::{RemoteFileKind, RemoteFileListing};
use mt_service::terminal_session::{SessionConfig, SessionStart, TerminalSession};
use mt_ui::{DwellConfig, TerminalStyle, TerminalTheme};

use super::*;
use crate::pane::TerminalPane;

const PTY: u32 = 7701;

fn files(host: &str, port: u16) -> TerminalFiles {
    TerminalFiles::on_pool(SshConnection {
        id: "c".into(),
        name: "测试机".into(),
        host: host.into(),
        port,
        user: "u".into(),
        password: Some("pw".into()),
        identity_file: None,
        group: None,
        use_system_ssh: false,
        extra: Default::default(),
    })
}

fn listing(path: &str, entries: &[(&str, RemoteFileKind, Option<u64>)]) -> RemoteFileListing {
    RemoteFileListing {
        path: path.into(),
        parent: (path != "/").then(|| "/".to_string()),
        entries: entries
            .iter()
            .map(|(name, kind, size)| RemoteFileEntry {
                name: name.to_string(),
                path: format!("{}/{name}", path.trim_end_matches('/')),
                kind: *kind,
                is_symlink: false,
                size: *size,
                mtime_secs: Some(1_700_000_000),
            })
            .collect(),
    }
}

/// 终端视图的宿主:照终端分组的样子,外层点一下会抢焦点(这里只计数)。
struct Host {
    pane: Entity<TerminalPane>,
    /// 切到别的页签去了,终端没人画。
    hidden: bool,
    outer_clicks: usize,
}

impl gpui::Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("host")
            .size_full()
            .on_click(cx.listener(|this, _, _, _| this.outer_clicks += 1))
            .children((!self.hidden).then(|| self.pane.clone()))
    }
}

struct Rig {
    session: Arc<TerminalSession>,
    pane: Entity<TerminalPane>,
    host: Entity<Host>,
    /// 丢掉它,卡在「启动中」的本地终端就收场。
    _release: std::sync::mpsc::Sender<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.session.shutdown();
    }
}

/// 一个停在「启动中」的本地终端(不起进程),画在窗口里。
fn open(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(crate::toast::init);
    cx.update(crate::menu::init);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store, cx));
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (session, _events) = TerminalSession::start(SessionConfig {
        pty_id: PTY,
        start: SessionStart::Pty(Box::new(move || {
            let _ = released.recv();
            Err("test: launch released".into())
        })),
        user_env: Vec::new(),
        scrollback: 100,
        remote: false,
        palette: Default::default(),
        osc52_write: false,
        osc52_read: false,
        ai: AiBridge::for_git_test(std::env::temp_dir()),
    });
    let for_pane = session.clone();
    let (host, cx) = cx.add_window_view(|_, cx| {
        let pane = cx.new(|cx| {
            TerminalPane::attach(
                for_pane,
                TerminalStyle::default(),
                TerminalTheme::default(),
                DwellConfig::from_secs(1.0),
                cx,
            )
        });
        Host {
            pane,
            hidden: false,
            outer_clicks: 0,
        }
    });
    let pane = host.read_with(cx, |host, _| host.pane.clone());
    let rig = Rig {
        session,
        pane,
        host,
        _release: release,
    };
    draw(cx);
    (rig, cx)
}

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        cx.run_until_parked();
    }
}

/// 连上(`link` 是第几条连接)/ 断开,画一帧,停在动画刚开始的样子。
fn relink(rig: &Rig, link: Option<(u64, TerminalFiles)>, cx: &mut VisualTestContext) {
    rig.pane.update(cx, |pane, cx| {
        pane.files_dock().faked = link;
        pane.on_ssh_link_changed(cx);
    });
    draw(cx);
}

/// 等动画走完再画(动画按真实时钟走)。
fn settle(cx: &mut VisualTestContext) {
    std::thread::sleep(mt_ui::motion::DRAWER_IN.duration + Duration::from_millis(20));
    draw(cx);
}

/// 等面板手上的列目录有个结果。
fn listed(panel: &Entity<SshFilesPanel>, cx: &mut VisualTestContext) {
    for _ in 0..1000 {
        cx.run_until_parked();
        if panel.read_with(cx, |panel, _| panel.loading.is_none()) {
            draw(cx);
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("一直没有结果");
}

fn connect(rig: &Rig, link: Option<u64>, cx: &mut VisualTestContext) {
    relink(rig, link.map(|id| (id, files("", 22))), cx);
    settle(cx);
    if link.is_some() {
        let panel = panel(rig, cx);
        listed(&panel, cx);
    }
}

/// 连上一台只收不答的「服务器」。返回的监听器活着,那边就一直卡着。
fn connect_stuck(rig: &Rig, cx: &mut VisualTestContext) -> std::net::TcpListener {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    relink(rig, Some((1, files("127.0.0.1", port))), cx);
    settle(cx);
    listener
}

/// 过了「先不吭声」的那一小会儿,画出来。
fn past_quiet(cx: &mut VisualTestContext) {
    std::thread::sleep(Duration::from_millis(160));
    cx.executor().advance_clock(Duration::from_millis(160));
    draw(cx);
}

fn panel(rig: &Rig, cx: &mut VisualTestContext) -> Entity<SshFilesPanel> {
    rig.pane
        .update(cx, |pane, _| pane.files_dock().panel_for_test())
        .expect("面板开着")
}

/// 当作服务器答复了这么一页。
fn show(panel: &Entity<SshFilesPanel>, listing: RemoteFileListing, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.loading = None;
            panel.show_listing(listing, None, 0.0, window, cx);
            cx.notify();
        });
    });
    draw(cx);
    // 头一页是把「正在读取」推走换上来的,等它停稳
    std::thread::sleep(PANEL_SWAP.duration + Duration::from_millis(20));
    draw(cx);
}

fn columns(rig: &Rig) -> usize {
    rig.session.emulator().term_size().columns
}

fn picked(panel: &Entity<SshFilesPanel>, cx: &mut VisualTestContext) -> Vec<usize> {
    panel.read_with(cx, |panel, _| {
        let page = panel.page.as_ref().unwrap();
        page.selection.rows().collect()
    })
}

fn click_row(name: &'static str, modifiers: Modifiers, cx: &mut VisualTestContext) {
    let row = cx.debug_bounds(name).expect(name);
    cx.simulate_click(row.center(), modifiers);
    draw(cx);
}

#[gpui::test]
fn 连上出现_断开收起_终端宽度回到原样(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    let full = rig.session.emulator().term_size();
    assert!(cx.debug_bounds("ssh-files-panel").is_none());

    connect(&rig, Some(1), cx);
    let docked = cx.debug_bounds("ssh-files-panel").expect("连上就出现");
    let host = cx.debug_bounds("ssh-files-divider").unwrap();
    assert!(host.left() < docked.left() + px(5.0));
    assert!(columns(&rig) < full.columns, "终端让出了右边");
    // 告诉会话的「面板收起后」尺寸,与面板真的收起后终端算出来的一格不差
    let undocked = Some((full.screen_lines as u16, full.columns as u16));
    assert!(
        !rig.session.set_undocked_size(undocked),
        "已经是这个值,再设一遍等于没变"
    );

    // × 只收这一次连接的
    let close = cx.debug_bounds("ssh-files-close").unwrap();
    cx.simulate_click(close.center(), Modifiers::none());
    settle(cx);
    assert!(cx.debug_bounds("ssh-files-panel").is_none());
    assert_eq!(rig.session.emulator().term_size(), full);
    assert!(!rig.session.set_undocked_size(None), "面板收了就撤掉");
    connect(&rig, Some(2), cx);
    assert!(
        cx.debug_bounds("ssh-files-panel").is_some(),
        "下一次照常出现"
    );

    connect(&rig, None, cx);
    assert!(cx.debug_bounds("ssh-files-panel").is_none());
    assert_eq!(rig.session.emulator().term_size(), full);
}

/// 整块滑进滑出:终端的宽度只在头一帧变,往外滑的面板不接鼠标,半路又打开就掉头。
#[gpui::test]
fn 滑进滑出时终端只重排一次(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    let full = columns(&rig);
    relink(&rig, Some((1, files("", 22))), cx);
    let narrowed = columns(&rig);
    assert!(narrowed < full, "头一帧就让出位置");
    let entering = cx.debug_bounds("ssh-files-panel").unwrap();
    settle(cx);
    let docked = cx.debug_bounds("ssh-files-panel").unwrap();
    assert_eq!(columns(&rig), narrowed);
    assert!(entering.left() > docked.left() && entering.size == docked.size);

    let toggle = |open: bool, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            rig.pane
                .update(cx, |pane, cx| pane.set_files_open(open, window, cx));
        });
        draw(cx);
    };
    toggle(false, cx);
    assert_eq!(columns(&rig), full, "收起的头一帧就拿回位置");
    std::thread::sleep(Duration::from_millis(60));
    draw(cx);
    let leaving = cx.debug_bounds("ssh-files-panel").expect("还在往外滑");
    assert!(leaving.left() > docked.left());
    rig.pane.read_with(cx, |pane, cx| {
        assert!(!pane.over_files_panel(leaving.center(), cx));
    });
    let before = panel(&rig, cx);
    toggle(true, cx);
    let back = cx.debug_bounds("ssh-files-panel").unwrap();
    assert!(back.left() <= leaving.left(), "从半路掉头,不从头再来");
    settle(cx);
    assert_eq!(cx.debug_bounds("ssh-files-panel").unwrap(), docked);
    assert_eq!(before, panel(&rig, cx), "还是那个面板,浏览到哪不丢");

    // 终端不在屏幕上时断开的:切回来直接收好,不补播
    let hide = |hidden: bool, cx: &mut VisualTestContext| {
        rig.host.update(cx, |host, cx| {
            host.hidden = hidden;
            cx.notify();
        });
        draw(cx);
    };
    hide(true, cx);
    relink(&rig, None, cx);
    std::thread::sleep(Duration::from_millis(520));
    hide(false, cx);
    assert!(cx.debug_bounds("ssh-files-panel").is_none());

    // 终端先因为别的重画了、「连上了」的消息还没到:照常滑进来
    rig.pane.update(cx, |pane, cx| {
        pane.files_dock().faked = Some((2, files("", 22)));
        cx.notify();
    });
    draw(cx);
    let entering = cx.debug_bounds("ssh-files-panel").unwrap();
    assert!(entering.left() > docked.left());
}

#[gpui::test]
fn 断开后重连回到原来的目录(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    connect(&rig, Some(1), cx);
    let old = panel(&rig, cx);
    show(&old, listing("/srv/www", &[]), cx);
    connect(&rig, None, cx);
    let _stuck = connect_stuck(&rig, cx);
    panel(&rig, cx).read_with(cx, |panel, _| {
        let (request, _) = panel.loading.as_ref().expect("正在列");
        assert_eq!(request.path, "/srv/www");
    });
}

#[gpui::test]
fn 拖分隔条改宽度(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    connect(&rig, Some(1), cx);
    let before = cx.debug_bounds("ssh-files-panel").unwrap();
    let columns_before = columns(&rig);
    let start = cx.debug_bounds("ssh-files-divider").unwrap().center();
    let end = start - gpui::point(px(80.0), px(0.0));
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start - gpui::point(px(10.0), px(0.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    draw(cx);
    let after = cx.debug_bounds("ssh-files-panel").unwrap();
    let grown = f32::from(after.size.width - before.size.width);
    assert!((grown - 80.0).abs() <= 2.0, "宽了 {grown}");
    assert!(columns(&rig) < columns_before);
    assert_eq!(after.right(), before.right());
}

#[gpui::test]
fn 点选键盘与外层互不相扰(cx: &mut TestAppContext) {
    use RemoteFileKind::{Directory, File, Other};
    let (rig, cx) = open(cx);
    connect(&rig, Some(1), cx);
    let panel = panel(&rig, cx);
    panel.read_with(cx, |panel, _| {
        assert!(panel.page.is_none());
        assert!(panel.failure.is_some(), "列不出来要说原因");
    });
    show(
        &panel,
        listing(
            "/srv",
            &[
                ("www", Directory, None),
                ("a.log", File, Some(12)),
                ("b.log", File, Some(3 << 30)),
                ("pipe", Other, None),
            ],
        ),
        cx,
    );
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.path_input.read(cx).value().as_ref(), "/srv");
    });

    click_row("ssh-files-row:a.log", Modifiers::none(), cx);
    assert_eq!(picked(&panel, cx), [1]);
    click_row("ssh-files-row:pipe", Modifiers::shift(), cx);
    assert_eq!(picked(&panel, cx), [1, 2, 3]);
    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    click_row("ssh-files-row:b.log", secondary, cx);
    assert_eq!(picked(&panel, cx), [1, 3]);
    rig.host.read_with(cx, |host, _| {
        assert_eq!(host.outer_clicks, 0, "点面板不许落到外层(会抢走键盘)");
    });

    // 键盘归列表:↑ 走一行,刷新后跟着文件走
    cx.simulate_keystrokes("up");
    assert_eq!(picked(&panel, cx), [1]);
    show(
        &panel,
        listing(
            "/srv",
            &[
                ("www", Directory, None),
                ("0.log", File, Some(1)),
                ("a.log", File, Some(12)),
            ],
        ),
        cx,
    );
    assert_eq!(picked(&panel, cx), [2]);
    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(picked(&panel, cx), [0, 1, 2]);

    // 换了目录:选中不带过去
    show(&panel, listing("/", &[("srv", Directory, None)]), cx);
    assert!(picked(&panel, cx).is_empty());
}

#[gpui::test]
fn 超过上限的文件不取_目录双击进去(cx: &mut TestAppContext) {
    use RemoteFileKind::{Directory, File};
    let (rig, cx) = open(cx);
    connect(&rig, Some(1), cx);
    let panel = panel(&rig, cx);
    show(
        &panel,
        listing(
            "/srv",
            &[("www", Directory, None), ("huge.log", File, Some(3 << 30))],
        ),
        cx,
    );
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.activate(1, true, window, cx);
            assert!(panel.previewing.is_none(), "太大就不去取");
            panel.activate(0, true, window, cx);
            assert!(panel.loading.is_some());
        });
    });
    listed(&panel, cx);
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.current_dir().as_deref(), Some("/srv"), "留在原地");
        assert!(panel.failure.is_some());
    });
    assert!(cx.debug_bounds("ssh-files-again").is_some(), "能重试");
}

/// 网络卡死:头一会儿不吭声,之后在发起的那一行转圈、给「取消」;等着的时候照样能选能走,又点一遍不从
/// 头来,取消了就当没点过。
#[gpui::test]
fn 服务器不应答时能取消(cx: &mut TestAppContext) {
    use RemoteFileKind::{Directory, File};
    let (rig, cx) = open(cx);
    let _stuck = connect_stuck(&rig, cx);
    let panel = panel(&rig, cx);
    show(
        &panel,
        listing("/srv", &[("www", Directory, None), ("a", File, Some(1))]),
        cx,
    );
    let visible = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, _| {
            let loading = panel.loading.as_ref().map(|(_, waiting)| waiting);
            let previewing = panel.previewing.as_ref().map(|p| &p.waiting);
            loading.or(previewing).expect("正等着").visible()
        })
    };
    let double_click = |row: &'static str, cx: &mut VisualTestContext| {
        let position = cx.debug_bounds(row).expect(row).center();
        cx.simulate_event(gpui::MouseDownEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
            click_count: 2,
        });
    };
    double_click("ssh-files-row:www", cx);
    assert!(!visible(cx), "先不吭声");
    past_quiet(cx);
    double_click("ssh-files-row:www", cx);
    assert!(visible(cx), "又点一遍接着等");
    let stop = cx.debug_bounds("ssh-files-stop").expect("等久了给取消");
    click_row("ssh-files-row:a", Modifiers::none(), cx);
    assert_eq!(picked(&panel, cx), [1], "等着的时候照样能选");
    cx.simulate_click(stop.center(), Modifiers::none());
    draw(cx);
    assert!(panel.read_with(cx, |panel, _| panel.loading.is_none()));
    assert!(cx.debug_bounds("ssh-files-stop").is_none());

    // 预览也一样,Esc 同样丢下
    double_click("ssh-files-row:a", cx);
    past_quiet(cx);
    double_click("ssh-files-row:a", cx);
    assert!(visible(cx), "又点一遍接着取");
    cx.simulate_keystrokes("escape");
    double_click("ssh-files-row:www", cx);
    cx.simulate_keystrokes("escape");
    panel.read_with(cx, |panel, _| {
        assert!(panel.previewing.is_none() && panel.loading.is_none());
        assert!(panel.failure.is_none());
        assert_eq!(panel.current_dir().as_deref(), Some("/srv"));
    });
}

/// 去过的目录立刻摆上来(连同选中谁),再去核对。鼠标点的推着换,键盘瞬切。
#[gpui::test]
fn 回到去过的目录不用等服务器(cx: &mut TestAppContext) {
    use RemoteFileKind::Directory;
    let (rig, cx) = open(cx);
    let _stuck = connect_stuck(&rig, cx);
    let panel = panel(&rig, cx);
    show(&panel, listing("/", &[("etc", Directory, None)]), cx);
    show(&panel, listing("/srv", &[]), cx);
    let parent = |by_mouse: bool, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| panel.open_parent(by_mouse, window, cx));
        });
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.current_dir().as_deref(), Some("/"));
            assert_eq!(panel.path_input.read(cx).value().as_ref(), "/");
            assert!(panel.loading.is_some(), "接着核对");
            panel.swap.in_flight()
        })
    };
    assert!(parent(true, cx), "点「上一级」:推过去");
    draw(cx);
    settle(cx);
    assert!(panel.read_with(cx, |panel, _| panel.leaving.is_none()));

    show(&panel, listing("/srv", &[]), cx);
    assert!(!parent(false, cx), "键盘:瞬切");

    // 核对的结果迟迟才来,那时用户正在路径框里打字:别冲掉
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.path_input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.set_value("/var/lo", window, cx);
            });
        });
    });
    show(&panel, listing("/srv", &[]), cx);
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.path_input.read(cx).value().as_ref(), "/var/lo");
    });
}

/// 传输条在传的时候展开;叫停当场放手,马上能传下一件。
#[gpui::test]
fn 传输卡住时叫停当场放手(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    let _stuck = connect_stuck(&rig, cx);
    let panel = panel(&rig, cx);
    show(&panel, listing("/srv", &[]), cx);
    let upload = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.upload("/srv".into(), vec!["a.txt".into()], window, cx);
            });
        });
        draw(cx);
        settle(cx);
    };
    upload(cx);
    assert!(cx.debug_bounds("ssh-files-transfer").is_some());
    let control = panel.read_with(cx, |panel, _| {
        panel.transfer.as_ref().unwrap().control.clone()
    });
    let cancel = cx.debug_bounds("ssh-files-transfer-cancel").unwrap();
    cx.simulate_click(cancel.center(), Modifiers::none());
    draw(cx);
    assert!(control.is_cancelled());
    assert!(panel.read_with(cx, |panel, _| panel.transfer.is_none()));
    settle(cx);
    assert!(
        cx.debug_bounds("ssh-files-transfer").is_none(),
        "条子收起来"
    );
    upload(cx);
    assert!(panel.read_with(cx, |panel, _| panel.transfer.is_some()));
}

/// 还在查同名时叫停:查完发现有同名的也不再问。
#[gpui::test]
fn 查同名时叫停就不再问(cx: &mut TestAppContext) {
    use crate::prompt::{close_guarded, is_open, kind::FILE_CONFLICT};
    let (rig, cx) = open(cx);
    let _stuck = connect_stuck(&rig, cx);
    let panel = panel(&rig, cx);
    let entries = [("a.log", RemoteFileKind::File, Some(12))];
    show(&panel, listing("/srv", &entries), cx);
    click_row("ssh-files-row:a.log", Modifiers::none(), cx);

    let downloads = std::env::temp_dir().join(format!("mt-ssh-files-{}", std::process::id()));
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("a.log"), "old").unwrap();
    let dir = downloads.display().to_string();
    cx.update(|_, cx| {
        AppStore::global(cx).update(cx, |store, cx| {
            store.patch_config(|config| config.download_dir = Some(dir), cx);
        });
    });
    let asked = |cancel: bool, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.download_selected(window, cx);
                if cancel {
                    panel.cancel_transfer(cx);
                }
            });
        });
        cx.run_until_parked();
        is_open(FILE_CONFLICT)
    };
    assert!(!asked(true, cx), "叫停了就别再问");
    assert!(asked(false, cx), "没叫停的照问");
    cx.update(|window, cx| close_guarded(FILE_CONFLICT, window, cx));
    std::fs::remove_dir_all(&downloads).unwrap();
}

#[gpui::test]
fn 外部文件拖进面板是上传不是插路径(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx);
    connect(&rig, Some(1), cx);
    let panel = panel(&rig, cx);
    show(&panel, listing("/srv", &[]), cx);
    let inside = cx.debug_bounds("ssh-files-panel").unwrap().center();
    rig.pane.read_with(cx, |pane, cx| {
        assert!(pane.over_files_panel(inside, cx));
        assert!(!pane.over_files_panel(gpui::point(px(20.0), px(60.0)), cx));
    });

    let started = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = started.clone();
    let _watch = cx.update(|_, cx| {
        cx.observe(&panel, move |panel, cx| {
            if panel.read(cx).transfer.is_some() {
                seen.set(true);
            }
        })
    });
    let file = std::env::temp_dir().join("mt-ssh-files-drop.txt");
    cx.simulate_event(gpui::FileDropEvent::Entered {
        position: inside,
        paths: gpui::ExternalPaths([file].into_iter().collect()),
    });
    cx.simulate_event(gpui::FileDropEvent::Pending { position: inside });
    draw(cx);
    panel.read_with(cx, |panel, _| assert!(panel.drop_over, "亮起上传提示"));
    cx.simulate_event(gpui::FileDropEvent::Submit { position: inside });
    cx.run_until_parked();
    assert!(started.get(), "松手就开始上传");
    for _ in 0..1000 {
        cx.run_until_parked();
        if panel.read_with(cx, |panel, _| panel.transfer.is_none()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panel.read_with(cx, |panel, _| {
        assert!(!panel.drop_over);
        assert!(panel.transfer.is_none(), "没连上也要让出传输位");
    });
}
