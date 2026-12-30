//! An event loop's sink to deliver events from the Wayland event callbacks.

use std::vec::Drain;

use crate::event::{DeviceEvent, DeviceId as RootDeviceId, Event, WindowEvent};
use crate::platform_impl::platform::DeviceId as PlatformDeviceId;
use crate::window::WindowId as RootWindowId;

use super::{DeviceId, WindowId};

/// An event loop's sink to deliver events from the Wayland event callbacks
/// to the winit's user.
#[derive(Debug, Default)]
pub struct EventSink {
    pub window_events: Vec<Event<()>>,

    /// Events that end the input on a content tile.
    ///
    /// They have to keep their order relative to the events from the compositor, so they are not
    /// part of [`Self::window_events`], which overtake those.
    content_events: Vec<Event<()>>,
}

impl EventSink {
    pub fn new() -> Self {
        Default::default()
    }

    /// Return `true` if there're pending events.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.window_events.is_empty()
    }

    /// Add new device event to a queue.
    #[inline]
    pub fn push_device_event(&mut self, event: DeviceEvent, device_id: DeviceId) {
        self.window_events.push(Event::DeviceEvent {
            event,
            device_id: RootDeviceId(PlatformDeviceId::Wayland(device_id)),
        });
    }

    /// Add new window event to a queue.
    #[inline]
    pub fn push_window_event(&mut self, event: WindowEvent, window_id: WindowId) {
        self.window_events.push(Event::WindowEvent { event, window_id: RootWindowId(window_id) });
    }

    /// Add new window event that ends the input on a content tile to a queue.
    ///
    /// Lock the state of the window until it is added. See [`Self::append_content_events`].
    #[inline]
    pub fn push_content_event(&mut self, event: WindowEvent, window_id: WindowId) {
        self.content_events.push(Event::WindowEvent { event, window_id: RootWindowId(window_id) });
    }

    /// Move the events that end the input on content tiles behind the events of this sink.
    ///
    /// Call this with the state of the window locked before adding a pointer event or a new touch.
    /// The user then sees the old input end first.
    #[inline]
    pub fn append_content_events(&mut self, other: &mut Self) {
        self.window_events.append(&mut other.content_events);
    }

    /// Remove the events that end the input on the content tile of a closed window.
    pub fn discard_content_events(&mut self, window_id: WindowId) {
        self.content_events.retain(
            |event| !matches!(event, Event::WindowEvent { window_id: id, .. } if id.0 == window_id),
        );
    }

    #[inline]
    pub fn append(&mut self, other: &mut Self) {
        self.window_events.append(&mut other.window_events);
    }

    #[inline]
    pub fn drain(&mut self) -> Drain<'_, Event<()>> {
        self.window_events.drain(..)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_events_follow_the_queued_events() {
        let window_id = WindowId(1);
        let event = |event| Event::WindowEvent { event, window_id: RootWindowId(window_id) };

        let mut shared = EventSink::new();
        shared.push_content_event(WindowEvent::Focused(false), window_id);
        shared.push_window_event(WindowEvent::Destroyed, window_id);

        // The events from the window itself don't take the others along.
        let mut sink = EventSink::new();
        sink.append(&mut shared);
        assert_eq!(sink.window_events, vec![event(WindowEvent::Destroyed)]);

        sink.append_content_events(&mut shared);
        assert_eq!(sink.window_events, vec![
            event(WindowEvent::Destroyed),
            event(WindowEvent::Focused(false)),
        ]);
        sink.append_content_events(&mut shared);
        assert_eq!(sink.window_events.len(), 2);
    }

    #[test]
    fn a_closed_window_gets_no_content_events() {
        let (closed, other) = (WindowId(1), WindowId(2));
        let mut shared = EventSink::new();
        shared.push_content_event(WindowEvent::Focused(false), closed);
        shared.push_content_event(WindowEvent::Destroyed, other);
        shared.push_content_event(WindowEvent::Focused(true), closed);
        shared.discard_content_events(closed);

        let mut sink = EventSink::new();
        sink.append_content_events(&mut shared);
        assert_eq!(sink.window_events, vec![Event::WindowEvent {
            event: WindowEvent::Destroyed,
            window_id: RootWindowId(other),
        }]);
    }

    #[test]
    fn discarding_content_events_keeps_the_other_events() {
        let window_id = WindowId(1);
        let mut shared = EventSink::new();
        shared.push_window_event(WindowEvent::Focused(false), window_id);
        shared.push_content_event(WindowEvent::Focused(true), window_id);
        shared.discard_content_events(window_id);
        assert_eq!(shared.window_events, vec![Event::WindowEvent {
            event: WindowEvent::Focused(false),
            window_id: RootWindowId(window_id),
        }]);
    }
}
