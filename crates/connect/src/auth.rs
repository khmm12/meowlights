//! One invitation, one scoped grant. Only hashes of bearer tokens live in server state.
use super::{Endpoint, private, valid};
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_studio::{bounded, digest, save};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    net::SocketAddrV4,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Reader,
    Author,
    Operator,
}
impl Role {
    pub fn writes(self) -> bool {
        self != Self::Reader
    }
    pub fn controls(self) -> bool {
        self == Self::Operator
    }
}
impl std::str::FromStr for Role {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "reader" => Ok(Self::Reader),
            "author" => Ok(Self::Author),
            "operator" => Ok(Self::Operator),
            _ => Err("expected reader, author or operator".into()),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credential {
    pub endpoint: Endpoint,
    pub id: String,
    pub token: String,
}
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
pub(crate) fn endpoint(state: &Path) -> Result<Endpoint> {
    let e: Endpoint = serde_json::from_slice(&bounded(&state.join("endpoint.json"))?)?;
    private(e.listen)?;
    Ok(e)
}
pub fn init(state: &Path, listen: SocketAddrV4) -> Result<Value> {
    private(listen)?;
    let identity = rcgen::generate_simple_self_signed(vec![listen.ip().to_string()])?;
    let e = Endpoint {
        listen,
        certificate: B64.encode(identity.cert.der()),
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
    save(
        &state.join("key.der"),
        &identity.signing_key.serialize_der(),
    )?;
    save(&state.join("endpoint.json"), &serde_json::to_vec(&e)?)?;
    #[cfg(unix)]
    fs::File::open(state)?.sync_all()?;
    Ok(json!({"ok":true,"endpoint":format!("https://{listen}")}))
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
        valid(id) && state.join("invites").join(id).is_file(),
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
    ensure!(valid(id) && valid(token), "invalid credential");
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
