//! The input on the content surfaces, which the user gets as input on one window.

use crate::dpi::LogicalPosition;
use crate::event::{Touch, TouchPhase, WindowEvent};
use crate::platform_impl::wayland::{DeviceId, WindowId};

/// Convert a position on a content surface to a position in the window.
pub(crate) fn in_window(position: (f64, f64), offset: (i32, i32)) -> LogicalPosition<f64> {
    LogicalPosition::new(position.0 + f64::from(offset.0), position.1 + f64::from(offset.1))
}

/// The location in the window of a touch that moved to this position.
///
/// `offsets` are the positions of the two content surfaces in the window, starting with the one
/// that the touch began on. `last` is the last location of the touch.
///
/// The position should be relative to that first surface, but KWin 6.8 makes it relative to the
/// one that is under the finger now. The event doesn't tell which, so this takes the surface that
/// moves the touch the least, and the first one if there is no difference.
///
/// That is wrong, whatever the compositor does, if one event moves the touch by more than half the
/// distance between the origins of the surfaces. The location is then off by that distance, and
/// can stay so until the touch ends.
pub(crate) fn touch_location(
    position: (f64, f64),
    offsets: [(i32, i32); 2],
    last: LogicalPosition<f64>,
) -> LogicalPosition<f64> {
    let distance =
        |location: LogicalPosition<f64>| (location.x - last.x).hypot(location.y - last.y);
    let [first, other] = offsets.map(|offset| in_window(position, offset));
    if distance(other) < distance(first) {
        other
    } else {
        first
    }
}

/// A surface that holds content of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Content {
    /// The surface of the window itself.
    Parent,
    /// The surface of the content tile with this number.
    Child(u32),
}

/// What the user should hear about a pointer that enters or leaves a content surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PointerStep {
    /// The pointer entered the window.
    Enter,
    /// The pointer moved inside the window.
    Move,
    /// The pointer left the window.
    Leave,
    /// Nothing for now.
    Nothing,
}

/// The input of one seat on the content of a window.
///
/// It makes the content surfaces look like one window.
#[derive(Debug, Default)]
pub(crate) struct ContentInput {
    /// The surface that the pointer is on, including one that it left while the leave is held.
    pointer: Option<Content>,

    /// Whether the pointer left the surface, which the user doesn't know yet.
    leave_held: bool,

    /// Whether the pointer moved between the surfaces since it entered the window.
    crossed: bool,

    /// The last position of the pointer in the window that the user knows.
    position: Option<LogicalPosition<f64>>,

    /// The buttons that are held on the child surface that the pointer is on.
    buttons: Vec<u32>,

    /// The buttons whose next release the user must not see. They were either released on behalf
    /// of the compositor, or their press was ignored.
    ignored_releases: Vec<u32>,

    /// The touches on child surfaces: the number of the tile, the identifier, and the last
    /// location in the window.
    touches: Vec<(u32, i32, LogicalPosition<f64>)>,
}

impl ContentInput {
    /// The pointer entered the surface.
    ///
    /// After a [`PointerStep::Move`], the user has to hear about [`Self::take_lost_buttons`].
    pub fn enter(&mut self, content: Content) -> PointerStep {
        self.pointer = Some(content);
        self.crossed = std::mem::take(&mut self.leave_held);
        if self.crossed {
            PointerStep::Move
        } else {
            self.buttons.clear();
            PointerStep::Enter
        }
    }

    /// The pointer left the surface.
    ///
    /// The leave is held until [`Self::flush_leave`], in case the pointer enters the other surface.
    /// The buttons stay recorded until then for [`Self::take_lost_buttons`], but no longer count as
    /// held in [`Self::child_held`].
    pub fn leave(&mut self, content: Content) -> PointerStep {
        self.pointer = Some(content);
        self.leave_held = true;
        PointerStep::Nothing
    }

    /// Stop waiting for the pointer to enter the other surface.
    pub fn flush_leave(&mut self) -> PointerStep {
        if std::mem::take(&mut self.leave_held) {
            self.pointer = None;
            self.buttons.clear();
            PointerStep::Leave
        } else {
            PointerStep::Nothing
        }
    }

    /// The buttons that were still held on the child surface when the pointer entered another one.
    ///
    /// A held button keeps the pointer on its surface, so the compositor gave up on these. The
    /// user hears about no leave, and has to be told that they were released.
    pub fn take_lost_buttons(&mut self) -> Vec<u32> {
        let lost = std::mem::take(&mut self.buttons);
        self.ignored_releases.extend(&lost);
        lost
    }

    /// The pointer is at this position in the window.
    ///
    /// Returns whether to report it. When the surface under a resting pointer changes, the
    /// compositor sends its position again, which is not a motion for the user.
    pub fn moves_to(&mut self, position: LogicalPosition<f64>) -> bool {
        let known = self.position.replace(position) == Some(position);
        !(self.crossed && known)
    }

    /// Whether the pointer is on the surface of the tile.
    pub fn pointer_on(&self, tile: u32) -> bool {
        self.pointer == Some(Content::Child(tile)) && !self.leave_held
    }

    /// A button was pressed or released on the surface.
    ///
    /// Returns whether to report it.
    pub fn button(&mut self, content: Content, button: u32, pressed: bool) -> bool {
        self.buttons.retain(|held| *held != button);
        let ignored = self.ignored_releases.iter().position(|ignored| *ignored == button);
        if let Some(ignored) = ignored {
            self.ignored_releases.remove(ignored);
        }

        if !pressed {
            return ignored.is_none();
        }

        if content != Content::Parent {
            self.buttons.push(button);
        }
        true
    }

    /// A button was pressed or released on the surface of a tile that was destroyed already.
    ///
    /// A tile is kept for a pointer that is known to be on it. This happens only if the tile is
    /// destroyed when the enter was read, but the pointer frame with it was not handled yet.
    ///
    /// The user hears about neither. The release can still arrive on the parent surface, where it
    /// has to be ignored as well.
    pub fn dropped_tile_button(&mut self, button: u32, pressed: bool) {
        self.ignored_releases.retain(|ignored| *ignored != button);
        if pressed {
            self.ignored_releases.push(button);
        }
    }

    /// A touch started or ended on the surface.
    ///
    /// Returns whether to report it, which is false for the end of a touch that was taken.
    pub fn touch(&mut self, content: Content, id: i32, down: bool) -> bool {
        let Content::Child(tile) = content else {
            // The compositor has reused the identifier, so the old touch is over.
            if down {
                self.touches.retain(|(_, held, _)| *held != id);
            }
            return true;
        };

        let held = self.touches.iter().position(|(_, held, _)| *held == id);
        if let Some(held) = held {
            self.touches.remove(held);
        }
        if down {
            self.touches.push((tile, id, LogicalPosition::new(0., 0.)));
        }
        down || held.is_some()
    }

    /// Store the location in the window of a touch on the surface.
    ///
    /// Returns whether to report it, which is false for a touch that was taken.
    pub fn move_touch(
        &mut self,
        content: Content,
        id: i32,
        location: LogicalPosition<f64>,
    ) -> bool {
        if content == Content::Parent {
            return true;
        }

        let touch = self.touches.iter_mut().find(|(_, held, _)| *held == id);
        touch.map(|touch| touch.2 = location).is_some()
    }

    /// Whether a button or a touch is held on the surface of the tile.
    pub fn child_held(&self, tile: u32) -> bool {
        (self.pointer_on(tile) && !self.buttons.is_empty())
            || self.touches.iter().any(|(held, ..)| *held == tile)
    }

    /// End the touches on the tile, and return them with their last location in the window.
    ///
    /// Events from the compositor for these touches are ignored afterwards.
    pub fn take_touches(&mut self, tile: u32) -> Vec<(i32, LogicalPosition<f64>)> {
        let (taken, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.touches).into_iter().partition(|(held, ..)| *held == tile);
        self.touches = kept;
        taken.into_iter().map(|(_, id, location)| (id, location)).collect()
    }

    /// The seat lost its pointer, so no release will follow.
    ///
    /// Returns whether a button was held on the child surface.
    pub fn pointer_removed(&mut self) -> bool {
        self.pointer = None;
        self.ignored_releases.clear();
        !std::mem::take(&mut self.buttons).is_empty()
    }

    /// The seat lost its touch device, so no touch will end.
    ///
    /// Returns whether a touch was held on the child surface.
    pub fn touch_removed(&mut self) -> bool {
        !std::mem::take(&mut self.touches).is_empty()
    }
}

/// The events that cancel the given touches, whose locations are in the window.
pub(crate) fn cancel_touches(
    touches: Vec<(i32, LogicalPosition<f64>)>,
    scale_factor: f64,
) -> impl Iterator<Item = WindowEvent> {
    let device_id = crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(DeviceId));
    touches.into_iter().map(move |(id, location)| {
        WindowEvent::Touch(Touch {
            device_id,
            phase: TouchPhase::Cancelled,
            location: location.to_physical(scale_factor),
            force: None,
            id: id as u64,
        })
    })
}

/// The held leaves that have to be reported now.
#[derive(Debug, Clone, Copy)]
pub(crate) enum DueLeaves<'a, S> {
    /// All of them, because the batch of events is over.
    All,
    /// The ones of a seat that is gone.
    Seat(&'a S),
    /// The ones of a seat whose pointer is about to enter this window, except for that window.
    Elsewhere(&'a S, WindowId),
}

/// Remove the due ones from the held leaves, and return them.
///
/// Each leave consists of a seat and the window that its pointer left.
pub(crate) fn take_due_leaves<S: PartialEq>(
    held: &mut Vec<(S, WindowId)>,
    due: DueLeaves<'_, S>,
) -> Vec<(S, WindowId)> {
    let (due, kept) = std::mem::take(held).into_iter().partition(|(seat, window_id)| match due {
        DueLeaves::All => true,
        DueLeaves::Seat(removed) => seat == removed,
        DueLeaves::Elsewhere(entering, entered) => seat == entering && *window_id != entered,
    });
    *held = kept;
    due
}

#[cfg(test)]
mod tests {
    use super::super::TilePosition;
    use super::Content::Parent;
    use super::*;
    use crate::dpi::PhysicalPosition;

    /// The number of the content tile in most tests.
    const TILE: u32 = 1;
    const CHILD: Content = Content::Child(TILE);

    const BTN_LEFT: u32 = 272;

    #[test]
    fn crossing_the_seam_is_a_move() {
        let mut input = ContentInput::default();
        assert_eq!(input.enter(Parent), PointerStep::Enter);
        for content in [CHILD, Parent] {
            let left = if content == CHILD { Parent } else { CHILD };
            assert_eq!(input.leave(left), PointerStep::Nothing);
            assert_eq!(input.enter(content), PointerStep::Move);
            assert_eq!(input.flush_leave(), PointerStep::Nothing);
        }
    }

    #[test]
    fn a_pointer_that_was_inside_before_the_tile_crosses_the_seam() {
        // The enter predates the tracking.
        let mut input = ContentInput::default();
        assert_eq!(input.leave(Parent), PointerStep::Nothing);
        assert_eq!(input.enter(CHILD), PointerStep::Move);
    }

    #[test]
    fn leaving_the_window_is_reported_after_the_batch() {
        let mut input = ContentInput::default();
        input.enter(CHILD);
        assert_eq!(input.leave(CHILD), PointerStep::Nothing);
        assert_eq!(input.flush_leave(), PointerStep::Leave);
        assert_eq!(input.flush_leave(), PointerStep::Nothing);
    }

    #[test]
    fn a_late_enter_is_a_leave_and_enter() {
        let mut input = ContentInput::default();
        input.enter(Parent);
        assert_eq!(input.leave(Parent), PointerStep::Nothing);
        assert_eq!(input.flush_leave(), PointerStep::Leave);
        assert_eq!(input.enter(CHILD), PointerStep::Enter);
    }

    #[test]
    fn leave_clears_held_buttons() {
        let mut input = ContentInput::default();
        input.enter(CHILD);
        assert!(input.button(CHILD, BTN_LEFT, true));
        assert!(input.child_held(TILE));
        input.leave(CHILD);
        input.flush_leave();
        assert!(!input.child_held(TILE));
    }

    #[test]
    fn releasing_everything_ends_the_hold() {
        let mut input = ContentInput::default();
        input.enter(CHILD);
        input.button(CHILD, BTN_LEFT, true);
        input.touch(CHILD, 4, true);
        assert!(input.button(CHILD, BTN_LEFT, false));
        assert!(input.child_held(TILE));
        assert!(input.touch(CHILD, 4, false));
        assert!(!input.child_held(TILE));
    }

    #[test]
    fn a_tile_is_needed_until_the_pointer_leaves_it() {
        let mut input = ContentInput::default();
        assert!(!input.pointer_on(TILE));
        input.enter(CHILD);
        assert!(input.pointer_on(TILE));

        // Any number of clicks without a motion stays on the tile.
        for _ in 0..2 {
            assert!(input.button(CHILD, BTN_LEFT, true));
            assert!(input.button(CHILD, BTN_LEFT, false));
            assert!(input.pointer_on(TILE));
        }

        // The tile isn't needed for the leave that is held.
        input.leave(CHILD);
        assert!(!input.pointer_on(TILE));
        assert_eq!(input.enter(Parent), PointerStep::Move);
        assert!(!input.pointer_on(TILE));
    }

    #[test]
    fn a_new_split_does_not_take_over_the_input_on_the_old_tile() {
        let new = Content::Child(2);
        let mut input = ContentInput::default();
        input.enter(CHILD);
        input.button(CHILD, BTN_LEFT, true);
        input.touch(CHILD, 4, true);

        // Otherwise the old tile would delay the stop of the new one.
        assert!(input.child_held(TILE));
        assert!(!input.child_held(2));
        assert!(!input.pointer_on(2));
        assert_eq!(input.take_touches(2), vec![]);

        // The pointer moves from one to the other when the user moves it.
        input.button(CHILD, BTN_LEFT, false);
        input.leave(CHILD);
        assert_eq!(input.enter(new), PointerStep::Move);
        assert!(input.pointer_on(2));
        assert!(!input.pointer_on(TILE));
    }

    #[test]
    fn a_pointer_that_changes_surface_without_moving_is_not_a_motion() {
        let (old, new) = (LogicalPosition::new(950., 20.), LogicalPosition::new(951., 20.));
        let mut input = ContentInput::default();
        input.enter(CHILD);
        assert!(input.moves_to(old));

        // The release of a button moves the pointer to the surface below it.
        input.leave(CHILD);
        input.enter(Parent);
        assert!(!input.moves_to(old));

        // A motion is reported once, although it follows an enter with the same position.
        input.leave(Parent);
        input.enter(CHILD);
        assert!(input.moves_to(new));
        assert!(!input.moves_to(new));
        assert!(input.moves_to(old));
    }

    #[test]
    fn motion_is_always_reported_without_a_crossing() {
        let position = LogicalPosition::new(10., 20.);
        let mut input = ContentInput::default();
        for _ in 0..2 {
            input.enter(Parent);
            assert!(input.moves_to(position));
            assert!(input.moves_to(position));
            input.leave(Parent);
            assert_eq!(input.flush_leave(), PointerStep::Leave);
        }

        // Leaving the window ends the effect of a crossing.
        input.enter(CHILD);
        input.leave(CHILD);
        input.enter(Parent);
        input.moves_to(position);
        input.leave(Parent);
        input.flush_leave();
        input.enter(Parent);
        assert!(input.moves_to(position));
    }

    #[test]
    fn a_button_that_the_compositor_dropped_is_released_once() {
        // The pointer can only change surface with a button held if the compositor gave up on it.
        let mut input = ContentInput::default();
        input.enter(CHILD);
        input.button(CHILD, BTN_LEFT, true);
        input.leave(CHILD);
        assert_eq!(input.enter(Parent), PointerStep::Move);
        assert_eq!(input.take_lost_buttons(), vec![BTN_LEFT]);
        assert_eq!(input.take_lost_buttons(), vec![]);
        assert!(!input.button(Parent, BTN_LEFT, false), "a late release is not repeated");

        // The next click is a new one.
        assert!(input.button(Parent, BTN_LEFT, true));
        assert!(input.button(Parent, BTN_LEFT, false));
    }

    #[test]
    fn crossing_the_seam_loses_no_button() {
        let mut input = ContentInput::default();
        input.enter(CHILD);
        input.button(CHILD, BTN_LEFT, true);
        input.button(CHILD, BTN_LEFT, false);
        input.leave(CHILD);
        input.enter(Parent);
        assert_eq!(input.take_lost_buttons(), vec![]);
    }

    #[test]
    fn a_press_on_the_window_can_end_on_the_tile() {
        let mut input = ContentInput::default();
        input.enter(Parent);
        assert!(input.button(Parent, BTN_LEFT, true));
        input.leave(Parent);
        assert_eq!(input.enter(CHILD), PointerStep::Move);
        assert_eq!(input.take_lost_buttons(), vec![]);
        assert!(input.button(CHILD, BTN_LEFT, false));
    }

    #[test]
    fn leaving_the_window_forgets_held_buttons() {
        // The user hears about the leave, as for a window without a tile.
        let mut input = ContentInput::default();
        input.enter(CHILD);
        input.button(CHILD, BTN_LEFT, true);
        input.leave(CHILD);
        assert_eq!(input.flush_leave(), PointerStep::Leave);
        assert_eq!(input.enter(Parent), PointerStep::Enter);
        assert_eq!(input.take_lost_buttons(), vec![]);
    }

    #[test]
    fn removing_the_content_ends_only_the_touches_on_it() {
        let mut input = ContentInput::default();
        input.enter(CHILD);
        input.button(CHILD, BTN_LEFT, true);
        input.touch(Parent, 3, true);
        input.touch(CHILD, 4, true);
        let location = LogicalPosition::new(950., 20.);
        assert!(input.move_touch(CHILD, 4, location));

        assert_eq!(input.take_touches(TILE), vec![(4, location)]);
        assert_eq!(input.take_touches(TILE), vec![]);
        assert!(!input.move_touch(CHILD, 4, location));
        assert!(!input.touch(CHILD, 4, false));

        // The compositor still reports what the pointer does.
        assert!(input.pointer_on(TILE));
        assert!(input.child_held(TILE));
        assert!(input.button(CHILD, BTN_LEFT, false));
    }

    #[test]
    fn a_removed_pointer_needs_no_tile() {
        let mut input = ContentInput::default();
        input.enter(CHILD);
        input.pointer_removed();
        assert!(!input.pointer_on(TILE));

        // A new pointer starts over.
        assert_eq!(input.enter(Parent), PointerStep::Enter);
    }

    #[test]
    fn ended_touches_are_cancelled() {
        let device_id = crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(DeviceId));
        let events = cancel_touches(vec![(4, LogicalPosition::new(950., 20.))], 1.5);
        assert_eq!(events.collect::<Vec<_>>(), vec![WindowEvent::Touch(Touch {
            device_id,
            phase: TouchPhase::Cancelled,
            location: PhysicalPosition::new(1425., 30.),
            force: None,
            id: 4,
        })]);
    }

    #[test]
    fn a_press_on_a_dropped_tile_is_ignored_with_its_release() {
        // The tile was destroyed after the enter was read, but before its frame was handled. If the
        // enter was handled, the tile is kept instead. If it is read later, the surface has no
        // data, and the handler skips the events on it.
        let mut input = ContentInput::default();
        input.dropped_tile_button(BTN_LEFT, true);
        input.enter(Parent);
        assert!(!input.button(Parent, BTN_LEFT, false));
        // The next click is a new one.
        assert!(input.button(Parent, BTN_LEFT, true));
        assert!(input.button(Parent, BTN_LEFT, false));
    }

    #[test]
    fn a_click_on_a_dropped_tile_leaves_no_trace() {
        let mut input = ContentInput::default();
        input.dropped_tile_button(BTN_LEFT, true);
        input.dropped_tile_button(BTN_LEFT, false);
        input.enter(Parent);
        assert!(input.button(Parent, BTN_LEFT, false));
    }

    #[test]
    fn a_reused_touch_id_ends_the_old_touch() {
        // The compositor never reported the end of the first touch.
        let mut input = ContentInput::default();
        input.touch(CHILD, 4, true);
        assert!(input.touch(Parent, 4, true));
        assert!(!input.child_held(TILE));
        assert_eq!(input.take_touches(TILE), vec![]);
    }

    #[test]
    fn a_removed_device_holds_nothing() {
        let mut input = ContentInput::default();
        input.enter(CHILD);
        input.button(CHILD, BTN_LEFT, true);
        input.touch(CHILD, 4, true);
        assert!(input.pointer_removed());
        assert!(input.child_held(TILE));
        assert!(input.touch_removed());
        assert!(!input.child_held(TILE));
    }

    #[test]
    fn removing_an_idle_device_ends_nothing() {
        // What is held on the parent doesn't delay a stop.
        let mut input = ContentInput::default();
        input.enter(Parent);
        input.button(Parent, BTN_LEFT, true);
        input.touch(Parent, 4, true);
        assert!(!input.pointer_removed());
        assert!(!input.touch_removed());

        // The other device still holds something.
        input.touch(CHILD, 5, true);
        assert!(!input.pointer_removed());
        assert!(input.child_held(TILE));
    }

    #[test]
    fn positions_use_the_offset_of_the_latest_split() {
        let mut position = TilePosition::default();
        position.set(Some((900, 0)));
        assert_eq!(position.split(), Some((900, 0)));
        assert_eq!(in_window((10., 20.), position.offset()), LogicalPosition::new(910., 20.));
        // A drag of the pointer past the edge of the child is still inside the window.
        assert_eq!(in_window((-50., -5.), position.offset()), LogicalPosition::new(850., -5.));

        position.set(Some((0, 400)));
        assert_eq!(in_window((10., 20.), position.offset()), LogicalPosition::new(10., 420.));
    }

    /// Follow a touch along the axis that is split, and return its locations.
    ///
    /// The seam is at 900, and `child` tells whether the touch begins on the child. `sent` are the
    /// positions from the compositor, relative to whichever surface it chose.
    fn follow_touch(child: bool, start: f64, sent: &[f64]) -> Vec<f64> {
        let offsets = if child { [(900, 0), (0, 0)] } else { [(0, 0), (900, 0)] };
        let mut last = LogicalPosition::new(start, 20.);
        let follow = |&along: &f64| {
            last = touch_location((along, 20.), offsets, last);
            assert_eq!(last.y, 20.);
            last.x
        };
        sent.iter().map(follow).collect()
    }

    #[test]
    fn a_touch_crosses_the_seam_if_positions_follow_the_finger() {
        // KWin sends positions relative to the surface that is under the finger.
        assert_eq!(follow_touch(false, 880., &[890., 0., 10., 0., 890.]), [
            890., 900., 910., 900., 890.
        ]);
        assert_eq!(follow_touch(true, 910., &[0., 890., 880., 890., 0.]), [
            900., 890., 880., 890., 900.
        ]);
    }

    #[test]
    fn a_touch_crosses_the_seam_if_positions_stay_on_the_first_surface() {
        // This is what the protocol asks for.
        assert_eq!(follow_touch(false, 880., &[890., 900., 910., 900., 890.]), [
            890., 900., 910., 900., 890.
        ]);
        assert_eq!(follow_touch(true, 910., &[0., -10., -20., -10., 0.]), [
            900., 890., 880., 890., 900.
        ]);
    }

    #[test]
    fn a_fast_touch_that_follows_the_protocol_stays_on_the_first_surface() {
        // Up to half of the offset between the surfaces in one event.
        assert_eq!(follow_touch(false, 880., &[430., 0., 450., 900., 1350.]), [
            430., 0., 450., 900., 1350.
        ]);
        assert_eq!(follow_touch(true, 910., &[460., 900., 450., 0., -450.]), [
            1360., 1800., 1350., 900., 450.
        ]);
    }

    #[test]
    fn a_fast_touch_crosses_the_seam_if_positions_follow_the_finger() {
        // Just below half of the offset between the surfaces in one event.
        assert_eq!(follow_touch(false, 880., &[425., 0., 870.]), [1325., 900., 870.]);
        assert_eq!(follow_touch(true, 1325., &[880., 435., 420.]), [880., 435., 420.]);
    }

    #[test]
    fn a_touch_survives_a_change_of_the_seam() {
        // The compositor still uses the old seam at 900 for a moment, and then the new one.
        let mut last = LogicalPosition::new(1000., 20.);
        for (sent, expected) in [(110., 960.), (170., 1020.), (180., 1030.)] {
            last = touch_location((sent, 20.), [(0, 0), (850, 0)], last);
            assert_eq!(last, LogicalPosition::new(expected, 20.));
        }
        // Without a tile there is one surface left.
        let location = touch_location((1040., 20.), [(0, 0); 2], last);
        assert_eq!(location, LogicalPosition::new(1040., 20.));
    }

    #[test]
    fn a_touch_crosses_the_seam_between_top_and_bottom() {
        let last = LogicalPosition::new(20., 390.);
        let location = touch_location((21., 5.), [(0, 0), (0, 400)], last);
        assert_eq!(location, LogicalPosition::new(21., 405.));
    }

    #[test]
    fn entering_a_window_ends_the_held_leaves_elsewhere() {
        let (a, b) = (WindowId(1), WindowId(2));
        let (seat, other_seat) = (10, 20);
        let mut held = vec![(seat, a), (other_seat, a), (seat, b)];

        // The pointer may only have crossed the seam of the window that it enters, and the leave of
        // another seat has to wait for its own enter.
        assert_eq!(take_due_leaves(&mut held, DueLeaves::Elsewhere(&seat, b)), vec![(seat, a)]);
        assert_eq!(held, vec![(other_seat, a), (seat, b)]);

        // The end of the batch ends all of them.
        assert_eq!(take_due_leaves(&mut held, DueLeaves::All), vec![(other_seat, a), (seat, b)]);
        assert!(held.is_empty());
    }

    #[test]
    fn removing_a_seat_ends_only_its_own_held_leaves() {
        let (a, b) = (WindowId(1), WindowId(2));
        let (seat, other_seat) = (10, 20);
        let mut held = vec![(other_seat, a), (seat, a), (seat, b)];
        assert_eq!(take_due_leaves(&mut held, DueLeaves::Seat(&seat)), vec![(seat, a), (seat, b)]);
        assert_eq!(held, vec![(other_seat, a)]);
    }
}
