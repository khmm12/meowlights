use super::*;
use serde_json::json;
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const LOOPBACK: Ipv4Addr = Ipv4Addr::LOCALHOST;
const UID: &str = "fixture";
const REPLY: &[u8] = b"\x01\x00\x00\x7fOKTwinkly_A1234B\x00";

#[test]
fn validates_native_discovery_reply() {
    assert_eq!(udp::decode_reply(REPLY, LOOPBACK), Some("Twinkly_A1234B"));
    assert_eq!(udp::decode_reply(REPLY, Ipv4Addr::new(127, 0, 0, 2)), None);
    for packet in [
        &REPLY[..REPLY.len() - 1],
        b"\x01\x00\x00\x7fKOTwinkly_A1234B\x00",
        b"\x01\x00\x00\x7fOK\x00",
        b"\x01\x00\x00\x7fOKTwinkly_A1234G\x00",
        b"\x01\x00\x00\x7fOKTwinkly_A1234B\x00\x00",
    ] {
        assert_eq!(udp::decode_reply(packet, LOOPBACK), None);
    }
}

#[test]
fn selection_distinguishes_name_collisions_from_uid_collisions() {
    let candidate = |uid: &str, name: &str| Candidate {
        uid: uid.into(),
        name: name.into(),
        ip: LOOPBACK,
        count: 2,
        code: "TEST".into(),
    };
    let a = candidate("a-uid", "lights");
    let b = candidate("b-uid", "lights");
    let c = candidate("c-uid", "a-uid");
    let items = [a.clone(), b.clone(), c.clone()];
    assert_eq!(select(&items, "a-uid").unwrap().uid, "a-uid");
    assert_eq!(
        select(std::slice::from_ref(&a), "lights").unwrap().uid,
        "a-uid"
    );
    for selector in ["Lights", "lights", " lights ", "missing"] {
        assert!(select(&items, selector).is_err());
    }
    let duplicate = Candidate {
        ip: Ipv4Addr::new(127, 0, 0, 2),
        ..a.clone()
    };
    assert!(select(&[a.clone(), duplicate.clone()], "a-uid").is_err());
    let items = [
        a,
        b,
        Candidate {
            name: "unique".into(),
            ..duplicate
        },
        c,
    ];
    assert!(select(&items, "a-uid").is_err());
    assert!(select(&items, "unique").is_err());
    assert_eq!(select(&items, "c-uid").unwrap().uid, "c-uid");
}

#[test]
fn invalid_options_fail_before_io() {
    for options in [
        Options {
            address: Some(LOOPBACK),
            ..Options::default()
        },
        Options {
            address: Some(Ipv4Addr::new(8, 8, 8, 8)),
            ..Options::default()
        },
        Options {
            interface: Some(Ipv4Addr::new(10, 0, 0, 2)),
            fixture: Some((3000, 3001, 3002)),
            address: None,
        },
        Options {
            address: Some(Ipv4Addr::new(10, 0, 0, 2)),
            fixture: Some((3000, 3001, 3002)),
            interface: None,
        },
        Options {
            fixture: Some((3000, 80, 3002)),
            ..Options::default()
        },
    ] {
        assert!(discover(&options).is_err());
    }
    let options = Options {
        fixture: Some((3000, 3001, 3002)),
        ..Options::default()
    };
    let candidate = Candidate {
        uid: UID.into(),
        name: UID.into(),
        ip: Ipv4Addr::new(10, 0, 0, 2),
        count: 2,
        code: "TEST".into(),
    };
    assert!(
        capture(&candidate, &options)
            .unwrap_err()
            .to_string()
            .contains("outside")
    );
}

#[test]
fn loopback_discovery_deduplicates_before_read_only_http() {
    let server = Fixture::start(Case::Stable);
    let udp = UdpSocket::bind((LOOPBACK, 0)).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let options = Options {
        fixture: Some((udp.local_addr().unwrap().port(), server.port, 6000)),
        ..Options::default()
    };
    let reply = thread::spawn(move || {
        let mut buf = [0; 32];
        let (len, dst) = udp.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"\x01discover");
        let spoof = UdpSocket::bind((LOOPBACK, 0)).unwrap();
        spoof
            .send_to(b"\x01\x00\x00\x7fOKTwinkly_B1234A\x00", dst)
            .unwrap();
        udp.send_to(b"\x02\x00\x00\x7fOKTwinkly_B1234A\x00", dst)
            .unwrap();
        for _ in 0..3 {
            udp.send_to(REPLY, dst).unwrap();
        }
    });
    let candidates = discover(&options).unwrap();
    reply.join().unwrap();
    let [item] = &candidates[..] else {
        panic!("expected one candidate")
    };
    assert_eq!(item.uid, UID);
    assert_eq!(item.name, "Twinkly_A1234B");
    assert_eq!(item.ip, LOOPBACK);
    assert_eq!(item.code, "TEST");
    assert_eq!(item.count, 2);
    assert_eq!(server.requests(), ["GET /xled/v1/gestalt"]);
}

#[test]
fn direct_probe_is_gestalt_only_and_does_not_follow_redirects() {
    let server = Fixture::start(Case::Stable);
    let items = discover(&server.options()).unwrap();
    assert_eq!(items[0].name, UID);
    assert_eq!(server.requests(), ["GET /xled/v1/gestalt"]);
    let incompatible = Fixture::start(Case::Rgb);
    assert!(
        discover(&incompatible.options())
            .unwrap_err()
            .to_string()
            .contains("RGBW")
    );
    let unexpected = TcpListener::bind((LOOPBACK, 0)).unwrap();
    unexpected.set_nonblocking(true).unwrap();
    let redirect = Fixture::start(Case::Redirect(unexpected.local_addr().unwrap().port()));
    assert!(discover(&redirect.options()).is_err());
    assert_eq!(redirect.requests(), ["GET /xled/v1/gestalt"]);
    assert_eq!(
        unexpected.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
#[cfg(not(windows))] // Windows Known Folders ignore per-process app data environment overrides.
fn capture_uses_one_leased_session_and_requires_stable_saved_geometry() {
    const CHILD: &str = "MEOWLIGHTS_DISCOVERY_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // Use an isolated home in a subprocess; do not mutate the test runner's
        // environment or create locks in a developer's real user state.
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).unwrap();
        let dir =
            std::env::temp_dir().join(format!("meow-discovery-{:x}", u64::from_ne_bytes(nonce)));
        std::fs::create_dir(&dir).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "discovery::tests::capture_uses_one_leased_session_and_requires_stable_saved_geometry", "--nocapture"])
            .env(CHILD, "1")
            .env("HOME", &dir)
            .env("USERPROFILE", &dir)
            .env("LOCALAPPDATA", &dir)
            .env("XDG_STATE_HOME", &dir)
            .output();
        std::fs::remove_dir_all(&dir).unwrap();
        let out = out.unwrap();
        assert!(
            out.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
        return;
    }
    let server = Fixture::start(Case::Stable);
    let options = server.options();
    let candidates = discover(&options).unwrap();
    let (pin, geometry) = capture(&candidates[0], &options).unwrap();
    let pin = Target::parse(&pin, 2).unwrap();
    assert_eq!(pin.uid, UID);
    assert_eq!(pin.fw, "test");
    assert_eq!(pin.playlist, "list");
    assert_eq!(pin.http_port, Some(server.port));
    assert_eq!(pin.udp_port, Some(6000));
    assert_eq!(Layout::parse(&geometry).unwrap().leds(), 2);
    assert!(
        serde_json::from_slice::<Value>(&geometry)
            .unwrap()
            .get("secret")
            .is_none()
    );
    assert_eq!(
        server.requests(),
        [
            "GET /xled/v1/gestalt",
            "GET /xled/v1/gestalt",
            "POST /xled/v1/login",
            "POST /xled/v1/verify",
            "GET /xled/v1/fw/version",
            "GET /xled/v1/playlist",
            "GET /xled/v1/led/layout/full",
            "GET /xled/v1/led/layout/full",
        ]
    );
    let busy = Fixture::start(Case::Stable);
    let lease = Lease::acquire(&pin).unwrap();
    assert!(
        capture(&candidates[0], &busy.options())
            .unwrap_err()
            .to_string()
            .contains("busy")
    );
    assert_eq!(busy.requests(), ["GET /xled/v1/gestalt"]);
    drop(lease);
    let changed = Fixture::start(Case::Stable);
    let mut candidate = candidates[0].clone();
    candidate.uid = "no-longer-this-device".into();
    assert!(
        capture(&candidate, &changed.options())
            .unwrap_err()
            .to_string()
            .contains("identity")
    );
    assert_eq!(changed.requests(), ["GET /xled/v1/gestalt"]);
    for (case, expected) in [
        (Case::Remap, "layout changed"),
        (Case::Expired, "session expired"),
        (Case::NoPlaylist, "nonempty fallback"),
        (Case::Synthetic, "valid saved"),
        (Case::NoFirmware, "firmware version"),
    ] {
        let fail = Fixture::start(case);
        let options = fail.options();
        let candidate = &discover(&options).unwrap()[0];
        let err = capture(candidate, &options).unwrap_err();
        assert!(err.to_string().contains(expected), "{err:#}");
        let posts: Vec<_> = fail
            .requests()
            .into_iter()
            .filter(|r| r.starts_with("POST"))
            .collect();
        assert_eq!(posts, ["POST /xled/v1/login", "POST /xled/v1/verify"]);
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(windows, allow(dead_code))]
enum Case {
    Stable,
    Rgb,
    Remap,
    Expired,
    NoPlaylist,
    Synthetic,
    NoFirmware,
    Redirect(u16),
}

struct Fixture {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    done: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn start(case: Case) -> Self {
        let server = TcpListener::bind((LOOPBACK, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        server.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let worker = thread::spawn({
            let (requests, done) = (requests.clone(), done.clone());
            move || {
                let mut maps = 0;
                while !done.load(Ordering::Acquire) {
                    match server.accept() {
                        Ok((socket, _)) => respond(socket, case, &requests, &mut maps),
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2))
                        }
                        Err(e) => panic!("fixture accept: {e}"),
                    }
                }
            }
        });
        Self {
            port,
            requests,
            done,
            worker: Some(worker),
        }
    }

    fn options(&self) -> Options {
        Options {
            address: Some(LOOPBACK),
            fixture: Some((5000, self.port, 6000)),
            interface: None,
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn respond(mut socket: TcpStream, case: Case, requests: &Mutex<Vec<String>>, maps: &mut usize) {
    // macOS can inherit nonblocking mode from the fixture listener.
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut request = BufReader::new(&mut socket);
    let mut line = String::new();
    if request.read_line(&mut line).unwrap() == 0 {
        return;
    }
    let (route, _) = line.trim_end().rsplit_once(' ').unwrap();
    let route = route.to_owned();
    requests.lock().unwrap().push(route.clone());
    let mut content_length = 0;
    let mut token = None;
    loop {
        line.clear();
        assert_ne!(request.read_line(&mut line).unwrap(), 0);
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse().unwrap();
        }
        if name.eq_ignore_ascii_case("x-auth-token") {
            token = Some(value.trim().to_owned());
        }
    }
    let mut body = vec![0; content_length];
    request.read_exact(&mut body).unwrap();
    const AUTH: &str = "AAAAAAAAAAE=";
    let response = match route.as_str() {
        "GET /xled/v1/gestalt" => {
            assert!(token.is_none());
            if let Case::Redirect(port) = case {
                write!(socket, "HTTP/1.1 302 Found\r\nConnection: close\r\nContent-Length: 0\r\nLocation: http://127.0.0.1:{port}/xled/v1/gestalt\r\n\r\n").unwrap();
                return;
            }
            let rgb = matches!(case, Case::Rgb);
            json!({"uuid":UID,"product_code":"TEST","number_of_led":2,"bytes_per_led":if rgb {3} else {4},"led_profile":if rgb {"RGB"} else {"RGBW"},"code":1000})
        }
        "POST /xled/v1/login" => {
            assert!(token.is_none());
            assert!(serde_json::from_slice::<Value>(&body).unwrap()["challenge"].is_string());
            json!({"authentication_token":AUTH,"challenge-response":"echo","code":1000})
        }
        "POST /xled/v1/verify" => {
            assert_eq!(token.as_deref(), Some(AUTH));
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["challenge-response"], "echo");
            json!({"code":1000})
        }
        "GET /xled/v1/fw/version" => {
            assert_eq!(token.as_deref(), Some(AUTH));
            if matches!(case, Case::Expired) {
                write!(socket, "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
                return;
            }
            json!({"version": if matches!(case, Case::NoFirmware) {""} else {"test"},"code":1000})
        }
        "GET /xled/v1/playlist" => {
            assert_eq!(token.as_deref(), Some(AUTH));
            let entries = if matches!(case, Case::NoPlaylist) { json!([]) } else { json!([{"unique_id":"movie"}]) };
            json!({"unique_id":"list","entries":entries,"code":1000})
        }
        "GET /xled/v1/led/layout/full" => {
            assert_eq!(token.as_deref(), Some(AUTH));
            *maps += 1;
            let mut coordinates = vec![json!({"x":0,"y":0}), json!({"x":1,"y":1})];
            if matches!(case, Case::Remap) && *maps == 2 {coordinates.reverse();}
            json!({"source":"2d","synthesized":matches!(case, Case::Synthetic),"coordinates":coordinates,"code":1000,"secret":"not geometry"})
        }
        _ => panic!("unexpected method or resource: {route}"),
    }.to_string();
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{response}",
        response.len()
    )
    .unwrap();
}
