use std::{
    sync::{Arc, Mutex, Weak},
    time::Instant,
};

/// Members advance independently from the same epoch without locking around
/// sleeps, controller I/O or sends.
#[derive(Default)]
pub(crate) struct Timeline(Mutex<State>);

#[derive(Default)]
struct State {
    active: Option<Active>,
    seed: Weak<u32>,
}

struct Active {
    epoch: Instant,
    members: usize,
    _seed: Option<Arc<u32>>,
}

pub(crate) struct Member<'a> {
    timeline: &'a Timeline,
    pub(crate) epoch: Instant,
}

impl Timeline {
    /// Reserve before priming. Overlapping producers and members share a root,
    /// but a failed prime neither starts the clock nor pins the next root.
    pub(crate) fn reserve_seed(&self, candidate: u32) -> Arc<u32> {
        let mut state = self.0.lock().unwrap();
        if let Some(seed) = state.seed.upgrade() {
            return seed;
        }
        let seed = Arc::new(candidate);
        state.seed = Arc::downgrade(&seed);
        seed
    }

    pub(crate) fn join(&self, now: impl FnOnce() -> Instant) -> Member<'_> {
        let mut state = self.0.lock().unwrap();
        let State { active, seed } = &mut *state;
        let active = active.get_or_insert_with(|| Active {
            epoch: now(),
            members: 0,
            _seed: seed.upgrade(),
        });
        active.members += 1;
        Member {
            timeline: self,
            epoch: active.epoch,
        }
    }
}

impl Drop for Member<'_> {
    fn drop(&mut self) {
        let mut state = self.timeline.0.lock().unwrap();
        let active = state.active.as_mut().unwrap();
        active.members -= 1;
        if active.members == 0 {
            state.active = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn priming_shares_seed_without_starting_the_clock() {
        let timeline = Timeline::default();
        let first = timeline.reserve_seed(7);
        let second = timeline.reserve_seed(9);
        assert!(Arc::ptr_eq(&first, &second));
        drop(first);
        let start = Instant::now();
        let member = timeline.join(|| start);
        assert_eq!(member.epoch, start);
        drop(second);
        assert_eq!(*timeline.reserve_seed(11), 7);
        let late = timeline.join(|| panic!("clock already started"));
        drop(member);
        assert_eq!(*timeline.reserve_seed(12), 7);
        drop(late);
        assert_eq!(*timeline.reserve_seed(13), 13);
        assert_eq!(*timeline.reserve_seed(15), 15);
    }

    #[test]
    fn existing_epoch_survives_late_join_and_first_exit() {
        let timeline = Timeline::default();
        let start = Instant::now();
        let late = start + Duration::from_secs(3);
        let first = timeline.join(|| start);
        let second = timeline.join(|| late);
        assert_eq!(first.epoch, start);
        assert_eq!(late.duration_since(second.epoch), Duration::from_secs(3));
        drop(first);
        let third = timeline.join(|| late);
        assert_eq!(third.epoch, start);
        drop(second);
        drop(third);
        assert_eq!(timeline.join(|| late).epoch, late);
    }

    #[test]
    fn errors_drop_membership() {
        let timeline = Timeline::default();
        let start = Instant::now();
        let failed = || -> Result<(), ()> {
            let _member = timeline.join(|| start);
            Err(())?;
            Ok(())
        };
        assert!(failed().is_err());
        let retry = start + Duration::from_secs(2);
        assert_eq!(timeline.join(|| retry).epoch, retry);
    }
}
