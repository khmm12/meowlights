use super::{
    auth::{Credential, Role},
    devices::Command,
    private, valid, valid_target,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_studio::{Project, Target, bounded, digest, save};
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
        private(credential.endpoint.listen)?;
        ensure!(
            valid(&credential.id) && valid(&credential.token),
            "invalid profile"
        );
        let agent = agent(&credential.endpoint)?;
        Ok(Self { credential, agent })
    }
}

pub fn health(state: &Path) -> Result<Value> {
    let endpoint = super::auth::endpoint(state)?;
    let reply = agent(&endpoint)?
        .get(format!("https://{}/healthz", endpoint.listen))
        .call()?;
    ensure!(reply.status().is_success(), "server is not ready");
    Ok(json!({"ok":true}))
}
fn agent(endpoint: &super::Endpoint) -> Result<ureq::Agent> {
    let der = B64.decode(&endpoint.certificate)?;
    let roots = RootCerts::new_with_certs(&[Certificate::from_der(&der).to_owned()]);
    let tls = TlsConfig::builder()
        .root_certs(roots)
        .unversioned_rustls_crypto_provider(rustls::crypto::aws_lc_rs::default_provider().into())
        .build();
    let agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into();
    Ok(agent)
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
    fn post(&self, action: &str, body: &[u8]) -> Result<Vec<u8>> {
        let c = &self.credential;
        let url = format!("https://{}/v1/{action}", c.endpoint.listen);
        let mut reply = self
            .agent
            .post(url)
            .header("Authorization", format!("Bearer {}.{}", c.id, c.token))
            .header("Content-Type", "application/json")
            .send(body)
            .context("private server request failed")?;
        let status = reply.status();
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
                404 if matches!(action, "play" | "stop") =>
                    "no unnamed player; use --target with an ID from status",
                409 if action == "devices" =>
                    "device change rejected; check registered IDs, discovery results, published revision and player status",
                409 if action == "config" =>
                    "configuration change rejected; check current revision, read-only status and server log",
                409 => "player busy, stale session or revision not approved; check status",
                400 if action == "config" =>
                    "invalid configuration command or YAML; check arguments and server log",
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
    fn request(&self, action: &str, body: Value) -> Result<Value> {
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
    pub fn setup(&self) -> Result<(Role, Vec<Target>)> {
        let (role, targets, _) = self.setup_with_config()?;
        Ok((role, targets))
    }

    /// Also report whether the server uses declarative configuration instead of legacy assignments.
    pub fn setup_with_config(&self) -> Result<(Role, Vec<Target>, bool)> {
        let status = self.status(None)?;
        let role = serde_json::from_value(status["role"].clone())?;
        let config = status.get("config").is_some_and(Value::is_object);
        let Some(items) = status.get("targets") else {
            return Ok((role, vec![self.geometry(None, &status)?], config));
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
            targets.push(self.geometry(Some(id), item)?);
        }
        Ok((role, targets, config))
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
    pub fn devices(&self, command: Command) -> Result<Value> {
        match &command {
            Command::Add { id, .. } | Command::Refresh { id } | Command::Assign { id, .. } => {
                ensure!(valid_target(id), "invalid device ID");
            }
            Command::Discover {} | Command::List {} => {}
        }
        if let Command::Assign { revision, .. } = &command {
            ensure!(
                valid(revision),
                "expected a published project revision, not a path"
            );
        }
        self.request("devices", serde_json::to_value(command)?)
    }
    /// Read or update the paired server's YAML configuration as an operator.
    pub fn config(&self, command: super::config::Command) -> Result<Value> {
        if let super::config::Command::SetSceneTransition { transition, .. } = &command {
            ensure!(
                transition.feather.is_none_or(f64::is_finite),
                "expected a finite feather"
            );
        }
        self.request("config", serde_json::to_value(command)?)
    }
    pub fn pull(&self, revision: &str) -> Result<Project> {
        ensure!(valid(revision), "invalid revision");
        let raw = self.post("pull", &serde_json::to_vec(&json!({"revision":revision}))?)?;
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
            json!({"revision":revision,"instance":instance}),
        )
    }
    pub fn stop(&self, target: Option<&str>, session: &str) -> Result<Value> {
        self.request(&player_path(target, "stop")?, json!({"session":session}))
    }
}
pub fn pair(invite: &Path, profile: &Path) -> Result<Value> {
    ensure!(!profile.try_exists()?, "profile already exists");
    let mut client = Client::open(invite)?;
    let reply = client.request("pair", json!({}))?;
    client.credential.token = reply["token"]
        .as_str()
        .context("missing credential")?
        .into();
    let status = client.status(None)?;
    save(profile, &serde_json::to_vec(&client.credential)?)?;
    Ok(json!({"ok":true,"role":status["role"],"id":client.credential.id}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_paths_use_exact_canonical_ids() {
        assert_eq!(player_path(None, "play").unwrap(), "play");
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
