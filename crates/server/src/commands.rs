//! The owner must claim a command before its deadline, even after enqueueing.
use super::Output;
use axum::http::StatusCode as Code;
use meowlights_twinkly::bridge::Command;
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::{
    sync::oneshot,
    time::{sleep, timeout_at},
};

const BUSY: Code = Code::SERVICE_UNAVAILABLE;

pub(super) async fn controller_command(
    resolve: impl Fn() -> Result<Option<std::sync::Arc<Output>>, Code>,
    mut command: Command,
    current: impl Fn() -> bool + Clone + Send + 'static,
) -> Result<Value, Code> {
    // HA refreshes immediately after RT selection, during first-frame ACK.
    let deadline = Instant::now()
        + match command {
            Command::Read(_) => Duration::from_secs(5),
            _ => Duration::from_millis(750),
        };
    // A mode change can drop the old queue between admission and claim.
    // Only an unclaimed read may cross that handoff, once, on the same budget.
    let mut unclaimed_read = match command {
        Command::Read(property) => Some(property),
        _ => None,
    };
    loop {
        let (mut started, reply) = loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(BUSY);
            }
            if let Some(output) = resolve()?
                && let Ok(mut player) = output.player.try_lock()
            {
                if player.draining()
                    && !matches!(&command, Command::Read(_))
                    && !matches!(&command, Command::Mode(mode) if mode == "off")
                {
                    return Err(Code::CONFLICT);
                }
                let (claim, started) = oneshot::channel();
                let (tx, reply) = oneshot::channel();
                let allowed = current.clone();
                let begin =
                    move || allowed() && Instant::now() < deadline && claim.send(()).is_ok();
                match player.submit(command, deadline, begin, tx) {
                    None => break (started, reply),
                    Some(pending) => command = pending,
                }
            }
            sleep(Duration::from_millis(10).min(deadline - now)).await;
        };
        match timeout_at(deadline.into(), &mut started).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                command = Command::Read(unclaimed_read.take().ok_or(BUSY)?);
                sleep(Duration::from_millis(10)).await;
                continue;
            }
            Err(_) => {
                // Close races atomically with send. If the owner won, it may
                // already be writing: wait for its result under the outer timeout.
                started.close();
                started.try_recv().map_err(|_| BUSY)?;
            }
        }
        return reply
            .await
            .map_err(|_| BUSY)?
            .map_err(|_| Code::BAD_GATEWAY);
    }
}
