//! # Wayland
//!
//! **Note:** Windows don't appear on Wayland until you draw/present to them.
//!
//! By default, Winit loads system libraries using `dlopen`. This can be
//! disabled by disabling the `"wayland-dlopen"` cargo feature.
//!
//! ## Client-side decorations
//!
//! Winit provides client-side decorations by default, but the behaviour can
//! be controlled with the following feature flags:
//!
//! * `wayland-csd-adwaita` (default).
//! * `wayland-csd-adwaita-crossfont`.
//! * `wayland-csd-adwaita-notitle`.

use std::ffi::c_void;
use std::ptr::NonNull;

#[cfg(wayland_platform)]
use crate::dpi::LogicalPosition;
#[cfg(wayland_platform)]
use crate::error::NotSupportedError;
use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::MonitorHandle;
use crate::window::{Window, WindowAttributes};

#[cfg(wayland_platform)]
pub use crate::platform_impl::wayland::{ContentLayout, ContentTile, SplitAxis};
pub use crate::window::Theme;

/// Additional methods on [`ActiveEventLoop`] that are specific to Wayland.
pub trait ActiveEventLoopExtWayland {
    /// True if the [`ActiveEventLoop`] uses Wayland.
    fn is_wayland(&self) -> bool;
}

impl ActiveEventLoopExtWayland for ActiveEventLoop {
    #[inline]
    fn is_wayland(&self) -> bool {
        self.p.is_wayland()
    }
}

/// Additional methods on [`EventLoop`] that are specific to Wayland.
pub trait EventLoopExtWayland {
    /// True if the [`EventLoop`] uses Wayland.
    fn is_wayland(&self) -> bool;
}

impl<T: 'static> EventLoopExtWayland for EventLoop<T> {
    #[inline]
    fn is_wayland(&self) -> bool {
        self.event_loop.is_wayland()
    }
}

/// Additional methods on [`EventLoopBuilder`] that are specific to Wayland.
pub trait EventLoopBuilderExtWayland {
    /// Force using Wayland.
    fn with_wayland(&mut self) -> &mut Self;

    /// Whether to allow the event loop to be created off of the main thread.
    ///
    /// By default, the window is only allowed to be created on the main
    /// thread, to make platform compatibility easier.
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self;
}

impl<T> EventLoopBuilderExtWayland for EventLoopBuilder<T> {
    #[inline]
    fn with_wayland(&mut self) -> &mut Self {
        self.platform_specific.forced_backend = Some(crate::platform_impl::Backend::Wayland);
        self
    }

    #[inline]
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self {
        self.platform_specific.any_thread = any_thread;
        self
    }
}

/// Additional methods on [`Window`] that are specific to Wayland.
///
/// [`Window`]: crate::window::Window
pub trait WindowExtWayland {
    /// Returns `xdg_toplevel` of the window or [`None`] if the window is X11 window.
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>>;

    /// Whether the content of the window can currently be split between two surfaces.
    ///
    /// This is true when all of these hold:
    ///
    /// - The compositor offers the subcompositor, viewporter and fractional scaling protocols.
    ///   Winit uses the viewporter only together with fractional scaling.
    /// - Winit does not draw a visible border around the window. A border drawn by the compositor
    ///   is fine.
    /// - The window is not blurred.
    /// - The cursor is neither locked nor confined. After a grab is released while the pointer is
    ///   outside the window, this can stay false until the pointer enters the window again.
    ///
    /// The answer can change while the content is split, for example when the window becomes
    /// blurred. Winit does not change the layout by itself then. Check this before each frame, and
    /// return to [`ContentLayout::Whole`] when it is false.
    ///
    /// This is always false for X11 windows.
    #[cfg(wayland_platform)]
    fn can_split_content(&self) -> bool;

    /// Create a child surface that can show part of the content of the window.
    ///
    /// The tile has no content at first, and the window keeps its layout. See [`ContentTile`] for
    /// the steps that show split content.
    ///
    /// ## Errors
    ///
    /// Returns an error when the window already has a tile, when the compositor lacks the
    /// subcompositor, viewporter or fractional scaling protocol, and for X11 windows.
    #[cfg(wayland_platform)]
    fn create_content_tile(&self) -> Result<ContentTile, NotSupportedError>;

    /// Set how the content is divided between the window and its [`ContentTile`].
    ///
    /// The layout is calculated for the current size and scale factor of the window. Set it again
    /// after either changes and before presenting the next frame.
    ///
    /// This does not commit any surface. Afterwards, present to the tile first and to the window
    /// second. Presenting to the window shows both parts and the new layout together.
    ///
    /// Locking or confining the cursor fails while the content is split.
    ///
    /// ## Errors
    ///
    /// [`ContentLayout::Whole`] always succeeds. [`ContentLayout::Split`] returns an error and
    /// changes nothing when [`can_split_content`](Self::can_split_content) is false, when the
    /// window has no tile, or when the seam would leave either part empty.
    #[cfg(wayland_platform)]
    fn set_content_layout(&self, layout: ContentLayout) -> Result<(), NotSupportedError>;

    /// The `wl_surface` pointers that hold the content, and their positions in the window.
    ///
    /// The surface of the window itself comes first. The surface of the [`ContentTile`] follows
    /// while the content is split. The list also has the surface of an earlier tile for as long as
    /// a mouse pointer is still on it, because a press there belongs to the window as well. The
    /// list is empty for X11 windows.
    ///
    /// The pointer of a tile's surface is valid only until the tile is dropped, or until the mouse
    /// pointer leaves it after that. Get the list again whenever it is needed instead of storing
    /// it.
    #[cfg(wayland_platform)]
    fn content_surfaces(&self) -> Vec<(NonNull<c_void>, LogicalPosition<f64>)>;
}

impl WindowExtWayland for Window {
    #[inline]
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>> {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => None,
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => window.xdg_toplevel(),
        }
    }

    #[cfg(wayland_platform)]
    fn can_split_content(&self) -> bool {
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => false,
            crate::platform_impl::Window::Wayland(window) => window.can_split_content(),
        }
    }

    #[cfg(wayland_platform)]
    fn create_content_tile(&self) -> Result<ContentTile, NotSupportedError> {
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => Err(NotSupportedError::new()),
            crate::platform_impl::Window::Wayland(window) => window.create_content_tile(),
        }
    }

    #[cfg(wayland_platform)]
    fn set_content_layout(&self, layout: ContentLayout) -> Result<(), NotSupportedError> {
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => match layout {
                ContentLayout::Whole => Ok(()),
                ContentLayout::Split { .. } => Err(NotSupportedError::new()),
            },
            crate::platform_impl::Window::Wayland(window) => window.set_content_layout(layout),
        }
    }

    #[cfg(wayland_platform)]
    fn content_surfaces(&self) -> Vec<(NonNull<c_void>, LogicalPosition<f64>)> {
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => Vec::new(),
            crate::platform_impl::Window::Wayland(window) => window.content_surfaces(),
        }
    }
}

/// Additional methods on [`WindowAttributes`] that are specific to Wayland.
pub trait WindowAttributesExtWayland {
    /// Build window with the given name.
    ///
    /// The `general` name sets an application ID, which should match the `.desktop`
    /// file distributed with your program. The `instance` is a `no-op`.
    ///
    /// For details about application ID conventions, see the
    /// [Desktop Entry Spec](https://specifications.freedesktop.org/desktop-entry-spec/desktop-entry-spec-latest.html#desktop-file-id)
    fn with_name(self, general: impl Into<String>, instance: impl Into<String>) -> Self;
}

impl WindowAttributesExtWayland for WindowAttributes {
    #[inline]
    fn with_name(mut self, general: impl Into<String>, instance: impl Into<String>) -> Self {
        self.platform_specific.name =
            Some(crate::platform_impl::ApplicationName::new(general.into(), instance.into()));
        self
    }
}

/// Additional methods on `MonitorHandle` that are specific to Wayland.
pub trait MonitorHandleExtWayland {
    /// Returns the inner identifier of the monitor.
    fn native_id(&self) -> u32;
}

impl MonitorHandleExtWayland for MonitorHandle {
    #[inline]
    fn native_id(&self) -> u32 {
        self.inner.native_identifier()
    }
}
