use std::{sync::Mutex, time::Instant};

/// Session membership is the only shared state. Members advance independently
/// from the same epoch without locking around sleeps, controller I/O or sends.
#[derive(Default)]
pub(crate) struct Timeline(Mutex<Option<Active>>);

struct Active {
    epoch: Instant,
    members: usize,
}

pub(crate) struct Member<'a> {
    timeline: &'a Timeline,
    pub(crate) epoch: Instant,
}

impl Timeline {
    pub(crate) fn join(&self, now: impl FnOnce() -> Instant) -> Member<'_> {
        let mut state = self.0.lock().unwrap();
        let active = state.get_or_insert_with(|| Active {
            epoch: now(),
            members: 0,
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
        let active = state.as_mut().unwrap();
        active.members -= 1;
        if active.members == 0 {
            *state = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
