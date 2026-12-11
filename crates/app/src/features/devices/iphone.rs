//! A connected iPhone's tab (macOS): the camera permission, asked only when
//! the tab opens, then the phone's screen drawn as a surface, letterboxed to
//! keep its shape. View-only: no touch, no buttons, no power.

use gentle_core::backdrop_layout::{Fit, media_rect};
use gentle_core::devices::{CameraAccess, Device, ViewOnlyBody, view_only_body};
use gpui_kit::assets::IconName;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable as _, v_flex};
use gpui_kit::*;
use objc2_core_video::{CVPixelBufferGetHeight, CVPixelBufferGetWidth};

use super::panel::DevicePanel;
use crate::platform::iphone::{self, Mirror};
use crate::shared::button::ActionButton;
use crate::shared::floating;
use crate::shared::language;
use crate::shared::ui;

/// System Settings → Privacy & Security → Camera.
const CAMERA_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera";

/// An iPhone tab's capture: running only while the tab is active, the panel
/// shows and the phone is plugged in.
#[derive(Default)]
pub(super) struct TabMirror {
    running: Option<Running>,
    /// Why the capture couldn't start (macOS's own words); tried again when
    /// the tab shows again.
    error: Option<String>,
}

struct Running {
    mirror: Mirror,
    _frames: Task<()>,
}

impl TabMirror {
    /// Stop the capture (closing, hiding, another tab, unplugged).
    pub(super) fn stop(&mut self) {
        self.running = None;
        self.error = None;
    }

    /// Start or stop the capture for the tab's current situation. Camera
    /// access is asked here, the first time an iPhone tab shows, and nowhere
    /// else; `asking` keeps one request at a time.
    pub(super) fn sync(
        &mut self,
        device: &Device,
        show: bool,
        asking: &mut Option<Task<()>>,
        cx: &mut Context<DevicePanel>,
    ) {
        if !show {
            self.stop();
            return;
        }
        match iphone::access() {
            CameraAccess::NotDetermined => {
                if asking.is_none() {
                    let answered = iphone::request_access();
                    *asking = Some(cx.spawn(async move |this, cx| {
                        let _ = answered.recv().await;
                        let _ = this.update(cx, |panel, cx| panel.camera_answered(cx));
                    }));
                }
            }
            CameraAccess::Authorized => {
                if self.running.is_some() || self.error.is_some() {
                    return;
                }
                match Mirror::start(&device.id) {
                    Ok(mirror) => {
                        let ready = mirror.ready();
                        let frames = cx.spawn(async move |this, cx| {
                            while ready.recv().await.is_ok() {
                                if this.update(cx, |_, cx| cx.notify()).is_err() {
                                    return;
                                }
                            }
                        });
                        self.running = Some(Running {
                            mirror,
                            _frames: frames,
                        });
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            CameraAccess::Denied | CameraAccess::Restricted => self.stop(),
        }
    }
}

/// The tab's body: unplugged, asking, refused, starting, failed or the screen.
pub(super) fn body(
    tab: &TabMirror,
    disconnected: bool,
    disconnected_body: impl FnOnce(&mut Context<DevicePanel>) -> AnyElement,
    cx: &mut Context<DevicePanel>,
) -> AnyElement {
    let frame = tab.running.as_ref().and_then(|r| r.mirror.frame());
    let state = view_only_body(iphone::access(), disconnected, frame.is_some());
    let message = |icon: Option<IconName>, title: String, hint: Option<String>| {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .px_4()
            .text_center()
            .children(icon.map(|icon| Icon::new(icon).small().text_color(ui::faint())))
            .child(div().text_sm().text_color(ui::muted()).child(title))
            .children(hint.map(|hint| div().text_xs().text_color(ui::faint()).child(hint)))
    };
    let waiting = |title: String, hint: Option<String>| {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .px_4()
            .text_center()
            .child(Spinner::new().small().color(ui::accent()))
            .child(div().text_sm().text_color(ui::muted()).child(title))
            .children(hint.map(|hint| div().text_xs().text_color(ui::faint()).child(hint)))
            .into_any_element()
    };
    match state {
        ViewOnlyBody::Disconnected => disconnected_body(cx),
        ViewOnlyBody::AskingPermission => {
            waiting(language::text(cx, "devices.iphone.asking"), None)
        }
        ViewOnlyBody::PermissionDenied => message(
            Some(IconName::Apple),
            language::text(cx, "devices.iphone.denied"),
            Some(language::text(cx, "devices.iphone.denied_hint")),
        )
        .child(
            ActionButton::new("iphone-camera-settings")
                .small()
                .secondary()
                .label(language::text(cx, "devices.iphone.open_settings"))
                .on_click(|_, _, cx| cx.open_url(CAMERA_SETTINGS)),
        )
        .into_any_element(),
        ViewOnlyBody::Starting => match &tab.error {
            Some(error) => message(
                Some(IconName::Apple),
                language::text(cx, "devices.iphone.failed"),
                Some(error.clone()),
            )
            .into_any_element(),
            None => waiting(
                language::text(cx, "devices.iphone.starting"),
                Some(language::text(cx, "devices.iphone.unlock_hint")),
            ),
        },
        ViewOnlyBody::Live => {
            let Some(frame) = frame else {
                return div().into_any_element();
            };
            let natural = (
                CVPixelBufferGetWidth(&frame) as f32,
                CVPixelBufferGetHeight(&frame) as f32,
            );
            div()
                .flex_1()
                .min_h_0()
                .mx(px(floating::GRIP))
                .mb(px(floating::GRIP))
                .rounded(px(floating::BODY_RADIUS))
                .bg(ui::well())
                .overflow_hidden()
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let area =
                                (f32::from(bounds.size.width), f32::from(bounds.size.height));
                            // The phone's shape, centered: never stretched.
                            let rects =
                                media_rect(area, natural, Fit::Contain, (0.5, 0.5), 0., (0., 0.));
                            let scale = window.scale_factor();
                            let snap = |v: f32| (v * scale).round() / scale;
                            let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                            for [x, y, w, h] in rects {
                                let (x0, y0) = (snap(ox + x), snap(oy + y));
                                let (x1, y1) = (snap(ox + x + w), snap(oy + y + h));
                                let at = Bounds::new(
                                    point(px(x0), px(y0)),
                                    gpui_kit::size(px(x1 - x0), px(y1 - y0)),
                                );
                                window.paint_surface(at, frame.clone());
                            }
                        },
                    )
                    .size_full(),
                )
                .into_any_element()
        }
    }
}
