//! How the content of a window is divided between its surfaces.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use sctk::reexports::client::protocol::wl_subsurface::WlSubsurface;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::Connection;
#[cfg(feature = "rwh_06")]
use sctk::reexports::client::Proxy;
use sctk::reexports::protocols::wp::viewporter::client::wp_viewport::WpViewport;

use super::state::WindowState;
use crate::dpi::LogicalSize;
use crate::event::WindowEvent;
use crate::platform_impl::wayland::event_loop::sink::EventSink;
use crate::platform_impl::wayland::WindowId;

pub(super) mod input;
pub(super) mod pace;

/// The direction in which the two parts of split window content are placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    /// The parts are side by side.
    Horizontal,
    /// The parts are one above the other.
    Vertical,
}

/// How the content of a window is divided between its surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentLayout {
    /// One surface holds all the content.
    Whole,
    /// The content is divided between two surfaces.
    Split {
        /// The direction in which the two parts are placed.
        axis: SplitAxis,
        /// The position of the seam, in logical units from the top left of the window.
        ///
        /// This is the width of the first part for [`SplitAxis::Horizontal`], and its height for
        /// [`SplitAxis::Vertical`]. It must be above 0 and below the length of the window on that
        /// axis.
        ///
        /// Some compositors don't tell which part a touch is on when it moves. Winit then expects
        /// that a touch moves by less than half this length between two events, so a short first
        /// part can make touches jump by up to its length.
        at: u32,
    },
}

/// The sizes and position of the two surfaces of split content, in logical units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TileRects {
    /// The size of the parent surface, which is at the top left of the window.
    pub parent: LogicalSize<u32>,
    /// The size of the child surface.
    pub child: LogicalSize<u32>,
    /// The position of the child surface relative to the parent surface.
    pub offset: (i32, i32),
}

impl ContentLayout {
    /// The surfaces that cover a window of the given size.
    ///
    /// Returns [`None`] for [`ContentLayout::Whole`], and when the seam would leave either surface
    /// empty.
    pub(crate) fn rects(self, window: LogicalSize<u32>) -> Option<TileRects> {
        let Self::Split { axis, at } = self else {
            return None;
        };
        let length = match axis {
            SplitAxis::Horizontal => window.width,
            SplitAxis::Vertical => window.height,
        };
        if at == 0 || at >= length {
            return None;
        }
        let offset = i32::try_from(at).ok()?;
        Some(match axis {
            SplitAxis::Horizontal => TileRects {
                parent: LogicalSize::new(at, window.height),
                child: LogicalSize::new(length - at, window.height),
                offset: (offset, 0),
            },
            SplitAxis::Vertical => TileRects {
                parent: LogicalSize::new(window.width, at),
                child: LogicalSize::new(window.width, length - at),
                offset: (0, offset),
            },
        })
    }
}

/// The position of the child surface in the window, in logical units.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct TilePosition {
    split: Option<(i32, i32)>,
    offset: (i32, i32),
}

impl TilePosition {
    /// Set the position for a new layout, or [`None`] when the content is not split.
    pub fn set(&mut self, split: Option<(i32, i32)>) {
        self.split = split;
        self.offset = split.unwrap_or(self.offset);
    }

    /// The position in the current layout, or [`None`] while the content is not split.
    pub fn split(&self) -> Option<(i32, i32)> {
        self.split
    }

    /// The offset of input on the child surface.
    ///
    /// This is the position in the latest split layout. It outlasts that layout, because events for
    /// the child surface can still arrive afterwards.
    pub fn offset(&self) -> (i32, i32) {
        self.offset
    }
}

/// The Wayland objects of a content tile.
///
/// Clones refer to the same objects. [`ContentTile`] destroys them, or the state of the window if a
/// pointer was still on the tile.
#[derive(Debug, Clone)]
pub(crate) struct TileObjects {
    /// The child surface.
    pub surface: WlSurface,
    /// The role of the child surface.
    pub subsurface: WlSubsurface,
    /// The viewport of the child surface.
    pub viewport: WpViewport,
}

impl TileObjects {
    /// Remove the content from the screen without waiting for the next commit of the parent.
    pub fn unmap(&self) {
        self.subsurface.set_desync();
        self.surface.attach(None, 0, 0);
        self.surface.commit();
    }

    /// Destroy the objects.
    pub fn destroy(&self) {
        // NOTE: The viewport and the role must be destroyed before the surface.
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

/// A child surface that shows part of the content of a window.
///
/// [`WindowExtWayland::create_content_tile`] creates it without any content, so it stays invisible
/// until something is presented to it while the content is split.
///
/// The surface is synchronized with the window. Presenting to the tile only stores the new state,
/// which appears together with the next present to the window.
///
/// Winit never commits the surface of the window for a layout change. To show split content, take
/// these steps in order:
///
/// 1. Create the tile with [`WindowExtWayland::create_content_tile`].
/// 2. Set the layout with [`WindowExtWayland::set_content_layout`].
/// 3. Call [`Window::pre_present_notify`].
/// 4. Present the second part of the content to the tile.
/// 5. Present the first part of the content to the window.
///
/// Repeat the steps from the second one for each frame. [`WindowEvent::RedrawRequested`] then waits
/// until the compositor asks for a new frame of either part, so hiding one does not stop the other.
///
/// To return to one surface:
///
/// 1. Wait until [`input_held`](Self::input_held) is false, unless a failure leaves no time for it.
/// 2. Call [`detach`](Self::detach) and set [`ContentLayout::Whole`].
/// 3. Call [`Window::pre_present_notify`].
/// 4. Present all the content to the window. This removes the tile from the screen.
/// 5. Drop the tile once [`is_retired`](Self::is_retired) is true.
///
/// Dropping the tile takes effect immediately, so dropping it earlier can leave its part of the
/// window blank for a moment. Dropping it while the content is still split also returns the window
/// to [`ContentLayout::Whole`].
///
/// Input on the tile is reported as input on the window, with positions relative to the window.
/// That goes on for a pointer that is on the tile when it is dropped, and for the buttons held
/// there. Winit keeps the invisible surface until the pointer leaves it, because some compositors
/// send clicks and scrolling to no surface otherwise. Dropping the tile cancels the touches on it.
///
/// Keep the window alive for as long as the tile is in use. Destroy everything that was created
/// from the handles of the tile, such as a swapchain, before dropping it.
///
/// [`WindowExtWayland::create_content_tile`]: crate::platform::wayland::WindowExtWayland::create_content_tile
/// [`WindowExtWayland::set_content_layout`]: crate::platform::wayland::WindowExtWayland::set_content_layout
/// [`Window::pre_present_notify`]: crate::window::Window::pre_present_notify
#[derive(Debug)]
pub struct ContentTile {
    /// The Wayland objects, which are destroyed on drop.
    objects: TileObjects,

    /// The state of the window that the tile is registered in.
    ///
    /// NOTE: Dropping the tile locks this, so the state must never own a [`ContentTile`].
    window_state: Weak<Mutex<WindowState>>,

    /// The window that the tile belongs to.
    window_id: WindowId,

    /// The sink for the events that end the input on the tile.
    events_sink: Arc<Mutex<EventSink>>,

    /// The source that wakes up the event loop for those events and for redraws.
    event_loop_awakener: calloop::ping::Ping,

    /// The connection, which keeps the raw handles valid even without the window.
    #[cfg_attr(not(feature = "rwh_06"), allow(dead_code))]
    connection: Connection,
}

impl ContentTile {
    pub(super) fn new(
        objects: TileObjects,
        window_state: Weak<Mutex<WindowState>>,
        window_id: WindowId,
        events_sink: Arc<Mutex<EventSink>>,
        event_loop_awakener: calloop::ping::Ping,
        connection: Connection,
    ) -> Self {
        Self { objects, window_state, window_id, events_sink, event_loop_awakener, connection }
    }

    /// Whether a mouse button or a touch is held that started on the tile.
    ///
    /// Removing the content of the tile cancels the touches, and a compositor could end the press.
    /// Unless the tile can't be used any more, wait until this is false before calling
    /// [`detach`](Self::detach). A pointer that leaves the tile no longer holds its buttons.
    pub fn input_held(&self) -> bool {
        self.window_state.upgrade().is_some_and(|window_state| {
            window_state.lock().unwrap_or_else(PoisonError::into_inner).tile_input_held()
        })
    }

    /// Remove the content of the tile.
    ///
    /// The tile disappears with the next present to the window, which should follow a change to
    /// [`ContentLayout::Whole`].
    ///
    /// To use the tile again, set [`ContentLayout::Split`] before presenting to it, even if the
    /// content is still split. Without that, the tile gets no frame callbacks, and
    /// [`is_retired`](Self::is_retired) can become true while it is on screen.
    ///
    /// This cancels the touches on the tile. The pointer and its buttons are not affected, unless
    /// the compositor moves the pointer to another surface.
    ///
    /// The window stops waiting for the frame callbacks of earlier presents. The next call to
    /// [`Window::pre_present_notify`] requests a new one, which [`is_retired`](Self::is_retired)
    /// depends on.
    ///
    /// [`Window::pre_present_notify`]: crate::window::Window::pre_present_notify
    pub fn detach(&self) {
        // The surface is synchronized, so this is cached until the parent's next commit.
        self.objects.surface.attach(None, 0, 0);
        self.objects.surface.commit();

        self.update_window(WindowState::content_tile_detached);
    }

    /// Whether the tile was detached and can be dropped without leaving its area blank.
    ///
    /// This becomes true when the window receives a frame callback that was requested after the
    /// latest [`detach`](Self::detach). The compositor has then applied the present that removed
    /// the tile. A redraw alone does not prove that, since it can have other reasons. A window that
    /// is hidden may not receive the callback until it is visible again.
    ///
    /// To check this as soon as possible, call [`Window::request_redraw`] after that present. The
    /// [`WindowEvent::RedrawRequested`] waits for the callback.
    ///
    /// This is false while the content is split, and true if the window is gone.
    ///
    /// [`Window::request_redraw`]: crate::window::Window::request_redraw
    pub fn is_retired(&self) -> bool {
        self.window_state.upgrade().map_or(true, |window_state| {
            window_state.lock().unwrap_or_else(PoisonError::into_inner).tile_retired()
        })
    }

    /// Update the state of the window, and send the events that this results in.
    fn update_window(&self, update: impl FnOnce(&mut WindowState) -> Vec<WindowEvent>) {
        // The window may be gone already.
        let Some(window_state) = self.window_state.upgrade() else {
            return;
        };

        // NOTE: This also runs on drop, where a panic elsewhere must not cause another one.
        let mut window_state = window_state.lock().unwrap_or_else(PoisonError::into_inner);
        let events = update(&mut window_state);

        // NOTE: The state of the window stays locked to keep the order of the events.
        let mut events_sink = self.events_sink.lock().unwrap_or_else(PoisonError::into_inner);
        for event in events {
            events_sink.push_content_event(event, self.window_id);
        }
        drop(events_sink);
        drop(window_state);

        // This is needed even without events, because a redraw may no longer have to wait.
        self.event_loop_awakener.ping();
    }
}

impl Drop for ContentTile {
    fn drop(&mut self) {
        let mut destroy = true;
        self.update_window(|window_state| {
            let (events, unused) = window_state.content_tile_dropped();
            destroy = unused;
            events
        });

        if destroy {
            self.objects.destroy();
        }
    }
}

#[cfg(feature = "rwh_06")]
impl rwh_06::HasWindowHandle for ContentTile {
    fn window_handle(&self) -> Result<rwh_06::WindowHandle<'_>, rwh_06::HandleError> {
        let surface = std::ptr::NonNull::new(self.objects.surface.id().as_ptr().cast())
            .ok_or(rwh_06::HandleError::Unavailable)?;
        let raw = rwh_06::WaylandWindowHandle::new(surface).into();

        // SAFETY: The surface is destroyed only when the tile is dropped, and the tile keeps the
        // connection that it belongs to open.
        Ok(unsafe { rwh_06::WindowHandle::borrow_raw(raw) })
    }
}

#[cfg(feature = "rwh_06")]
impl rwh_06::HasDisplayHandle for ContentTile {
    fn display_handle(&self) -> Result<rwh_06::DisplayHandle<'_>, rwh_06::HandleError> {
        let display = std::ptr::NonNull::new(self.connection.display().id().as_ptr().cast())
            .ok_or(rwh_06::HandleError::Unavailable)?;
        let raw = rwh_06::WaylandDisplayHandle::new(display).into();

        // SAFETY: The tile keeps the connection open, and with it the display.
        Ok(unsafe { rwh_06::DisplayHandle::borrow_raw(raw) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(axis: SplitAxis, at: u32) -> ContentLayout {
        ContentLayout::Split { axis, at }
    }

    #[test]
    fn split_covers_the_window() {
        assert_eq!(
            split(SplitAxis::Horizontal, 936).rects(LogicalSize::new(1872, 996)),
            Some(TileRects {
                parent: LogicalSize::new(936, 996),
                child: LogicalSize::new(936, 996),
                offset: (936, 0),
            })
        );
        assert_eq!(
            split(SplitAxis::Vertical, 400).rects(LogicalSize::new(1000, 900)),
            Some(TileRects {
                parent: LogicalSize::new(1000, 400),
                child: LogicalSize::new(1000, 500),
                offset: (0, 400),
            })
        );
    }

    #[test]
    fn empty_tiles_are_rejected() {
        let window = LogicalSize::new(1000, 900);
        for (axis, length) in [(SplitAxis::Horizontal, 1000), (SplitAxis::Vertical, 900)] {
            for at in [0, length, length + 1, u32::MAX] {
                assert_eq!(split(axis, at).rects(window), None, "{axis:?} at {at}");
            }
        }
        assert_eq!(ContentLayout::Whole.rects(window), None);
    }

    #[test]
    fn a_seam_beyond_the_protocol_range_is_rejected() {
        let window = LogicalSize::new(u32::MAX, 900);
        let last = i32::MAX as u32;
        assert!(split(SplitAxis::Horizontal, last).rects(window).is_some());
        assert_eq!(split(SplitAxis::Horizontal, last + 1).rects(window), None);
    }

    #[test]
    fn content_tile_is_send_and_sync() {
        fn needs_send_sync<T: Send + Sync + 'static>() {}
        needs_send_sync::<ContentTile>();
    }

    #[test]
    fn returning_to_the_whole_layout_keeps_the_offset() {
        let mut position = TilePosition::default();
        position.set(Some((900, 0)));
        position.set(None);
        assert_eq!(position.split(), None);
        assert_eq!(position.offset(), (900, 0));
    }
}
