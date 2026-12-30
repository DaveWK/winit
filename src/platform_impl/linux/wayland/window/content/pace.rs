//! The pacing of redraws with the frame callbacks of the content surfaces.

/// The wait for the compositor to ask for the next frame of a window.
///
/// Every wait has a generation, which its frame callbacks carry. The first callback of the current
/// generation ends the wait, whichever surface it is for. All others are ignored.
#[derive(Debug, Default)]
pub(crate) struct FramePace {
    /// The generation of the latest wait, or 0 before the first one.
    generation: u64,

    /// Whether that wait goes on.
    waiting: bool,
}

impl FramePace {
    /// Wait for a frame callback, and return the generation that it has to carry.
    ///
    /// This joins the current wait if there is one.
    pub fn request(&mut self) -> u64 {
        if !self.waiting {
            self.generation += 1;
            self.waiting = true;
        }
        self.generation
    }

    /// A frame callback of the generation arrived.
    ///
    /// Returns whether it ended the wait.
    pub fn done(&mut self, generation: u64) -> bool {
        let done = self.waiting && generation == self.generation;
        if done {
            self.waiting = false;
        }
        done
    }

    /// Whether redraws have to wait for a frame callback.
    pub fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// Stop waiting, and ignore the callbacks that are still outstanding.
    fn stop(&mut self) {
        self.waiting = false;
    }
}

/// How a content tile takes part in the [`FramePace`] of its window.
#[derive(Debug, Default)]
pub(crate) struct TilePace {
    /// The latest generation with a callback for the tile, or 0 without any.
    requested: u64,

    /// The latest generation when the tile was detached, or [`None`] while it is in use.
    detached: Option<u64>,
}

impl TilePace {
    /// The window waits for a callback of the generation while its content is split.
    ///
    /// Returns whether to request one for the tile as well. That is also the case when the window
    /// was not split yet at the start of the wait. A detached tile needs none.
    pub fn request(&mut self, generation: u64) -> bool {
        let request = self.detached.is_none() && self.requested != generation;
        if request {
            self.requested = generation;
        }
        request
    }

    /// The content of the tile was removed.
    ///
    /// The next request starts a new wait, because the callbacks that are outstanding belong to
    /// older commits.
    pub fn detach(&mut self, pace: &mut FramePace) {
        pace.stop();
        self.detached = Some(pace.generation);
    }

    /// The content is split again, so the tile is back in use.
    pub fn split(&mut self) {
        self.detached = None;
    }

    /// Whether a callback arrived that was requested after the tile was detached.
    ///
    /// Such a callback is always for the parent surface, see [`Self::request`]. While the content
    /// is `split`, the tile may have been given new content, so it is never retired.
    pub fn is_retired(&self, split: bool, pace: &FramePace) -> bool {
        // NOTE: Only a callback ends a wait that started since then. The other way is to detach or
        // drop the tile, which starts over.
        let finished = pace.generation - u64::from(pace.waiting);
        !split && self.detached.is_some_and(|detached| finished > detached)
    }

    /// The tile is about to be destroyed, which discards its outstanding callbacks.
    ///
    /// `split` tells whether the content was still split. The parent then covers only a part of
    /// the window, and might never receive its callback if that part is hidden.
    pub fn dropped(&self, split: bool, pace: &mut FramePace) {
        if split || self.detached.is_none() {
            pace.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_callback_releases_the_redraw() {
        let mut pace = FramePace::default();
        assert!(!pace.is_waiting());
        assert_eq!(pace.request(), 1);
        assert!(pace.is_waiting());
        assert!(pace.done(1));
        assert!(!pace.is_waiting());
        // The callback of the other surface comes later.
        assert!(!pace.done(1));
    }

    #[test]
    fn stale_callbacks_are_ignored() {
        let mut pace = FramePace::default();
        pace.request();
        assert!(pace.done(1));
        assert_eq!(pace.request(), 2);
        assert!(!pace.done(1));
        assert!(pace.is_waiting());
        assert!(pace.done(2));
    }

    #[test]
    fn requests_while_waiting_share_a_generation() {
        let mut pace = FramePace::default();
        assert_eq!(pace.request(), 1);
        assert_eq!(pace.request(), 1);
        assert!(pace.done(1));
    }

    #[test]
    fn a_tile_gets_one_callback_per_generation() {
        let mut pace = FramePace::default();
        let mut tile = TilePace::default();
        // The window was whole when it started to wait, and is split by the second request.
        pace.request();
        assert!(tile.request(pace.request()));
        assert!(!tile.request(pace.request()));
        pace.done(1);
        assert!(tile.request(pace.request()));
    }

    #[test]
    fn a_detached_tile_retires_with_a_later_callback() {
        let mut pace = FramePace::default();
        let mut tile = TilePace::default();
        tile.request(pace.request());
        assert!(!tile.is_retired(false, &pace));

        // A callback from before is still outstanding. It must neither keep the window waiting nor
        // count once the next one is requested.
        tile.detach(&mut pace);
        assert!(!pace.is_waiting());
        assert!(!pace.done(1));
        assert!(!tile.is_retired(false, &pace));

        assert_eq!(pace.request(), 2);
        assert!(!tile.request(2), "only the callback of the parent counts");
        assert!(!pace.done(1));
        assert!(pace.is_waiting());
        assert!(!tile.is_retired(false, &pace));

        assert!(pace.done(2));
        assert!(tile.is_retired(false, &pace));
        pace.request();
        assert!(tile.is_retired(false, &pace));
    }

    #[test]
    fn a_tile_that_is_idle_when_detached_waits_for_a_callback() {
        let mut pace = FramePace::default();
        let mut tile = TilePace::default();
        tile.request(pace.request());
        pace.done(1);
        assert!(!tile.is_retired(false, &pace));
        tile.detach(&mut pace);
        assert!(!tile.is_retired(false, &pace));
        pace.request();
        pace.done(2);
        assert!(tile.is_retired(false, &pace));
    }

    #[test]
    fn a_new_split_ends_the_retirement() {
        let mut pace = FramePace::default();
        let mut tile = TilePace::default();
        tile.detach(&mut pace);
        pace.request();
        pace.done(1);
        assert!(tile.is_retired(false, &pace));

        tile.split();
        assert!(!tile.is_retired(false, &pace));
        assert!(tile.request(pace.request()));

        tile.detach(&mut pace);
        assert!(!tile.is_retired(false, &pace));
        pace.request();
        assert!(!pace.done(2));
        assert!(pace.done(3));
        assert!(tile.is_retired(false, &pace));
    }

    #[test]
    fn a_tile_does_not_retire_while_the_layout_is_split() {
        let mut pace = FramePace::default();
        let mut tile = TilePace::default();
        tile.detach(&mut pace);
        pace.request();
        pace.done(1);
        assert!(!tile.is_retired(true, &pace));
        assert!(tile.is_retired(false, &pace));
    }

    #[test]
    fn dropping_a_tile_in_use_ends_the_wait() {
        // Its callback never arrives, and the one of a covered parent may not either.
        let mut pace = FramePace::default();
        let mut tile = TilePace::default();
        tile.request(pace.request());
        tile.dropped(false, &mut pace);
        assert!(!pace.is_waiting());
        assert!(!pace.done(1));
    }

    #[test]
    fn dropping_a_detached_tile_keeps_the_wait() {
        let mut pace = FramePace::default();
        let mut tile = TilePace::default();
        tile.detach(&mut pace);
        pace.request();
        tile.dropped(false, &mut pace);
        assert!(pace.is_waiting());

        // The parent still covers only its part, so the window has to be redrawn.
        tile.dropped(true, &mut pace);
        assert!(!pace.is_waiting());
    }
}
