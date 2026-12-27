//! One invitation, one scoped grant. Only hashes of bearer tokens live in server state.
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_protocol::{Credential, Endpoint, Role, check_bind, valid_digest};
use meowlights_studio::{bounded, digest, save};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    net::SocketAddrV4,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize)]
struct Grant {
    role: Role,
    expires: u64,
    hash: String,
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
    #[cfg(unix)]
    fs::File::open(state)?.sync_all()?;
    Ok(json!({"ok":true,"endpoint":identity.endpoint.url()}))
}
pub fn invite(state: &Path, role: Role, out: &Path) -> Result<Value> {
    let e = endpoint(state)?;
    let id = random()?;
    let token = random()?;
    let grant = Grant {
        role,
        expires: now()? + 600,
        hash: digest(token.as_bytes()),
    };
    let path = state.join("invites").join(&id);
    save(&path, &serde_json::to_vec(&grant)?)?;
    let invite = Credential {
        endpoint: e,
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
    state.join("grants").join(id).is_file()
        && matches!(state.join("revoked").join(id).try_exists(), Ok(false))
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
    ensure!(!state.join("revoked").join(id).try_exists()?, "revoked");
    let file = state.join(if pair { "invites" } else { "grants" }).join(id);
    let grant: Grant = serde_json::from_slice(&bounded(&file)?)?;
    ensure!(
        grant.hash == digest(token.as_bytes()) && (!pair || now()? < grant.expires),
        "invalid or expired"
    );
    Ok((id.into(), grant))
}
pub(crate) fn redeem(state: &Path, auth: &str) -> Result<Value> {
    let (id, mut grant) = check(state, auth, true)?;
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
