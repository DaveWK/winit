//! Touch handling.

use tracing::warn;

use sctk::reexports::client::protocol::wl_seat::WlSeat;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::protocol::wl_touch::WlTouch;
use sctk::reexports::client::{Connection, Proxy, QueueHandle};

use sctk::compositor::SurfaceData;
use sctk::seat::touch::{TouchData, TouchHandler};

use crate::dpi::LogicalPosition;
use crate::event::{Touch, TouchPhase, WindowEvent};

use crate::platform_impl::wayland::state::WinitState;
use crate::platform_impl::wayland::window::{in_window, Content};
use crate::platform_impl::wayland::{self, DeviceId, WindowId};

impl TouchHandler for WinitState {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        touch: &WlTouch,
        _: u32,
        _: u32,
        surface: WlSurface,
        id: i32,
        position: (f64, f64),
    ) {
        // The content tile is a child of the surface of its window.
        let parent_surface = surface.data::<SurfaceData>().and_then(|data| data.parent_surface());
        let window_id = wayland::make_wid(parent_surface.unwrap_or(&surface));
        let mut window = match self.windows.get_mut().get(&window_id) {
            Some(window) => window.lock().unwrap(),
            None => return,
        };
        let (content, offset) = match window.content_surface(&surface) {
            Some(content) => content,
            None => return,
        };

        let seat_state = match self.seats.get_mut(&touch.seat().id()) {
            Some(seat_state) => seat_state,
            None => {
                warn!("Received wl_touch::down without seat");
                return;
            },
        };

        // Update the state of the point.
        let location = in_window(position, offset);
        let old_point =
            seat_state.touch_map.insert(id, TouchPoint { window_id, content, location });

        let input = window.content_input(&touch.seat().id());
        input.touch(content, id, true);
        input.move_touch(content, id, location);

        self.events_sink.append_content_events(&mut self.window_events_sink.lock().unwrap());
        self.events_sink.push_window_event(
            WindowEvent::Touch(Touch {
                device_id: crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(
                    DeviceId,
                )),
                phase: TouchPhase::Started,
                location: location.to_physical(window.scale_factor()),
                force: None,
                id: id as u64,
            }),
            window_id,
        );
        drop(window);

        // The compositor has reused the identifier, so an old touch on another window is over.
        if let Some(old_point) = old_point.filter(|old_point| old_point.window_id != window_id) {
            if let Some(window) = self.windows.get_mut().get(&old_point.window_id) {
                let mut window = window.lock().unwrap();
                window.content_input(&touch.seat().id()).touch(old_point.content, id, false);
            }
        }
    }

    fn up(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        touch: &WlTouch,
        _: u32,
        _: u32,
        id: i32,
    ) {
        let seat_state = match self.seats.get_mut(&touch.seat().id()) {
            Some(seat_state) => seat_state,
            None => {
                warn!("Received wl_touch::up without seat");
                return;
            },
        };

        // Remove the touch point.
        let touch_point = match seat_state.touch_map.remove(&id) {
            Some(touch_point) => touch_point,
            None => return,
        };

        let window_id = touch_point.window_id;
        let mut window = match self.windows.get_mut().get(&window_id) {
            Some(window) => window.lock().unwrap(),
            None => return,
        };

        // The user may know already that the touch was cancelled.
        if !window.content_input(&touch.seat().id()).touch(touch_point.content, id, false) {
            return;
        }

        self.events_sink.push_window_event(
            WindowEvent::Touch(Touch {
                device_id: crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(
                    DeviceId,
                )),
                phase: TouchPhase::Ended,
                location: touch_point.location.to_physical(window.scale_factor()),
                force: None,
                id: id as u64,
            }),
            window_id,
        );
    }

    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        touch: &WlTouch,
        _: u32,
        id: i32,
        position: (f64, f64),
    ) {
        let seat_state = match self.seats.get_mut(&touch.seat().id()) {
            Some(seat_state) => seat_state,
            None => {
                warn!("Received wl_touch::motion without seat");
                return;
            },
        };

        // Remove the touch point.
        let touch_point = match seat_state.touch_map.get_mut(&id) {
            Some(touch_point) => touch_point,
            None => return,
        };

        let window_id = touch_point.window_id;
        let mut window = match self.windows.get_mut().get(&window_id) {
            Some(window) => window.lock().unwrap(),
            None => return,
        };

        let location = window.touch_location(touch_point.content, position, touch_point.location);

        // The user may know already that the touch was cancelled.
        let input = window.content_input(&touch.seat().id());
        if !input.move_touch(touch_point.content, id, location) {
            return;
        }
        touch_point.location = location;

        self.events_sink.push_window_event(
            WindowEvent::Touch(Touch {
                device_id: crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(
                    DeviceId,
                )),
                phase: TouchPhase::Moved,
                location: location.to_physical(window.scale_factor()),
                force: None,
                id: id as u64,
            }),
            window_id,
        );
    }

    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, touch: &WlTouch) {
        let seat_state = match self.seats.get_mut(&touch.seat().id()) {
            Some(seat_state) => seat_state,
            None => {
                warn!("Received wl_touch::cancel without seat");
                return;
            },
        };

        for (id, touch_point) in seat_state.touch_map.drain() {
            let window_id = touch_point.window_id;
            let mut window = match self.windows.get_mut().get(&window_id) {
                Some(window) => window.lock().unwrap(),
                // The touches on other windows still have to be cancelled.
                None => continue,
            };

            // The user may know already that the touch was cancelled.
            if !window.content_input(&touch.seat().id()).touch(touch_point.content, id, false) {
                continue;
            }

            let location = touch_point.location.to_physical(window.scale_factor());

            self.events_sink.push_window_event(
                WindowEvent::Touch(Touch {
                    device_id: crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(
                        DeviceId,
                    )),
                    phase: TouchPhase::Cancelled,
                    location,
                    force: None,
                    id: id as u64,
                }),
                window_id,
            );
        }
    }

    fn shape(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: i32,
        _: f64,
        _: f64,
    ) {
        // Blank.
    }

    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch, _: i32, _: f64) {
        // Blank.
    }
}

/// The state of the touch point.
#[derive(Debug)]
pub struct TouchPoint {
    /// The window on which the point is present.
    pub window_id: WindowId,

    /// The part of the content on which the point is present.
    pub content: Content,

    /// The location of the point in the window.
    pub location: LogicalPosition<f64>,
}

pub trait TouchDataExt {
    fn seat(&self) -> &WlSeat;
}

impl TouchDataExt for WlTouch {
    fn seat(&self) -> &WlSeat {
        self.data::<TouchData>().expect("failed to get touch data.").seat()
    }
}

sctk::delegate_touch!(WinitState);
