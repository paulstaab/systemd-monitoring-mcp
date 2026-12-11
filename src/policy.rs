//! Startup-loaded grants for systemd managers and exact unit names.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use serde::Deserialize;

use crate::domain::utils::{is_hosting_account_name, normalize_unit};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Permission {
    Read,
    Logs,
    Manage,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagerPolicy {
    #[serde(default)]
    manager: HashSet<Permission>,
    #[serde(default)]
    units: HashMap<String, HashSet<Permission>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    version: u32,
    #[serde(default)]
    pub(crate) system: ManagerPolicy,
    #[serde(default)]
    pub(crate) users: HashMap<String, ManagerPolicy>,
}

impl Policy {
    /// Loads a configured file and fails startup on invalid or unreadable content.
    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let bytes = std::fs::read(path).map_err(|error| {
            std::io::Error::other(format!("policy file {}: {error}", path.display()))
        })?;
        Self::parse(&bytes)
            .map_err(|error| format!("policy file {}: {error}", path.display()).into())
    }

    /// Parses version 1 and validates targets and manager-level permissions.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let policy: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if policy.version != 1 {
            return Err("unsupported policy version".into());
        }
        if policy
            .users
            .keys()
            .any(|name| !is_hosting_account_name(name))
        {
            return Err("invalid policy account name".into());
        }
        for manager in std::iter::once(&policy.system).chain(policy.users.values()) {
            if manager
                .manager
                .iter()
                .any(|permission| *permission != Permission::Read)
            {
                return Err("only read is supported at manager level".into());
            }
            if manager.units.keys().any(|unit| {
                !unit
                    .rsplit_once('.')
                    .is_some_and(|(name, suffix)| !name.is_empty() && !suffix.is_empty())
                    || normalize_unit(Some(unit.clone())).ok().flatten().as_ref() != Some(unit)
            }) {
                return Err("invalid policy unit name".into());
            }
        }
        Ok(policy)
    }
}

impl ManagerPolicy {
    /// Reports whether manager-wide health is visible.
    pub(crate) fn health_allowed(&self) -> bool {
        self.manager.contains(&Permission::Read)
    }

    /// Checks exact unit membership for the requested permission.
    pub(crate) fn allows(&self, unit: &str, permission: Permission) -> bool {
        self.units
            .get(unit)
            .is_some_and(|permissions| permissions.contains(&permission))
    }

    /// Enumerates exact unit names with the requested permission.
    pub(crate) fn units_with(&self, permission: Permission) -> impl Iterator<Item = &str> {
        self.units
            .iter()
            .filter(move |(_, permissions)| permissions.contains(&permission))
            .map(|(unit, _)| unit.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rejects invalid targets and grants instead of silently enabling unrestricted monitoring.
    #[test]
    fn policy_validates_version_names_and_permission_placement() {
        for invalid in [
            r#"{}"#,
            r#"{"version":2}"#,
            r#"{"version":1,"system":{"manager":["manage"]}}"#,
            r#"{"version":1,"users":{"all":{}}}"#,
            r#"{"version":1,"users":{"both":{}}}"#,
            r#"{"version":1,"system":{"units":{"*.service":["read"]}}}"#,
            r#"{"version":1,"system":{"units":{"foo.service":["enable"]}}}"#,
        ] {
            assert!(Policy::parse(invalid.as_bytes()).is_err(), "{invalid}");
        }
        let policy = Policy::parse(
            br#"{"version":1,"system":{"manager":["read"],"units":{"foo.service":["logs"]}}}"#,
        )
        .unwrap();
        assert!(policy.system.health_allowed());
        assert!(policy.system.allows("foo.service", Permission::Logs));
        assert!(!policy.system.allows("foo.service", Permission::Read));
        assert!(!policy.system.allows("foo.service", Permission::Manage));
    }
}
