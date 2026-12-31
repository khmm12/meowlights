//! One invitation, one scoped grant. Only hashes of bearer tokens live in server state.
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_protocol::{Credential, Endpoint, Role, check_bind, valid_digest};
use meowlights_studio::{bounded, digest, save};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Write},
    net::SocketAddrV4,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    role: Role,
    expires: u64,
    hash: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    uids: Vec<String>,
}
impl Grant {
    fn read(path: &Path) -> Result<Self> {
        let grant: Self = serde_json::from_slice(&bounded(path)?)?;
        ensure!(valid_digest(&grant.hash), "invalid grant hash");
        match grant.role {
            Role::Lights => ensure!(valid_scope(&grant.uids), "invalid lights scope"),
            _ => ensure!(grant.uids.is_empty(), "unexpected grant scope"),
        }
        Ok(grant)
    }
}
fn valid_scope(uids: &[String]) -> bool {
    !uids.is_empty()
        && uids.iter().all(|uid| {
            (1..=128).contains(&uid.len())
                && uid.bytes().all(|b| b.is_ascii_graphic())
                && uid != "00000000-0000-0000-0000-000000000000"
        })
}
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
pub(crate) fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
    Ok(digest(&bytes))
}

// Only the server needs the bind override. Never send it in an invitation.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind: Option<SocketAddrV4>,
    #[serde(flatten)]
    pub endpoint: Endpoint,
}

pub(crate) fn identity(state: &Path) -> Result<Identity> {
    let id: Identity = serde_json::from_slice(&bounded(&state.join("endpoint.json"))?)?;
    id.endpoint.validate()?;
    if let Some(bind) = id.bind {
        check_bind(bind)?;
    }
    ensure!(
        state.join("key.der").try_exists()? == id.endpoint.certificate.is_some(),
        "incomplete TLS identity"
    );
    Ok(id)
}

pub fn endpoint(state: &Path) -> Result<Endpoint> {
    Ok(identity(state)?.endpoint)
}

/// Persistent identity independent of the endpoint, certificate and process instance.
pub(crate) fn server_id(state: &Path) -> Result<String> {
    let path = state.join("server-id");
    if !path.try_exists()? {
        // Upgrade pre-existing state on demand, without replacing an ID
        // published by another process or exposing a partially written ID.
        identity(state)?;
        let mut file = tempfile::NamedTempFile::new_in(state)?;
        file.write_all(random()?.as_bytes())?;
        file.as_file().sync_all()?;
        match file.persist_noclobber(&path) {
            Ok(_) => (),
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
    }
    let id = String::from_utf8(bounded(&path)?)?;
    ensure!(valid_digest(&id), "invalid server identity");
    // A concurrent reader may open the ID before its publisher syncs the entry.
    #[cfg(unix)]
    fs::File::open(state)?.sync_all()?;
    Ok(id)
}

pub fn init(
    state: &Path,
    listen: SocketAddrV4,
    endpoint: Option<SocketAddrV4>,
    tls: bool,
) -> Result<Value> {
    check_bind(listen)?;
    let address = endpoint.unwrap_or_else(|| {
        if listen.ip().is_unspecified() {
            SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, listen.port())
        } else {
            listen
        }
    });
    let keys = tls
        .then(|| rcgen::generate_simple_self_signed(vec![address.ip().to_string()]))
        .transpose()?;
    let endpoint = Endpoint {
        address,
        certificate: keys.as_ref().map(|keys| B64.encode(keys.cert.der())),
    };
    endpoint.validate()?;
    let identity = Identity {
        bind: (listen != address).then_some(listen),
        endpoint,
    };
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(state)
        .context("choose a fresh private state directory")?;
    for sub in ["invites", "grants", "revoked", "library"] {
        fs::create_dir(state.join(sub))?;
    }
    if let Some(keys) = keys {
        save(&state.join("key.der"), &keys.signing_key.serialize_der())?;
    }
    save(
        &state.join("endpoint.json"),
        &serde_json::to_vec(&identity)?,
    )?;
    server_id(state)?;
    Ok(json!({"ok":true,"endpoint":identity.endpoint.url()}))
}

pub fn invite(state: &Path, role: Role, out: &Path) -> Result<Value> {
    ensure!(
        role != Role::Lights,
        "lights invitations require explicit UIDs"
    );
    issue(state, endpoint(state)?, role, Vec::new(), out)
}

fn require_tls(endpoint: &Endpoint) -> Result<()> {
    ensure!(endpoint.certificate.is_some(), "lights grants require TLS");
    Ok(())
}

/// Issue a TLS-only invitation for the exact controller UIDs, not target aliases.
pub fn invite_lights(state: &Path, mut uids: Vec<String>, out: &Path) -> Result<Value> {
    ensure!(
        valid_scope(&uids),
        "expected at least one valid controller UID"
    );
    let endpoint = endpoint(state)?;
    require_tls(&endpoint)?;
    uids.sort_unstable();
    uids.dedup();
    issue(state, endpoint, Role::Lights, uids, out)
}

fn issue(
    state: &Path,
    endpoint: Endpoint,
    role: Role,
    uids: Vec<String>,
    out: &Path,
) -> Result<Value> {
    let id = random()?;
    let token = random()?;
    let grant = Grant {
        role,
        expires: now()? + 600,
        hash: digest(token.as_bytes()),
        uids,
    };
    let path = state.join("invites").join(&id);
    save(&path, &serde_json::to_vec(&grant)?)?;
    let invite = Credential {
        endpoint,
        id,
        token,
    };
    save(out, &serde_json::to_vec(&invite)?)?;
    Ok(json!({"ok":true,"id":invite.id,"role":role,"expires":grant.expires}))
}
fn sync_record(path: &Path) -> Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.sync_all()?;
    #[cfg(unix)]
    fs::File::open(path.parent().context("missing state directory")?)?.sync_all()?;
    Ok(())
}

pub(crate) fn active(state: &Path, id: &str) -> bool {
    state.join("grants").join(id).is_file() && not_revoked(state, id).is_ok()
}

fn not_revoked(state: &Path, id: &str) -> Result<()> {
    let dir = state.join("revoked");
    ensure!(fs::metadata(&dir)?.is_dir(), "missing revocation directory");
    match fs::symlink_metadata(dir.join(id)) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
        Ok(_) => anyhow::bail!("revoked"),
    }
}

/// Re-check an already authenticated grant immediately before using a controller UID.
pub(crate) fn light_access(state: &Path, grant_id: &str, uid: &str) -> bool {
    if !valid_digest(grant_id) {
        return false;
    }
    Grant::read(&state.join("grants").join(grant_id)).is_ok_and(|grant| {
        grant.role == Role::Lights
            && grant.expires == 0
            && grant.uids.iter().any(|allowed| allowed == uid)
            && endpoint(state)
                .and_then(|endpoint| require_tls(&endpoint))
                .is_ok()
            && not_revoked(state, grant_id).is_ok()
    })
}
pub fn revoke(state: &Path, id: &str) -> Result<Value> {
    ensure!(
        valid_digest(id) && state.join("invites").join(id).is_file(),
        "unknown grant"
    );
    let path = state.join("revoked").join(id);
    if !path.try_exists()? {
        save(&path, b"revoked")?;
    }
    sync_record(&path)?;
    Ok(json!({"ok":true,"revoked":id}))
}
fn check(state: &Path, auth: &str, pair: bool) -> Result<(String, Grant)> {
    let (id, token) = auth
        .strip_prefix("Bearer ")
        .and_then(|s| s.split_once('.'))
        .context("missing credential")?;
    ensure!(
        valid_digest(id) && valid_digest(token),
        "invalid credential"
    );
    not_revoked(state, id)?;
    let file = state.join(if pair { "invites" } else { "grants" }).join(id);
    let grant = Grant::read(&file)?;
    if grant.role == Role::Lights {
        require_tls(&endpoint(state)?)?;
    }
    ensure!(
        grant.hash == digest(token.as_bytes())
            && if pair {
                now()? < grant.expires
            } else {
                grant.expires == 0
            },
        "invalid or expired"
    );
    Ok((id.into(), grant))
}
pub(crate) fn redeem(state: &Path, auth: &str, tls_listener: bool) -> Result<Value> {
    let (id, mut grant) = check(state, auth, true)?;
    ensure!(
        tls_listener || grant.role != Role::Lights,
        "lights grants require TLS"
    );
    let token = random()?;
    grant.hash = digest(token.as_bytes());
    grant.expires = 0;
    // persist_noclobber is the atomic claim; revocation never deletes a grant.
    let path = state.join("grants").join(&id);
    save(&path, &serde_json::to_vec(&grant)?)?;
    sync_record(&path)?;
    ensure!(active(state, &id), "revoked");
    Ok(json!({"ok":true,"role":grant.role,"token":token}))
}
pub(crate) fn authorize(state: &Path, auth: &str) -> Result<(String, Role)> {
    let (id, grant) = check(state, auth, false)?;
    Ok((id, grant.role))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(tls: bool) -> Result<(tempfile::TempDir, std::path::PathBuf)> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("state");
        init(&state, "127.0.0.1:7491".parse()?, None, tls)?;
        Ok((root, state))
    }

    fn bearer(id: &str, token: &str) -> String {
        format!("Bearer {id}.{token}")
    }

    #[test]
    fn scoped_invitation_requires_tls_and_uids() -> Result<()> {
        for tls in [false, true] {
            let (root, state) = setup(tls)?;
            let out = root.path().join("invite.json");
            assert!(invite(&state, Role::Lights, &out).is_err());
            assert!(invite_lights(&state, vec![], &out).is_err());
            assert!(invite_lights(&state, vec![" ".into()], &out).is_err());
            assert!(invite_lights(&state, vec!["UID\n".into()], &out).is_err());
            if !tls {
                assert!(invite_lights(&state, vec!["UID".into()], &out).is_err());
            }
            assert!(!out.exists());
            assert_eq!(fs::read_dir(state.join("invites"))?.count(), 0);
        }
        Ok(())
    }

    #[test]
    fn scoped_grant_matches_exact_uids_and_fails_closed() -> Result<()> {
        let (root, state) = setup(true)?;
        let out = root.path().join("invite.json");
        invite_lights(&state, vec!["UID-a".into(), "UID-b".into()], &out)?;
        let wire: Value = serde_json::from_slice(&fs::read(&out)?)?;
        assert_eq!(wire.as_object().unwrap().len(), 3);
        let credential: Credential = serde_json::from_value(wire)?;
        assert!(credential.endpoint.certificate.is_some());
        assert!(valid_digest(&credential.id) && valid_digest(&credential.token));
        let id = credential.id;
        assert!(!light_access(&state, &id, "UID-a"));
        let invitation = bearer(&id, &credential.token);
        let paired = redeem(&state, &invitation, true)?;
        assert_eq!(paired["role"], "lights");
        let token = paired["token"].as_str().unwrap();
        assert!(valid_digest(token));
        let paired = bearer(&id, token);
        assert_eq!(authorize(&state, &paired)?, (id.clone(), Role::Lights));
        assert!(redeem(&state, &invitation, true).is_err());
        assert!(authorize(&state, &invitation).is_err());
        for uid in ["UID-a", "UID-b"] {
            assert!(light_access(&state, &id, uid));
        }
        for uid in ["uid-a", "UID-A", "UID", "UID-c", "UID-a ", "fir", "*"] {
            assert!(!light_access(&state, &id, uid));
        }
        assert!(!light_access(&state, "../grants", "UID-a"));

        let grant = state.join("grants").join(&id);
        let saved = fs::read(&grant)?;
        fs::write(&grant, b"not JSON")?;
        assert!(!light_access(&state, &id, "UID-a"));
        let mut no_scope: Value = serde_json::from_slice(&saved)?;
        no_scope.as_object_mut().unwrap().remove("uids");
        fs::write(&grant, serde_json::to_vec(&no_scope)?)?;
        assert!(authorize(&state, &paired).is_err());
        assert!(!light_access(&state, &id, "UID-a"));
        let mut elevated: Value = serde_json::from_slice(&saved)?;
        elevated["role"] = json!("operator");
        fs::write(&grant, serde_json::to_vec(&elevated)?)?;
        assert!(authorize(&state, &paired).is_err());
        fs::write(&grant, saved)?;
        assert!(light_access(&state, &id, "UID-a"));

        let revoked = state.join("revoked");
        fs::remove_dir(&revoked)?;
        assert!(!light_access(&state, &id, "UID-a"));
        fs::create_dir(&revoked)?;
        revoke(&state, &id)?;
        assert!(authorize(&state, &paired).is_err());
        assert!(!light_access(&state, &id, "UID-a"));
        Ok(())
    }

    #[test]
    fn scoped_credentials_fail_after_tls_is_removed() -> Result<()> {
        let (root, state) = setup(true)?;
        let issue = |name| -> Result<Credential> {
            let out = root.path().join(name);
            invite_lights(&state, vec!["UID-a".into()], &out)?;
            Ok(serde_json::from_slice(&fs::read(out)?)?)
        };
        let pending = issue("pending.json")?;
        let paired = issue("paired.json")?;
        let redeemed = redeem(&state, &bearer(&paired.id, &paired.token), true)?;
        let auth = bearer(&paired.id, redeemed["token"].as_str().unwrap());
        assert!(light_access(&state, &paired.id, "UID-a"));
        let mut current = identity(&state)?;
        current.endpoint.certificate = None;
        fs::write(state.join("endpoint.json"), serde_json::to_vec(&current)?)?;
        fs::remove_file(state.join("key.der"))?;
        assert!(redeem(&state, &bearer(&pending.id, &pending.token), true).is_err());
        assert!(!state.join("grants").join(pending.id).exists());
        assert!(authorize(&state, &auth).is_err());
        assert!(!light_access(&state, &paired.id, "UID-a"));
        Ok(())
    }

    #[test]
    fn legacy_grants_do_not_get_light_access() -> Result<()> {
        let (root, state) = setup(false)?;
        let out = root.path().join("invite.json");
        invite(&state, Role::Operator, &out)?;
        let grant: Credential = serde_json::from_slice(&fs::read(&out)?)?;
        let paired = redeem(&state, &bearer(&grant.id, &grant.token), false)?;
        let token = paired["token"].as_str().unwrap();
        assert_eq!(
            authorize(&state, &bearer(&grant.id, token))?.1,
            Role::Operator
        );
        assert!(!light_access(&state, &grant.id, "UID"));
        Ok(())
    }

    #[test]
    fn server_id_is_stable_across_migration_and_endpoint_changes() -> Result<()> {
        let (_other_root, other) = setup(false)?;
        let (_root, state) = setup(false)?;
        let path = state.join("server-id");
        fs::remove_file(&path)?; // Simulate state created by an older version.
        let barrier = std::sync::Barrier::new(4);
        let id = std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        server_id(&state)
                    })
                })
                .collect();
            let ids: Vec<_> = jobs
                .into_iter()
                .map(|job| job.join().unwrap())
                .collect::<Result<_>>()?;
            assert!(ids.iter().all(|other| other == &ids[0]));
            Ok::<_, anyhow::Error>(ids[0].clone())
        })?;
        assert!(valid_digest(&id));
        assert_ne!(id, server_id(&other)?);
        let mut identity = identity(&state)?;
        identity.endpoint.address = "127.0.0.1:7492".parse()?;
        fs::write(state.join("endpoint.json"), serde_json::to_vec(&identity)?)?;
        assert_eq!(id, server_id(&state)?);
        fs::write(&path, "corrupt")?;
        assert!(server_id(&state).is_err());
        assert_eq!(fs::read_to_string(path)?, "corrupt");
        Ok(())
    }
}
