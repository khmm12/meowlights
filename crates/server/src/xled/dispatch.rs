//! The owner must claim a command before its deadline, even after enqueueing.
use super::Route;
use axum::http::StatusCode as Code;
use meowlights_twinkly::bridge::Command;
use serde_json::Value;
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    sync::oneshot,
    time::{sleep, timeout_at},
};

const BUSY: Code = Code::SERVICE_UNAVAILABLE;

impl Route {
    pub(super) async fn dispatch(self: &Arc<Self>, mut command: Command) -> Result<Value, Code> {
        let output = self.output.read().unwrap().upgrade().ok_or(BUSY)?;
        // HA refreshes immediately after RT selection, during first-frame ACK.
        let deadline = Instant::now()
            + match command {
                Command::Read(_) => Duration::from_secs(5),
                _ => Duration::from_millis(750),
            };
        let (mut started, reply) = loop {
            let now = Instant::now();
            if !self.current.load(Ordering::Acquire) || now >= deadline {
                return Err(BUSY);
            }
            if let Ok(mut player) = output.player.try_lock() {
                let (claim, started) = oneshot::channel();
                let (tx, reply) = oneshot::channel();
                let route = self.clone();
                let begin = move || {
                    route.current.load(Ordering::Acquire)
                        && Instant::now() < deadline
                        && claim.send(()).is_ok()
                };
                match player.submit(command, begin, tx) {
                    None => break (started, reply),
                    Some(pending) => command = pending,
                }
            }
            sleep(Duration::from_millis(10).min(deadline - now)).await;
        };
        if timeout_at(deadline.into(), &mut started).await.is_err() {
            // Close races atomically with send. If the owner won, it may
            // already be writing: wait for its result under the outer timeout.
            started.close();
            started.try_recv().map_err(|_| BUSY)?;
        }
        reply
            .await
            .map_err(|_| BUSY)?
            .map_err(|_| Code::BAD_GATEWAY)
    }
}
