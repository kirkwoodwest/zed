#![cfg(target_os = "macos")]
//! macOS platform implementation for GPUI.
//!
//! macOS screens have a y axis that goes up from the bottom of the screen and
//! an origin at the bottom left of the main display.

mod dispatcher;
mod display;
mod display_link;
mod events;
mod keyboard;
mod pasteboard;

#[cfg(feature = "screen-capture")]
mod screen_capture;

mod metal_atlas;
pub mod metal_renderer;

use metal_renderer as renderer;

#[cfg(feature = "font-kit")]
mod open_type;

#[cfg(feature = "font-kit")]
mod text_system;

mod platform;
mod window;
mod window_appearance;

use cocoa::{
    base::{id, nil},
    foundation::{NSAutoreleasePool, NSNotFound, NSString, NSUInteger},
};

use objc::{
    runtime::{BOOL, NO, YES},
    sel, sel_impl,
};
use std::{
    ffi::{CStr, c_char, c_void},
    ops::Range,
    ptr::NonNull,
    rc::Rc,
};

pub(crate) use dispatcher::*;
pub(crate) use display::*;
pub(crate) use display_link::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
pub(crate) use window::*;

#[cfg(feature = "font-kit")]
pub(crate) use text_system::*;

pub use platform::MacPlatform;

/// Owns a GPUI window rendered as a child of a host's AppKit view.
///
/// Create, use, and drop this on the AppKit main thread. The host owns its application,
/// event loop, window, and parent view.
pub struct EmbeddedWindow {
    surface: window::EmbeddedSurface,
    app: Rc<gpui::AppCell>,
    handle: gpui::AnyWindowHandle,
}

impl EmbeddedWindow {
    /// Attaches a child with a fixed GPUI layout size. Call [`Self::resize`] to scale its
    /// presentation to the host's editor size in AppKit points.
    ///
    /// # Safety
    ///
    /// `parent` must point to a live `NSView` for the duration of this call. The host must
    /// have initialized AppKit and be operating on the main thread.
    pub unsafe fn attach<V: gpui::Render + 'static>(
        parent: NonNull<c_void>,
        size: gpui::Size<gpui::Pixels>,
        build: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> gpui::Entity<V>,
    ) -> anyhow::Result<Self> {
        let main_thread: BOOL = unsafe { objc::msg_send![objc::class!(NSThread), isMainThread] };
        anyhow::ensure!(
            main_thread == YES,
            "GPUI attachment requires the AppKit main thread"
        );
        window::validate_embedded_size(size)?;

        let platform = Rc::new(MacPlatform::embedded(parent.cast(), size));
        let app = gpui::Application::new_inaccessible(platform.clone())
            .with_quit_mode(gpui::QuitMode::Explicit)
            .into_embedded();
        let handle = {
            let mut cx = app.borrow_mut();
            cx.set_cursor_hide_mode(gpui::CursorHideMode::Never);
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::new(
                        gpui::Point::default(),
                        size,
                    ))),
                    titlebar: None,
                    focus: false,
                    ..Default::default()
                },
                build,
            )?
            .into()
        };
        let surface = platform
            .embedded_surface()
            .ok_or_else(|| anyhow::anyhow!("GPUI did not create an embedded view"))?;
        surface.start(&app)?;
        Ok(Self {
            surface,
            app,
            handle,
        })
    }

    /// Fits the child uniformly inside the requested host size in AppKit points.
    pub fn resize(&self, size: gpui::Size<gpui::Pixels>) -> anyhow::Result<()> {
        self.surface.resize(size)
    }

    /// Returns whether this child is the first responder in its key window.
    pub fn is_focused(&self) -> bool {
        self.surface.active_window().is_some()
    }

    /// Dispatches a host-forwarded virtual key when this child has focus.
    /// AppKit delivers printable text and input method events to the child directly.
    pub fn dispatch_key(&self, keystroke: gpui::Keystroke, is_down: bool, is_held: bool) -> bool {
        self.surface.dispatch_key(keystroke, is_down, is_held)
    }

    /// Runs an update in this attachment's window and app.
    pub fn update<R>(
        &self,
        update: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> R,
    ) -> anyhow::Result<R> {
        let mut cx = self.app.try_borrow_mut()?;
        self.handle
            .update(&mut **cx, |_, window, cx| update(window, cx))
    }
}

impl Drop for EmbeddedWindow {
    fn drop(&mut self) {
        self.surface.detach();
        if let Ok(mut cx) = self.app.try_borrow_mut()
            && let Err(error) = self
                .handle
                .update(&mut **cx, |_, window, _| window.remove_window())
        {
            log::debug!("Embedded GPUI window already closed: {error:#}");
        }
    }
}

trait BoolExt {
    fn to_objc(self) -> BOOL;
}

impl BoolExt for bool {
    fn to_objc(self) -> BOOL {
        if self { YES } else { NO }
    }
}

trait NSStringExt {
    unsafe fn to_str(&self) -> &str;
}

impl NSStringExt for id {
    unsafe fn to_str(&self) -> &str {
        unsafe {
            let cstr = self.UTF8String();
            if cstr.is_null() {
                ""
            } else {
                CStr::from_ptr(cstr as *mut c_char).to_str().unwrap()
            }
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct NSRange {
    pub location: NSUInteger,
    pub length: NSUInteger,
}

impl NSRange {
    fn invalid() -> Self {
        Self {
            location: NSNotFound as NSUInteger,
            length: 0,
        }
    }

    fn is_valid(&self) -> bool {
        self.location != NSNotFound as NSUInteger
    }

    fn to_range(self) -> Option<Range<usize>> {
        if self.is_valid() {
            let start = self.location as usize;
            let end = start + self.length as usize;
            Some(start..end)
        } else {
            None
        }
    }
}

impl From<Range<usize>> for NSRange {
    fn from(range: Range<usize>) -> Self {
        NSRange {
            location: range.start as NSUInteger,
            length: range.len() as NSUInteger,
        }
    }
}

unsafe impl objc::Encode for NSRange {
    fn encode() -> objc::Encoding {
        let encoding = format!(
            "{{NSRange={}{}}}",
            NSUInteger::encode().as_str(),
            NSUInteger::encode().as_str()
        );
        unsafe { objc::Encoding::from_str(&encoding) }
    }
}

/// Allow NSString::alloc use here because it sets autorelease
#[allow(clippy::disallowed_methods)]
unsafe fn ns_string(string: &str) -> id {
    unsafe { NSString::alloc(nil).init_str(string).autorelease() }
}
