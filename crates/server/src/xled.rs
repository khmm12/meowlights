//! XLED listeners are independent of the private API. A route is bound to
//! exactly one UID, including requests already reading a body during reload.
mod dispatch;
mod http;
use crate::Output;
use anyhow::{Context, Result};
use axum::{Router, routing::any};
use axum_server::Handle;
use meowlights_config::{Root, overlaps};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{SocketAddrV4, TcpListener},
    sync::{
        Arc, Mutex, RwLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;

type Address = SocketAddrV4;
type Slot = Arc<RwLock<Arc<Route>>>;

struct Route {
    uid: String,
    current: AtomicBool,
    sessions: Mutex<http::Sessions>,
    limit: Semaphore,
    output: RwLock<Weak<Output>>,
}

impl Route {
    fn new(uid: String) -> Arc<Self> {
        Arc::new(Self {
            uid,
            current: AtomicBool::new(true),
            sessions: Mutex::default(),
            limit: Semaphore::new(16),
            output: RwLock::default(),
        })
    }
    fn attach(&self, output: &Arc<Output>) -> bool {
        let next = Arc::downgrade(output);
        let mut attached = self.output.write().unwrap();
        let ready = match output.player.try_lock() {
            Ok(mut player) => player.enable_bridge(&output.deck).is_ok(),
            // A busy player can retain a confirmed route, never gain a new one.
            Err(_) => attached.ptr_eq(&next),
        };
        *attached = if ready { next } else { Weak::new() };
        ready
    }

    fn revoke(&self) {
        self.current.store(false, Ordering::Release);
    }
}

struct Listener {
    slot: Slot,
    handle: Handle<std::net::SocketAddr>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.slot.read().unwrap().revoke();
        self.handle.graceful_shutdown(Some(Duration::from_secs(2)));
    }
}

#[derive(Default)]
pub(crate) struct Listeners(BTreeMap<Address, Listener>);

pub(crate) struct Plan {
    desired: BTreeMap<Address, String>,
    sockets: BTreeMap<Address, TcpListener>,
}

impl Listeners {
    pub fn prepare(&self, root: &Root, restart: &AtomicBool) -> Result<Plan> {
        let mut desired = BTreeMap::new();
        let mut sockets = BTreeMap::new();
        for binding in root.devices.values() {
            let Some(xled) = &binding.xled else { continue };
            let addr = xled.listen;
            desired.insert(addr, binding.uid.clone());
            if !self.0.contains_key(&addr) {
                if self.0.keys().any(|old| overlaps(*old, addr)) {
                    restart.store(true, Ordering::Release);
                    anyhow::bail!("overlapping XLED bind requires restart");
                }
                let socket =
                    TcpListener::bind(addr).with_context(|| format!("bind XLED {addr}"))?;
                socket.set_nonblocking(true)?;
                sockets.insert(addr, socket);
            }
        }
        Ok(Plan { desired, sockets })
    }

    pub fn install(&mut self, plan: Plan) {
        for (addr, socket) in plan.sockets {
            let slot = Arc::new(RwLock::new(Route::new(plan.desired[&addr].clone())));
            let app = Router::new()
                .route("/xled/v1/{*path}", any(http::request))
                .with_state(slot.clone());
            let handle = Handle::new();
            let shutdown = handle.clone();
            tokio::spawn(async move {
                let result = async {
                    let mut server = axum_server::from_tcp(socket)?.handle(shutdown);
                    server
                        .http_builder()
                        .http1()
                        .timer(hyper_util::rt::TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5));
                    server.serve(app.into_make_service()).await
                }
                .await;
                if let Err(e) = result {
                    eprintln!("XLED {addr}: {e}");
                }
            });
            self.0.insert(addr, Listener { slot, handle });
        }
        self.0.retain(|addr, listener| {
            let Some(uid) = plan.desired.get(addr) else {
                return false;
            };
            let mut slot = listener.slot.write().unwrap();
            if slot.uid != *uid {
                slot.revoke();
                *slot = Route::new(uid.clone());
            }
            true
        });
    }

    pub fn reconcile<'a>(
        &self,
        outputs: impl Iterator<Item = (&'a str, &'a str, &'a Arc<Output>)>,
    ) -> BTreeSet<&'a str> {
        let mut routes: Vec<_> = self
            .0
            .values()
            .map(|listener| listener.slot.read().unwrap())
            .collect();
        let mut pending = BTreeSet::new();
        for (id, uid, output) in outputs {
            if let Some(index) = routes.iter().position(|r| r.uid == uid) {
                let route = routes.swap_remove(index);
                if !route.attach(output) {
                    pending.insert(id);
                }
            } else if let Ok(mut player) = output.player.try_lock() {
                player.disable_bridge();
            }
        }
        for route in routes {
            *route.output.write().unwrap() = Weak::new();
        }
        pending
    }
}

#[test]
fn busy_player_preserves_only_an_already_attached_route() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let service = crate::Service::open(crate::tests::settings(dir.path()), Arc::default())?;
    let output = &service.outputs[0];
    let route = Route::new("fixture".into());
    let listeners = Listeners(BTreeMap::from([(
        "127.0.0.1:7501".parse()?,
        Listener {
            slot: Arc::new(RwLock::new(route.clone())),
            handle: Handle::new(),
        },
    )]));
    let reconcile = || listeners.reconcile(std::iter::once(("fir", "fixture", output)));
    let _busy = output.player.lock().unwrap();
    assert_eq!(reconcile(), BTreeSet::from(["fir"]));
    assert!(route.output.read().unwrap().upgrade().is_none());
    *route.output.write().unwrap() = Arc::downgrade(output);
    assert!(reconcile().is_empty());
    assert!(route.output.read().unwrap().ptr_eq(&Arc::downgrade(output)));
    listeners.reconcile(std::iter::empty());
    assert!(route.output.read().unwrap().upgrade().is_none());
    Ok(())
}
