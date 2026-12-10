//! 时间线里的内滚框（推理块正文、工具输出、通知详情）：滚轮先给它，滚到边界再交给外层时间线
//! —— 浏览器默认的滚动链（orca 推理块 `max-h-80 overflow-y-auto`）。
//!
//! 为什么要自己写：时间线外层是 `gpui_base::ScrollBounce`，它在 **capture** 阶段认领指针下的
//! 滚动、处理完就 `stop_propagation`；普通 `overflow_y_scroll` 的 div 只在 bubble 阶段处理，
//! 永远轮不到 —— 12-10 E2E：推理块展开后在框里滚轮滚的是整条时间线，后面几段永远看不到。
//! 这里在 capture 阶段、外层的处理器之前（它挂在子元素之后）先看一眼：内框还能往这个方向滚
//! 就自己滚并截住事件，已经到边界就放行给外层。

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Div, Element, ElementId, GlobalElementId, Hitbox,
    HitboxBehavior, InspectorElementId, IntoElement as _, LayoutId, Pixels, ScrollEvent,
    ScrollHandle, Stateful, StatefulInteractiveElement as _, Window, point, px,
};

/// 包一个已设好 `overflow_y_scroll()` 的框，让它参与滚动链。`id` 给本层存滚动位置用，
/// 同一行里各框要不同。
pub(super) fn chained_scroll(id: impl Into<ElementId>, child: Stateful<Div>) -> ChainedScroll {
    ChainedScroll {
        id: id.into(),
        child: Some(child),
        element: None,
        handle: ScrollHandle::new(),
    }
}

pub(super) struct ChainedScroll {
    id: ElementId,
    child: Option<Stateful<Div>>,
    element: Option<AnyElement>,
    handle: ScrollHandle,
}

/// 一次滚轮在内框上该怎么走：`Some(新偏移)` = 内框自己滚到这里并截住事件；`None` = 放行给外层
/// （横向为主的手势、内容放得下、或已经在这个方向的边界上）。
pub(super) fn inner_scroll_target(
    offset_y: Pixels,
    max_y: Pixels,
    delta: gpui::Point<Pixels>,
) -> Option<Pixels> {
    if delta.y.abs() <= delta.x.abs() || max_y <= px(0.0) {
        return None;
    }
    let next = (offset_y + delta.y).clamp(-max_y, px(0.0));
    (next != offset_y).then_some(next)
}

impl Element for ChainedScroll {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        // 滚动位置跨帧留在本层的元素状态里（时间线每帧重建行元素）
        if let Some(id) = id {
            self.handle = window.with_element_state::<ScrollHandle, _>(id, |state, _| {
                let handle = state.unwrap_or_default();
                (handle.clone(), handle)
            });
        }
        let mut element = match self.child.take() {
            Some(child) => child.track_scroll(&self.handle).into_any_element(),
            None => gpui::div().into_any_element(),
        };
        let layout_id = element.request_layout(window, cx);
        self.element = Some(element);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        // 垫在内容底下、不挡任何东西：只用来问「指针在不在框里、有没有被前面的浮层挡住」
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        if let Some(element) = self.element.as_mut() {
            element.prepaint(window, cx);
        }
        hitbox
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // 在子元素之前注册：capture 阶段按注册顺序走，外层 ScrollBounce 的处理器挂在它的子元素
        // 之后，于是这里先于它
        let hitbox = hitbox.clone();
        let handle = self.handle.clone();
        let view = window.current_view();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                return;
            }
            let delta = event.delta.pixel_delta(window.line_height());
            let offset = handle.offset();
            let Some(next) = inner_scroll_target(offset.y, handle.max_offset().y, delta) else {
                return;
            };
            handle.set_offset(point(offset.x, next));
            cx.stop_propagation();
            cx.notify(view);
        });
        if let Some(element) = self.element.as_mut() {
            element.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 内框能滚就自己滚_到边界放行给外层() {
        let max = px(200.0);
        // 往下滚（delta.y 为负）：从顶上滚进去
        assert_eq!(
            inner_scroll_target(px(0.0), max, point(px(0.0), px(-40.0))),
            Some(px(-40.0))
        );
        // 快到底：只滚剩下那一截
        assert_eq!(
            inner_scroll_target(px(-180.0), max, point(px(0.0), px(-40.0))),
            Some(px(-200.0))
        );
        // 已经到底再往下：交给外层时间线
        assert_eq!(
            inner_scroll_target(px(-200.0), max, point(px(0.0), px(-40.0))),
            None
        );
        // 在顶上往上：交给外层
        assert_eq!(
            inner_scroll_target(px(0.0), max, point(px(0.0), px(40.0))),
            None
        );
        // 内容放得下 / 横向为主的手势：不管
        assert_eq!(
            inner_scroll_target(px(0.0), px(0.0), point(px(0.0), px(-40.0))),
            None
        );
        assert_eq!(
            inner_scroll_target(px(0.0), max, point(px(-50.0), px(-10.0))),
            None
        );
    }
}
