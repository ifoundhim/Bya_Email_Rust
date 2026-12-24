// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native WebKit renderer for HTML mail (macOS).
//!
//! The reading pane's GPUI `TextView` deliberately implements only a tiny
//! subset of HTML/CSS. Real newsletters rely on tables, inline CSS,
//! background colours and `<style>` blocks, so on macOS they are shown in
//! an embedded `WKWebView` (via `wry`) overlaid on the reading pane's
//! body area. The HTML is still prepared by [`crate::html_view`]: scripts,
//! frames and remote requests are blocked, and only image bytes the app
//! fetched itself are inlined as `data:` URLs.
//!
//! Everywhere else this is a no-op and the reading pane keeps the rich
//! `TextView` fallback.

#[cfg(target_os = "macos")]
mod imp {
    use gpui::{Bounds, Pixels, Window};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    const WHITE: (u8, u8, u8, u8) = (255, 255, 255, 255);

    struct Inner {
        view: Option<wry::WebView>,
        key: String,
        desired_visible: bool,
        bounds_set: bool,
        shown: bool,
        last_bounds: Option<(f32, f32, f32, f32)>,
    }

    #[derive(Clone)]
    pub struct MailWebView {
        inner: Rc<RefCell<Inner>>,
    }

    impl Default for MailWebView {
        fn default() -> Self {
            Self {
                inner: Rc::new(RefCell::new(Inner {
                    view: None,
                    key: String::new(),
                    desired_visible: false,
                    bounds_set: false,
                    shown: false,
                    last_bounds: None,
                })),
            }
        }
    }

    impl MailWebView {
        /// Create the webview on first use or load `html` when `key`
        /// changed. `link_tx` receives URLs clicked in the message.
        pub fn show_html(
            &self,
            window: &Window,
            html: &str,
            key: &str,
            links: Arc<Mutex<Vec<String>>>,
        ) {
            let mut st = self.inner.borrow_mut();
            if let Some(view) = st.view.as_ref() {
                if st.key != key {
                    let _ = view.load_html(html);
                    st.key = key.to_string();
                }
                return;
            }
            let tx_nav = links.clone();
            let tx_new = links;
            let builder = wry::WebViewBuilder::new()
                .with_html(html.to_string())
                .with_javascript_disabled()
                .with_incognito(true)
                .with_background_color(WHITE)
                .with_visible(false)
                .with_navigation_handler(move |url| {
                    let lower = url.to_ascii_lowercase();
                    if lower.starts_with("about:") || lower.starts_with("data:") {
                        return true;
                    }
                    if lower.starts_with("http://")
                        || lower.starts_with("https://")
                        || lower.starts_with("mailto:")
                        || lower.starts_with("tel:")
                        || lower.starts_with("sms:")
                        || lower.starts_with("webcal://")
                    {
                        if let Ok(mut q) = tx_nav.lock() {
                            q.push(url);
                        }
                    }
                    false
                })
                .with_new_window_req_handler(move |url, _features| {
                    let lower = url.to_ascii_lowercase();
                    if lower.starts_with("http://")
                        || lower.starts_with("https://")
                        || lower.starts_with("mailto:")
                        || lower.starts_with("tel:")
                        || lower.starts_with("sms:")
                        || lower.starts_with("webcal://")
                    {
                        if let Ok(mut q) = tx_new.lock() {
                            q.push(url);
                        }
                    }
                    wry::NewWindowResponse::Deny
                });
            match builder.build_as_child(window) {
                Ok(view) => {
                    st.view = Some(view);
                    st.key = key.to_string();
                    st.bounds_set = false;
                    st.shown = false;
                    st.last_bounds = None;
                }
                Err(e) => {
                    eprintln!("bya-gui: could not create mail webview: {e}");
                }
            }
        }

        /// Show or hide the webview. Hiding is immediate; showing waits
        /// until the body area has real bounds.
        pub fn set_visible(&self, visible: bool) {
            let mut st = self.inner.borrow_mut();
            st.desired_visible = visible;
            let want = visible && st.bounds_set;
            if want != st.shown {
                if let Some(view) = st.view.as_ref() {
                    let _ = view.set_visible(want);
                }
                st.shown = want;
            }
        }

        /// Move/resize the native view to the GPUI body area (window
        /// coordinates, top-left origin, logical pixels).
        pub fn set_bounds(&self, bounds: Bounds<Pixels>) {
            let x = bounds.origin.x.as_f32();
            let y = bounds.origin.y.as_f32();
            let w = bounds.size.width.as_f32().max(0.0);
            let h = bounds.size.height.as_f32().max(0.0);
            let mut st = self.inner.borrow_mut();
            if w < 1.0 || h < 1.0 {
                // Collapsed (e.g. very short window): hide rather than
                // leaving the native view on top of other content.
                if st.shown {
                    if let Some(view) = st.view.as_ref() {
                        let _ = view.set_visible(false);
                    }
                    st.shown = false;
                }
                st.bounds_set = false;
                st.last_bounds = None;
                return;
            }
            if st.view.is_none() {
                return;
            }
            st.bounds_set = true;
            let rounded = (x, y, w, h);
            let changed = match st.last_bounds {
                Some((lx, ly, lw, lh)) => {
                    (lx - x).abs() > 0.25
                        || (ly - y).abs() > 0.25
                        || (lw - w).abs() > 0.25
                        || (lh - h).abs() > 0.25
                }
                None => true,
            };
            if changed {
                let rect = wry::Rect {
                    position: wry::dpi::LogicalPosition::new(x as f64, y as f64).into(),
                    size: wry::dpi::LogicalSize::new(w as f64, h as f64).into(),
                };
                if let Some(view) = st.view.as_ref() {
                    let _ = view.set_bounds(rect);
                }
                st.last_bounds = Some(rounded);
            }
            let want = st.desired_visible && st.bounds_set;
            if want != st.shown {
                if let Some(view) = st.view.as_ref() {
                    let _ = view.set_visible(want);
                }
                st.shown = want;
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use gpui::{Bounds, Pixels, Window};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    pub struct MailWebView;

    impl MailWebView {
        pub fn show_html(
            &self,
            _window: &Window,
            _html: &str,
            _key: &str,
            _links: Arc<Mutex<Vec<String>>>,
        ) {}
        pub fn set_visible(&self, _visible: bool) {}
        pub fn set_bounds(&self, _bounds: Bounds<Pixels>) {}
    }
}

pub use imp::MailWebView;

/// Whether the native WebKit renderer is available on this platform.
pub const SUPPORTED: bool = cfg!(target_os = "macos");
