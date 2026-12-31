//! XLED listeners are independent of the private API. A route is bound to
//! exactly one UID, including requests already reading a body during reload.
use meowlights_twinkly::bridge::Command;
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

    async fn dispatch(
        self: &Arc<Self>,
        command: Command,
    ) -> Result<serde_json::Value, axum::http::StatusCode> {
        const BUSY: axum::http::StatusCode = axum::http::StatusCode::SERVICE_UNAVAILABLE;
        // A newly published target can briefly precede its XLED attachment.
        // Resolve unsubmitted reads against this UID only, never replay a
        // claimed command or redirect a write to a replacement output.
        let read = matches!(command, Command::Read(_));
        let initial = self.output.read().unwrap().upgrade();
        let grace = std::time::Instant::now() + Duration::from_millis(1200);
        let resolve = || {
            if !self.current.load(Ordering::Acquire) {
                return Err(BUSY);
            }
            if !read {
                return initial.clone().map(Some).ok_or(BUSY);
            }
            let output = self.output.read().unwrap().upgrade();
            if output.is_none() && std::time::Instant::now() >= grace {
                return Err(BUSY);
            }
            Ok(output)
        };
        let route = self.clone();
        crate::commands::controller_command(resolve, command, move || {
            route.current.load(Ordering::Acquire)
        })
        .await
    }

    fn revoke(&self) {
        self.current.store(false, Ordering::Release);
    }
}

struct Listener {
    socket: Option<TcpListener>,
    slot: Slot,
    handle: Handle<std::net::SocketAddr>,
}

impl Listener {
    fn start(&mut self, addr: Address) {
        let Some(socket) = self.socket.take() else {
            return;
        };
        let app = Router::new()
            .route("/xled/v1/{*path}", any(http::request))
            .with_state(self.slot.clone());
        let shutdown = self.handle.clone();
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
    }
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
            self.0.insert(
                addr,
                Listener {
                    slot,
                    handle: Handle::new(),
                    socket: Some(socket),
                },
            );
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
        &mut self,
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
        // Binding already accepts TCP connections. Serve their first request
        // only after the new route has an authoritative attachment result.
        for (addr, listener) in &mut self.0 {
            listener.start(*addr);
        }
        pending
    }
}

#[tokio::test]
async fn busy_player_preserves_only_an_already_attached_route() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let service = crate::Service::open(crate::tests::settings(dir.path()), Arc::default(), None)?;
    let output = &service.outputs[0];
    let socket = TcpListener::bind("127.0.0.1:0")?;
    socket.set_nonblocking(true)?;
    let addr = Address::new(std::net::Ipv4Addr::LOCALHOST, socket.local_addr()?.port());
    let mut listeners = Listeners::default();
    listeners.install(Plan {
        desired: BTreeMap::from([(addr, "fixture".into())]),
        sockets: BTreeMap::from([(addr, socket)]),
    });
    // The port is reserved but requests cannot see an uninitialized route.
    assert!(listeners.0[&addr].socket.is_some());
    let route = listeners.0[&addr].slot.read().unwrap().clone();
    let mut reconcile = || listeners.reconcile(std::iter::once(("fir", "fixture", output)));
    let _busy = output.player.lock().unwrap();
    assert_eq!(reconcile(), BTreeSet::from(["fir"]));
    assert!(route.output.read().unwrap().upgrade().is_none());
    *route.output.write().unwrap() = Arc::downgrade(output);
    assert!(reconcile().is_empty());
    assert!(route.output.read().unwrap().ptr_eq(&Arc::downgrade(output)));
    assert!(listeners.0[&addr].socket.is_none());
    listeners.reconcile(std::iter::empty());
    assert!(route.output.read().unwrap().upgrade().is_none());
    drop(_busy);
    // During a same-UID rename the old owner can already be retired while
    // attach() has yet to publish its replacement. Only reads may wait.
    let read = route.dispatch(Command::Read(meowlights_twinkly::bridge::Property::Mode));
    tokio::pin!(read);
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut read)
            .await
            .is_err()
    );
    assert!(route.dispatch(Command::Brightness(50)).await.is_err());
    route.revoke();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), read)
            .await?
            .is_err()
    );
    Ok(())
}
