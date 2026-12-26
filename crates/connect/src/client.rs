use super::{
    auth::{Credential, Role},
    private, valid,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_studio::{Project, Target, bounded, digest, save};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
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
                403 => "role does not permit this operation",
                409 => "player busy, stale session or revision not approved; check status",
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
    pub fn status(&self) -> Result<Value> {
        self.request("status", json!({}))
    }
    pub fn setup(&self) -> Result<(Role, Target)> {
        let status = self.status()?;
        let role = serde_json::from_value(status["role"].clone())?;
        let bytes = self.post("geometry", b"{}")?;
        let mut target = Target::from_capture(&bytes, status["target"]["simulated"] == true)?;
        ensure!(
            target.info["map_sha256"] == status["target"]["map_sha256"],
            "server changed maps; reconnect"
        );
        target.info["connected"] = json!(true);
        Ok((role, target))
    }
    pub fn list(&self) -> Result<Value> {
        self.request("list", json!({}))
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
    pub fn play(&self, revision: &str, instance: &str) -> Result<Value> {
        self.request("play", json!({"revision":revision,"instance":instance}))
    }
    pub fn stop(&self, session: &str) -> Result<Value> {
        self.request("stop", json!({"session":session}))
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
    let status = client.status()?;
    save(profile, &serde_json::to_vec(&client.credential)?)?;
    Ok(json!({"ok":true,"role":status["role"],"id":client.credential.id}))
}
