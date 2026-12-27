//! Synchronized tracks are replaced together, never piecemeal. Membership
//! changes require a restart; independent devices retain their own lifecycle.
use super::{Entries, Managed, Player, Service};
use meowlights_twinkly::Controller;
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
};

impl Managed {
    pub(super) fn apply_group(
        &self,
        svc: &Service,
        group: &str,
        current: &Entries,
        next: &Entries,
    ) {
        let members: Vec<_> = next
            .iter()
            .filter(|(_, e)| e.output.sync.as_deref() == Some(group))
            .collect();
        // An incomplete enrollment must not leave the old group authorized.
        if members.is_empty() {
            let removed: Vec<_> = current
                .iter()
                .filter(|(_, e)| e.output.sync.as_deref() == Some(group))
                .collect();
            for (_, entry) in &removed {
                entry.output.player.lock().unwrap().drain(true);
            }
            let Ok(mut players) = removed
                .iter()
                .map(|(_, e)| e.output.player.try_lock())
                .collect::<Result<Vec<_>, _>>()
            else {
                return;
            };
            if Player::seal_group(&mut players) {
                for p in &mut players {
                    if !matches!(p.retire_if_idle(&mut None), Ok(true)) {
                        return;
                    }
                }
                let mut running = self.running.write().unwrap();
                for (id, _) in removed {
                    running.remove(id);
                }
            }
            return;
        }
        if members.iter().all(|(id, e)| {
            current
                .get(*id)
                .is_some_and(|o| Arc::ptr_eq(&o.output, &e.output))
        }) {
            // A missing enrollment may have been restored before the last
            // active member stopped. Only resume if every approval still matches.
            for (_, entry) in members {
                entry.output.player.lock().unwrap().drain(false);
            }
            return;
        }
        let mut leases = BTreeMap::new();
        for &(id, e) in &members {
            if current
                .iter()
                .any(|(k, other)| k != id && e.config.conflicts(&other.config))
            {
                return;
            }
            if e.output.deck.follow.is_some()
                && !current.get(id).is_some_and(|old| {
                    old.output.deck.follow.is_some() && old.config.same_controller(&e.config)
                })
            {
                let deck = &e.output.deck;
                let Ok(owner) = Controller::acquire(
                    deck.device.as_deref().expect("pinned"),
                    &deck.library.target.map,
                ) else {
                    return;
                };
                leases.insert(id, owner.into());
            }
        }
        let old: Vec<_> = members
            .iter()
            .filter_map(|(id, _)| current.get(*id).map(|o| (*id, o)))
            .collect();
        let Ok(mut players) = old
            .iter()
            .map(|(_, e)| e.output.player.try_lock())
            .collect::<Result<Vec<_>, _>>()
        else {
            return;
        };
        if svc.shutdown.load(Ordering::Acquire) || !Player::seal_group(&mut players) {
            return;
        }
        for ((id, _), p) in old.iter().zip(players.iter_mut()) {
            let mut held = None;
            if !matches!(p.retire_if_idle(&mut held), Ok(true)) {
                return;
            }
            if let Some(held) = held {
                leases.entry(*id).or_insert(held);
            }
        }
        let mut running = self.running.write().unwrap();
        if svc.shutdown.load(Ordering::Acquire) {
            return;
        }
        for &(id, _) in &members {
            running.remove(id);
        }
        for &(id, e) in &members {
            if e.output.deck.follow.is_some()
                && let Err(error) = e.start_follower(None, leases.remove(id))
            {
                eprintln!("could not start sync group {group}: {error:#}");
                for &(_, peer) in &members {
                    let mut player = peer.output.player.lock().unwrap();
                    if player.close().is_ok() {
                        *player = Player::default();
                    }
                }
                return;
            }
        }
        for (id, e) in members {
            running.insert(id.clone(), e.clone());
        }
    }
}
