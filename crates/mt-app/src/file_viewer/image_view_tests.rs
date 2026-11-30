use gpui::{Bounds, Modifiers, point, px, size};

use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

fn viewport(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds {
        origin: point(px(x), px(y)),
        size: size(px(w), px(h)),
    }
}

/// 一张已量到视口的图:视口 800×600,左上角在窗口 (100, 50)。
fn view_with(natural: Size<f32>) -> ImageView {
    let mut view = ImageView::default();
    view.sync_image(natural);
    view.set_viewport(viewport(100.0, 50.0, 800.0, 600.0));
    view
}

#[test]
fn 首次取到图按原始尺寸居中() {
    let mut view = ImageView::default();
    assert!(!view.shows_controls(), "还没取到图不出控件");
    view.sync_image(size(320.0, 200.0));
    assert!(view.shows_controls());
    assert!(close(view.zoom(), 1.0));
    assert_eq!(view.pan(), point(0.0, 0.0));
    assert!(view.is_actual() && !view.is_fitted());
    // 首帧还没量到视口:不起拖
    assert!(!view.pannable());
    // 量到视口:小图不动,画面不变就不必排下一帧
    assert!(!view.set_viewport(viewport(0.0, 0.0, 800.0, 600.0)));
    assert!(!view.pannable());
}

#[test]
fn 解码失败收起控件_重新取到后恢复且保留倍率() {
    let mut view = view_with(size(2000.0, 1500.0));
    assert!(view.zoom_to(2.0, None));
    view.mark_unavailable();
    assert!(!view.shows_controls());
    view.sync_image(size(2000.0, 1500.0));
    assert!(view.shows_controls());
    assert!(close(view.zoom(), 2.0), "同一张图重新取到不重置倍率");
}

#[test]
fn 图片尺寸变了_适应窗口的重新适应_手动倍率的保持() {
    let mut fitted = view_with(size(1600.0, 1200.0));
    assert!(fitted.fit());
    fitted.sync_image(size(400.0, 300.0));
    assert!(fitted.is_fitted());
    // 可用区 752×552,400×300 → 1.84
    assert!(close(fitted.zoom(), 552.0 / 300.0));

    let mut manual = view_with(size(1600.0, 1200.0));
    assert!(manual.zoom_to(0.5, None));
    manual.sync_image(size(400.0, 300.0));
    assert!(close(manual.zoom(), 0.5));
}

#[test]
fn 适应窗口扣掉留白且随视口重算() {
    let mut view = view_with(size(1600.0, 1200.0));
    assert!(view.fit());
    assert!(view.is_fitted() && !view.is_actual());
    // 可用区 (800-48)×(600-48) = 752×552:高是瓶颈
    assert!(close(view.zoom(), 552.0 / 1200.0));
    assert_eq!(view.pan(), point(0.0, 0.0));
    // 视口变了:倍率跟着变,要排下一帧
    assert!(view.set_viewport(viewport(100.0, 50.0, 1000.0, 1248.0)));
    assert!(close(view.zoom(), 952.0 / 1600.0));
    // 只挪位置不改尺寸:画面不变
    assert!(!view.set_viewport(viewport(0.0, 0.0, 1000.0, 1248.0)));
}

#[test]
fn 适应窗口会把小图放大() {
    let mut view = view_with(size(16.0, 16.0));
    assert!(view.fit());
    assert!(close(view.zoom(), 552.0 / 16.0));
    // 上限随 fit 放宽:能停在 34.5× 而不被夹回 32×
    assert!(view.zoom() > MAX_ZOOM);
}

#[test]
fn 双击在原始大小与适应窗口之间切换() {
    let mut view = view_with(size(1600.0, 1200.0));
    assert!(view.is_actual());
    assert!(view.toggle_actual_fit(None));
    assert!(view.is_fitted());
    assert!(view.toggle_actual_fit(None));
    assert!(view.is_actual());
    // 任意倍率双击回原始大小
    assert!(view.zoom_to(3.0, None));
    assert!(view.toggle_actual_fit(None));
    assert!(view.is_actual());
}

#[test]
fn 恰好等于一的适应窗口点原始大小也要灭掉适应高亮() {
    // 可用区 752×552,图正好 752×552 → fit = 1
    let mut view = view_with(size(752.0, 552.0));
    assert!(view.fit());
    assert!(close(view.zoom(), 1.0) && view.is_fitted() && !view.is_actual());
    assert!(view.actual_size(None), "倍率没变,但「适应窗口」要清掉");
    assert!(view.is_actual() && !view.is_fitted());
}

#[test]
fn 大图在原始尺寸下拖得动且边缘不离开视口() {
    let mut view = view_with(size(2000.0, 400.0));
    // 宽比视口大、高比视口小
    assert!(view.pannable());
    assert!(view.begin_drag(point(px(500.0), px(300.0))));
    assert!(view.dragging());
    // 往右拖 300、往下拖 100:横向挪,纵向居中拖不动
    assert!(view.drag_to(point(px(800.0), px(400.0)), true));
    assert_eq!(view.pan(), point(300.0, 0.0));
    // 拖过头:夹在 (2000-800)/2 = 600
    view.drag_to(point(px(2000.0), px(400.0)), true);
    assert_eq!(view.pan(), point(600.0, 0.0));
    // 在窗口外松开了左键(移动事件里已不在按着):就地收尾
    assert!(view.drag_to(point(px(0.0), px(0.0)), false));
    assert!(!view.dragging());
    assert_eq!(view.pan(), point(600.0, 0.0));
}

#[test]
fn 小图按下不起拖() {
    let mut view = view_with(size(200.0, 100.0));
    assert!(!view.begin_drag(point(px(300.0), px(300.0))));
    assert!(!view.dragging());
    assert!(!view.pan_by(point(50.0, 50.0)), "居中的轴平移无效");
}

#[test]
fn 围绕光标缩放_光标下的图点不动() {
    let mut view = view_with(size(4000.0, 3000.0));
    // 光标在窗口 (300, 200) = 视口里 (200, 150) = 相对视口中心 (-200, -150)
    let cursor = point(px(300.0), px(200.0));
    let c = point(-200.0, -150.0);
    let before_zoom = view.zoom();
    let before_pan = view.pan();
    // 光标下的图点(相对图中心、原始尺寸坐标)
    let on_image = point(
        (c.x - before_pan.x) / before_zoom,
        (c.y - before_pan.y) / before_zoom,
    );
    assert!(view.zoom_to(2.0, Some(cursor)));
    let after = point(
        view.pan().x + on_image.x * view.zoom(),
        view.pan().y + on_image.y * view.zoom(),
    );
    assert!(close(after.x, c.x) && close(after.y, c.y));
}

#[test]
fn 缩放夹在上下限之内() {
    let mut view = view_with(size(800.0, 600.0));
    view.zoom_to(1000.0, None);
    assert!(close(view.zoom(), MAX_ZOOM));
    assert!(!view.can_zoom(true));
    view.zoom_to(0.0001, None);
    // fit = 552/600 = 0.92 > 0.1:下限就是 0.1
    assert!(close(view.zoom(), MIN_ZOOM));
    assert!(!view.can_zoom(false));
    assert!(!view.zoom_to(f32::NAN, None));
}

#[test]
fn 档位跳转() {
    assert!(close(step_zoom(1.0, true), 1.25));
    assert!(close(step_zoom(1.0, false), 0.75));
    // 不在档位上:跳到相邻那一档
    assert!(close(step_zoom(0.8, true), 1.0));
    assert!(close(step_zoom(0.8, false), 0.75));
    // 滚轮留下的近似值当作就在档位上
    assert!(close(step_zoom(0.9999, true), 1.25));
    assert!(close(step_zoom(1.0001, false), 0.75));
    // 档位之外按 ZOOM_STEP 乘除
    assert!(close(step_zoom(32.0, true), 32.0 * ZOOM_STEP));
    assert!(close(step_zoom(0.1, false), 0.1 / ZOOM_STEP));
}

#[test]
fn 位移夹取() {
    // 小图:居中
    assert_eq!(
        clamp_pan(point(99.0, -99.0), size(100.0, 100.0), size(800.0, 600.0)),
        point(0.0, 0.0)
    );
    // 大图:夹在 ±(图-视口)/2
    assert_eq!(
        clamp_pan(
            point(9999.0, -9999.0),
            size(2000.0, 1000.0),
            size(800.0, 600.0)
        ),
        point(600.0, -200.0)
    );
    assert_eq!(
        clamp_pan(
            point(-100.0, 50.0),
            size(2000.0, 1000.0),
            size(800.0, 600.0)
        ),
        point(-100.0, 50.0)
    );
}

#[test]
fn 滚动意图() {
    // 鼠标滚轮竖向:缩放,向上放大
    match scroll_intent(point(0.0, 60.0), false, false) {
        ScrollIntent::Zoom(f) => assert!(close(f, ZOOM_STEP)),
        other => panic!("{other:?}"),
    }
    // Shift + 滚轮(平台已换成横向):平移
    assert_eq!(
        scroll_intent(point(60.0, 0.0), false, false),
        ScrollIntent::Pan(point(60.0, 0.0))
    );
    // 触控板双指滑动:平移,两轴都跟
    assert_eq!(
        scroll_intent(point(3.0, -7.0), true, false),
        ScrollIntent::Pan(point(3.0, -7.0))
    );
    // 按着 Ctrl:触控板也缩放
    match scroll_intent(point(0.0, -60.0), true, true) {
        ScrollIntent::Zoom(f) => assert!(close(f, 1.0 / ZOOM_STEP)),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        scroll_intent(point(0.0, 0.0), false, false),
        ScrollIntent::None
    );
    assert_eq!(
        scroll_intent(point(5.0, 0.0), true, true),
        ScrollIntent::None
    );
}

#[test]
fn 按键() {
    let none = Modifiers::default();
    let ctrl = Modifiers {
        control: true,
        ..Default::default()
    };
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    assert_eq!(image_key_action("=", &none), Some(ImageKey::ZoomIn));
    assert_eq!(image_key_action("=", &shift), Some(ImageKey::ZoomIn));
    assert_eq!(image_key_action("+", &ctrl), Some(ImageKey::ZoomIn));
    assert_eq!(image_key_action("-", &ctrl), Some(ImageKey::ZoomOut));
    assert_eq!(image_key_action("0", &none), Some(ImageKey::ActualSize));
    assert_eq!(image_key_action("0", &alt), None);
    assert_eq!(image_key_action("a", &none), None);
}

#[test]
fn 百分比与尺寸文案() {
    assert_eq!(format_zoom(1.0), "100%");
    assert_eq!(format_zoom(0.3333), "33%");
    assert_eq!(format_zoom(12.5), "1250%");
    assert_eq!(format_zoom(0.04), "4.0%");
    assert_eq!(format_dimensions(size(1920.0, 1080.0)), "1920 × 1080");
}

/// 像素格的门槛与可见区域:放大不到 3 倍不做;做的时候可见那片按 flex 居中 + pan 算。
#[test]
fn 像素格_门槛与可见区域() {
    let view = size(1340.0, 950.0);
    // 64×64 放到 200%:不到门槛
    assert!(pixel_geom((64, 64), size(128.0, 128.0), point(0.0, 0.0), view, 1.0).is_none());
    // 放到 3200%(2048 逻辑像素),居中:左上角在视口 (-354, -549)
    let g = pixel_geom((64, 64), size(2048.0, 2048.0), point(0.0, 0.0), view, 1.25).unwrap();
    assert!(close(g.k, 32.0) && close(g.scale, 1.25));
    assert!(close(g.visible[0], 354.0 / 32.0) && close(g.visible[2], 1694.0 / 32.0));
    assert!(close(g.visible[1], 549.0 / 32.0) && close(g.visible[3], 1499.0 / 32.0));
    // 往右拖 100:看到的那片往左挪 100/32 个原图像素
    let moved = pixel_geom(
        (64, 64),
        size(2048.0, 2048.0),
        point(100.0, 0.0),
        view,
        1.25,
    )
    .unwrap();
    assert!(close(moved.visible[0], g.visible[0] - 100.0 / 32.0));
    // 正好 300% 算到门槛(工具栏档位里有 3.0)
    assert!(pixel_geom((10, 10), size(30.0, 30.0), point(0.0, 0.0), view, 1.0).is_some());
    // 空图不做
    assert!(pixel_geom((0, 10), size(30.0, 30.0), point(0.0, 0.0), view, 1.0).is_none());
}
