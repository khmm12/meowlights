//! Shared private API contract. No transport, filesystem or device access.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::net::SocketAddrV4;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    /// Address dialed by clients. Never a wildcard.
    #[serde(rename = "listen")]
    pub address: SocketAddrV4,
    /// Explicit null selects HTTP. A missing pin must not select plaintext.
    #[serde(deserialize_with = "Option::deserialize")]
    pub certificate: Option<String>,
}
impl Endpoint {
    pub fn validate(&self) -> Result<()> {
        check_bind(self.address)?;
        ensure!(
            !self.address.ip().is_unspecified(),
            "expected a concrete client endpoint"
        );
        ensure!(
            self.certificate.as_ref().is_none_or(|c| !c.is_empty()),
            "empty certificate"
        );
        Ok(())
    }
    pub fn scheme(&self) -> &'static str {
        if self.certificate.is_some() {
            "https"
        } else {
            "http"
        }
    }
    pub fn url(&self) -> String {
        format!("{}://{}", self.scheme(), self.address)
    }
}

pub fn check_bind(addr: SocketAddrV4) -> Result<()> {
    ensure!(
        addr.port() != 0 && !addr.ip().is_multicast() && !addr.ip().is_broadcast(),
        "expected a unicast or wildcard IPv4 address and fixed port"
    );
    Ok(())
}
// Used both when loading the manifest and before constructing a client URL.
pub fn valid_target(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}
pub fn valid_digest(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Management operations supported by this server, independent of the caller's role.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Management {
    Static,
    Devices,
    Config,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Reader,
    Author,
    Operator,
    /// Access to explicitly granted physical lights only.
    Lights,
}
impl Role {
    pub fn writes(self) -> bool {
        matches!(self, Self::Author | Self::Operator)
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
            "lights" => Ok(Self::Lights),
            _ => Err("expected reader, author, operator or lights".into()),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub endpoint: Endpoint,
    pub id: String,
    pub token: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pull {
    pub revision: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Play {
    pub revision: String,
    pub instance: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayEffects {
    pub instance: String,
    pub session: String,
    pub effects: Vec<EffectCue>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectCue {
    /// Exact scene file stem in the active approval, not a path.
    pub effect: String,
    pub seconds: u32,
    /// Omit to generate a seed; an explicit zero is valid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u32>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    pub session: String,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DeviceCommand {
    Discover {},
    List {},
    Add {
        selector: String,
        id: String,
    },
    Refresh {
        id: String,
    },
    Assign {
        id: String,
        revision: String,
        follow_playlist: bool,
    },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConfigCommand {
    Get {},
    Assign {
        id: String,
        playlist: String,
        if_revision: String,
    },
    SetSceneTransition {
        playlist: String,
        scene_index: usize,
        transition: Transition,
        if_revision: String,
    },
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feather: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::Role;

    #[test]
    fn role_capabilities_are_explicit() {
        for (name, role, writes, controls) in [
            ("reader", Role::Reader, false, false),
            ("author", Role::Author, true, false),
            ("operator", Role::Operator, true, true),
            ("lights", Role::Lights, false, false),
        ] {
            assert!(name.parse::<Role>().ok() == Some(role));
            assert_eq!(role.writes(), writes);
            assert_eq!(role.controls(), controls);
        }
    }
}
