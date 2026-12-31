//! Operations serviced by the existing HTTP owner between mode checks.
use crate::{Connection, control::Control};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::Mutex,
    thread::{self, Thread},
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub enum Property {
    Details,
    Firmware,
    Mode,
    Brightness,
    Color,
    Movies,
    Movie,
}

pub enum Command {
    Read(Property),
    Mode(String),
    Brightness(u8),
    Color {
        red: u8,
        green: u8,
        blue: u8,
        white: u8,
    },
    Movie(u32),
}

impl Control<'_> {
    pub(super) fn execute(&mut self, command: Command) -> Result<Value> {
        use Property::*;
        if matches!(command, Command::Read(Details)) {
            return self.gestalt();
        }
        self.ensure_login()?;
        let (path, body) = match command {
            Command::Read(property) => {
                return self.get(match property {
                    Details => unreachable!(),
                    Firmware => "fw/version",
                    Mode => "led/mode",
                    Brightness => "led/out/brightness",
                    Color => "led/color",
                    Movies => "movies",
                    Movie => "movies/current",
                });
            }
            Command::Brightness(value) => {
                ensure!((1..=100).contains(&value), "invalid brightness");
                ("led/out/brightness", json!({"value":value,"type":"A"}))
            }
            Command::Mode(mode) => ("led/mode", json!({"mode":mode})),
            Command::Movie(id) => ("movies/current", json!({"id":id})),
            Command::Color {
                red,
                green,
                blue,
                white,
            } => (
                "led/color",
                json!({"red":red,"green":green,"blue":blue,"white":white}),
            ),
        };
        // Never replay a write. Invalidate the header for the next operation.
        self.bridge_write(path, &body)
    }
}

struct Job {
    deadline: Instant,
    run: Box<dyn FnOnce(&mut Control<'_>) -> bool + Send>,
}

#[derive(Default)]
struct Queue {
    owner: Option<Thread>,
    pending: VecDeque<Job>,
}

#[derive(Default)]
pub struct Bridge(Mutex<Queue>);

impl Bridge {
    /// Return an unsubmitted command during an owner handoff. Once admitted,
    /// the request either runs exactly once or loses its reply on cancellation.
    pub fn submit<T: Send + 'static>(
        &self,
        command: Command,
        deadline: Instant,
        context: T,
        begin: impl FnOnce(&T) -> bool + Send + 'static,
        reply: impl FnOnce(T, Result<Value>) + Send + 'static,
    ) -> Option<Command> {
        let mut queue = self.0.lock().unwrap();
        if queue.owner.is_none() {
            return Some(command);
        }
        // The owner can be inside device I/O long after HTTP callers time
        // out. Reclaim their slots without claiming or executing any job.
        const CAPACITY: usize = 16;
        if queue.pending.len() == CAPACITY {
            let now = Instant::now();
            queue.pending.retain(|job| job.deadline > now);
        }
        if queue.pending.len() < CAPACITY {
            queue.pending.push_back(Job {
                deadline,
                run: Box::new(move |control| {
                    if !begin(&context) {
                        return false;
                    }
                    let changed = matches!(command, Command::Mode(_));
                    reply(context, control.execute(command));
                    changed
                }),
            });
            queue.owner.as_ref().unwrap().unpark();
        }
        None
    }

    pub(super) fn wait(&self, control: &mut Control<'_>, duration: Duration) {
        let deadline = Instant::now() + duration;
        let mut queue = self.0.lock().unwrap();
        queue.owner = Some(thread::current());
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let job = queue.pending.pop_front();
            drop(queue);
            let parked = job.is_none();
            let stop = match job {
                Some(job) => Instant::now() < job.deadline && (job.run)(control),
                None => {
                    thread::park_timeout(left);
                    false
                }
            };
            queue = self.0.lock().unwrap();
            if stop || parked && queue.pending.is_empty() {
                break;
            }
        }
        queue.owner = None;
    }

    /// Keep pending jobs across normal polls but never across ownership changes.
    pub fn serving(&self) -> impl Drop + '_ {
        struct Guard<'a>(&'a Bridge);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                let mut queue = self.0.0.lock().unwrap();
                queue.owner = None;
                queue.pending.clear();
            }
        }
        Guard(self)
    }
}

impl Connection<'_> {
    pub fn execute(&mut self, command: Command) -> Result<Value> {
        self.0.execute(command)
    }

    pub fn wait(&mut self, duration: Duration) {
        if let Some(bridge) = self.0.bridge.clone() {
            bridge.wait(&mut self.0, duration);
        } else {
            thread::park_timeout(duration);
        }
    }
}

#[test]
fn full_queue_reclaims_only_expired_jobs_without_claiming_them() {
    use std::sync::mpsc;
    let bridge = Bridge::default();
    bridge.0.lock().unwrap().owner = Some(thread::current());
    let future = Instant::now() + Duration::from_secs(60);
    let submit = |deadline| {
        let (tx, rx) = mpsc::channel::<()>();
        assert!(
            bridge
                .submit(
                    Command::Read(Property::Mode),
                    deadline,
                    tx,
                    |_| panic!("capacity check must not start a command"),
                    |_, _| unreachable!()
                )
                .is_none()
        );
        rx
    };
    let expired = submit(Instant::now());
    let live: Vec<_> = (0..16).map(|_| submit(future)).collect();
    use mpsc::TryRecvError::{Disconnected, Empty};
    assert_eq!(expired.try_recv(), Err(Disconnected));
    assert_eq!(submit(future).try_recv(), Err(Disconnected));
    assert!(live.iter().all(|rx| rx.try_recv() == Err(Empty)));
}
