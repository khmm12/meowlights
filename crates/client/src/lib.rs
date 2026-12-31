//! Paired HTTP(S) client. Only the server knows controller addresses and pins.
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_protocol::{
    ConfigCommand, Credential, DeviceCommand, Endpoint, Management, Play, PlayEffects, Pull, Role,
    Stop, valid_digest, valid_target,
};
use meowlights_studio::{Project, Target, bounded, digest, parent};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashSet, path::Path, time::Duration};
use ureq::tls::{Certificate, RootCerts, TlsConfig};

pub struct Client {
    credential: Credential,
    agent: ureq::Agent,
}
impl Client {
    pub fn open(path: &Path) -> Result<Self> {
        let credential: Credential = serde_json::from_slice(&bounded(path)?)
            .map_err(|_| anyhow::anyhow!("invalid profile"))?;
        credential.endpoint.validate()?;
        ensure!(
            valid_digest(&credential.id) && valid_digest(&credential.token),
            "invalid profile"
        );
        let agent = agent(&credential.endpoint)?;
        Ok(Self { credential, agent })
    }
}

pub fn health(endpoint: &Endpoint) -> Result<Value> {
    endpoint.validate()?;
    let reply = agent(endpoint)?
        .get(format!("{}/healthz", endpoint.url()))
        .call()?;
    ensure!(reply.status().is_success(), "server is not ready");
    Ok(json!({"ok":true}))
}
fn agent(endpoint: &Endpoint) -> Result<ureq::Agent> {
    let mut config = ureq::Agent::config_builder();
    if let Some(pin) = &endpoint.certificate {
        let der = B64.decode(pin)?;
        let roots = RootCerts::new_with_certs(&[Certificate::from_der(&der).to_owned()]);
        let tls = TlsConfig::builder()
            .root_certs(roots)
            .unversioned_rustls_crypto_provider(
                rustls::crypto::aws_lc_rs::default_provider().into(),
            )
            .build();
        config = config.tls_config(tls);
    }
    let agent = config
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into();
    Ok(agent)
}

fn management(
    status: &Value,
    role: Role,
    probe: impl FnOnce() -> Result<u16>,
) -> Result<Management> {
    if let Some(mode) = status.get("management") {
        return Ok(serde_json::from_value(mode.clone())?);
    }
    // Older servers only distinguish YAML. A named rig and a device registry
    // both report targets. Only operators need to disambiguate them.
    Ok(if status["config"].is_object() {
        Management::Config
    } else if role.controls() && status["targets"].is_array() {
        match probe()? {
            // A concurrent device change can reject List after authorization.
            200 | 409 => Management::Devices,
            403 | 404 => Management::Static,
            code => anyhow::bail!("cannot determine server management mode (HTTP {code})"),
        }
    } else {
        Management::Static
    })
}

fn player_path(target: Option<&str>, action: &'static str) -> Result<Cow<'static, str>> {
    match target {
        None => Ok(Cow::Borrowed(action)),
        Some(id) => {
            ensure!(valid_target(id), "invalid target ID");
            Ok(Cow::Owned(format!("targets/{id}/{action}")))
        }
    }
}

impl Client {
    fn send(&self, action: &str, body: &[u8]) -> Result<ureq::http::Response<ureq::Body>> {
        let c = &self.credential;
        let url = format!("{}/v1/{action}", c.endpoint.url());
        self.agent
            .post(url)
            .header("Authorization", format!("Bearer {}.{}", c.id, c.token))
            .header("Content-Type", "application/json")
            .send(body)
            .context("private server request failed")
    }
    fn post(&self, action: &str, body: &[u8]) -> Result<Vec<u8>> {
        let mut reply = self.send(action, body)?;
        let status = reply.status();
        let audition = action.rsplit('/').next() == Some("play_effects");
        ensure!(
            status.is_success(),
            "{}",
            match status.as_u16() {
                401 => "invalid, used, expired or revoked credential",
                403 if action == "devices" =>
                    "device management requires an operator profile and server --manage-devices",
                403 if action == "config" =>
                    "configuration requires an operator profile and server --config; read-only configuration cannot be edited",
                403 => "role does not permit this operation",
                404 if action == "devices" =>
                    "device management unavailable; check server version and --manage-devices",
                404 if action == "config" =>
                    "configuration unavailable; check server version and --config",
                404 if action.starts_with("targets/") => "unknown target; check status",
                404 if matches!(action, "play" | "play_effects" | "stop") =>
                    "no unnamed player; use --target with an ID from status",
                409 if action == "devices" =>
                    "device change rejected; check registered IDs, discovery results, published revision and player status",
                409 if action == "config" =>
                    "configuration change rejected; check current revision, read-only status and server log",
                409 if audition =>
                    "effect audition rejected; check current player status, approved effect names and cue lengths",
                409 => "player busy, stale session or revision not approved; check status",
                400 if action == "config" =>
                    "invalid configuration command or YAML; check arguments and server log",
                400 if audition => "invalid effect audition request",
                413 => "request too large",
                503 => "server busy; check status before retrying",
                _ => "server rejected request; check revision, project or server log",
            }
        );
        Ok(reply
            .body_mut()
            .with_config()
            .limit(8 << 20)
            .read_to_vec()?)
    }
    fn request(&self, action: &str, body: impl serde::Serialize) -> Result<Value> {
        let reply = self.post(action, &serde_json::to_vec(&body)?)?;
        Ok(serde_json::from_slice(&reply)?)
    }
    pub fn status(&self, target: Option<&str>) -> Result<Value> {
        let status = self.request(&player_path(target, "status")?, json!({}))?;
        if let Some(id) = target {
            ensure!(
                status["id"] == id,
                "server returned the wrong target; check status"
            );
        }
        Ok(status)
    }

    /// Fetch all geometries for this session, without selecting a default rig output.
    pub fn setup(&self) -> Result<(Role, Vec<Target>, Management)> {
        let status = self.status(None)?;
        let role: Role = serde_json::from_value(status["role"].clone())?;
        let management = management(&status, role, || {
            let body = serde_json::to_vec(&DeviceCommand::List {})?;
            Ok(self.send("devices", &body)?.status().as_u16())
        })?;
        let Some(items) = status.get("targets") else {
            return Ok((role, vec![self.geometry(None, &status)?], management));
        };
        let items = items.as_array().context("invalid rig status")?;
        // A managed server may be waiting for its first registration. Don't
        // assume an unnamed output or request a geometry that doesn't exist.
        ensure!(items.len() <= 32, "invalid rig status");
        let mut ids = HashSet::new();
        let mut targets = Vec::with_capacity(items.len());
        for item in items {
            let id = item["id"].as_str().context("missing target ID")?;
            ensure!(ids.insert(id), "duplicate target ID");
            // Bridge-only outputs are visible in player_status, not authoring targets.
            if item["target"]["surface"] != "unmapped" {
                targets.push(self.geometry(Some(id), item)?);
            }
        }
        Ok((role, targets, management))
    }

    fn geometry(&self, id: Option<&str>, status: &Value) -> Result<Target> {
        let bytes = self.post(&player_path(id, "geometry")?, b"{}")?;
        let mut target = Target::from_capture(&bytes, status["target"]["simulated"] == true)?;
        ensure!(
            target.info["map_sha256"] == status["target"]["map_sha256"],
            "server changed maps; reconnect"
        );
        target.info["connected"] = json!(true);
        if let Some(id) = id {
            target.info["id"] = json!(id);
        }
        Ok(target)
    }
    pub fn list(&self) -> Result<Value> {
        self.request("list", json!({}))
    }
    /// Ask the paired server to use its own discovery scope and private state.
    pub fn devices(&self, command: DeviceCommand) -> Result<Value> {
        match &command {
            DeviceCommand::Add { id, .. }
            | DeviceCommand::Refresh { id }
            | DeviceCommand::Assign { id, .. } => {
                ensure!(valid_target(id), "invalid device ID");
            }
            DeviceCommand::Discover {} | DeviceCommand::List {} => {}
        }
        if let DeviceCommand::Assign { revision, .. } = &command {
            ensure!(
                valid_digest(revision),
                "expected a published project revision, not a path"
            );
        }
        self.request("devices", command)
    }
    /// Read or update the paired server's YAML configuration as an operator.
    pub fn config(&self, command: ConfigCommand) -> Result<Value> {
        if let ConfigCommand::SetSceneTransition { transition, .. } = &command {
            ensure!(
                transition.feather.is_none_or(f64::is_finite),
                "expected a finite feather"
            );
        }
        self.request("config", command)
    }
    pub fn pull(&self, revision: &str) -> Result<Project> {
        ensure!(valid_digest(revision), "invalid revision");
        let raw = self.post(
            "pull",
            &serde_json::to_vec(&Pull {
                revision: revision.into(),
            })?,
        )?;
        ensure!(digest(&raw) == revision, "revision mismatch");
        Project::parse(&raw)
    }
    pub fn push(&self, p: &Project) -> Result<Value> {
        let raw = p.canonical()?;
        let result: Value = serde_json::from_slice(&self.post("push", &raw)?)?;
        ensure!(
            result["revision"] == digest(&raw),
            "server revision mismatch"
        );
        Ok(result)
    }
    pub fn play(&self, target: Option<&str>, revision: &str, instance: &str) -> Result<Value> {
        self.request(
            &player_path(target, "play")?,
            Play {
                revision: revision.into(),
                instance: instance.into(),
            },
        )
    }
    pub fn play_effects(&self, target: Option<&str>, request: PlayEffects) -> Result<Value> {
        self.request(&player_path(target, "play_effects")?, request)
    }
    pub fn stop(&self, target: Option<&str>, session: &str) -> Result<Value> {
        self.request(
            &player_path(target, "stop")?,
            Stop {
                session: session.into(),
            },
        )
    }
}
pub fn pair(invite: &Path, profile: &Path) -> Result<Value> {
    match profile.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
        Ok(_) => anyhow::bail!("profile already exists"),
    }
    let mut client = Client::open(invite)?;
    // Establish a private, writable destination before consuming the invite.
    // Publication must still reject a competing writer after the exchange.
    let mut file = tempfile::NamedTempFile::new_in(parent(profile))
        .context("cannot prepare profile destination")?;
    let reply = client.request("pair", json!({}))?;
    let save_profile = || -> Result<Role> {
        let role = serde_json::from_value(reply["role"].clone())
            .map_err(|_| anyhow::anyhow!("invalid role"))?;
        client.credential.token = reply["token"]
            .as_str()
            .filter(|s| valid_digest(s))
            .context("invalid credential")?
            .into();
        serde_json::to_writer(&mut file, &client.credential)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(profile)?;
        Ok(role)
    };
    let role = save_profile().with_context(|| format!(
        "pairing succeeded but profile was not saved; revoke grant {} and issue a new invitation",
        client.credential.id
    ))?;
    Ok(json!({"ok":true,"role":role,"id":client.credential.id}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ambiguous_legacy_operator_sessions_probe_the_registry() -> Result<()> {
        let never = || panic!("unexpected registry request");
        let named = json!({"targets":[{"id":"fir"}]});
        assert_eq!(
            management(&named, Role::Operator, || Ok(200))?,
            Management::Devices
        );
        assert_eq!(
            management(&named, Role::Operator, || Ok(403))?,
            Management::Static
        );
        assert!(management(&named, Role::Operator, || Ok(503)).is_err());
        for role in [Role::Reader, Role::Author] {
            assert_eq!(management(&named, role, never)?, Management::Static);
        }
        assert_eq!(
            management(&json!({}), Role::Operator, never)?,
            Management::Static
        );
        assert_eq!(
            management(&json!({"config":{},"targets":[]}), Role::Operator, never)?,
            Management::Config
        );
        assert_eq!(
            management(
                &json!({"management":"static","targets":[]}),
                Role::Operator,
                never
            )?,
            Management::Static
        );
        Ok(())
    }

    #[test]
    fn target_paths_use_exact_canonical_ids() {
        assert_eq!(player_path(None, "play").unwrap(), "play");
        assert_eq!(player_path(None, "play_effects").unwrap(), "play_effects");
        assert_eq!(
            player_path(Some("fir_2-west"), "play_effects").unwrap(),
            "targets/fir_2-west/play_effects"
        );
        assert_eq!(
            player_path(Some("fir_2-west"), "status").unwrap(),
            "targets/fir_2-west/status"
        );
        assert!(player_path(Some(&"a".repeat(32)), "geometry").is_ok());
        assert!(player_path(Some(&"a".repeat(33)), "geometry").is_err());
        for id in [
            "", "Fir", "0fir", "../play", "a/b", "a?b", "a#b", "a%2fb", "a\\b", "a\n", "é",
        ] {
            assert!(player_path(Some(id), "stop").is_err(), "accepted {id:?}");
        }
    }
}
