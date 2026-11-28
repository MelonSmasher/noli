//! The machines this client knows, saved as a versioned JSON file in the
//! app's data directory. This device is always present and can't be
//! removed.
//!
//! The file is `{"version": 1, ...}`. Unsupported formats are refused rather
//! than overwritten. Writes go through a temp file and an atomic rename, with
//! mode 0600.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::machine::{Machine, THIS_DEVICE, TransportSpec};
use noli_mesh::PairedServer;

/// The registry file format this build writes.
pub const CURRENT_VERSION: u32 = 1;

#[derive(Debug)]
pub(crate) struct RegistryChanges {
    pub added: Vec<Machine>,
    pub removed: Vec<String>,
}

fn validate_instance_id(instance_id: &str) -> Result<(), String> {
    if instance_id.len() != 64
        || !instance_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("A mesh server must have a lowercase SHA-256 public-key fingerprint.".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryFile {
    version: u32,
    machines: Vec<Machine>,
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not a valid machine list: {reason}")]
    Invalid { path: PathBuf, reason: String },
    #[error(
        "{path} was written by a newer Noli (format {found}; this one reads up to {CURRENT_VERSION})"
    )]
    TooNew { path: PathBuf, found: u32 },
    #[error("{0}")]
    Input(String),
    #[error("no machine {0}")]
    Unknown(String),
}

impl RegistryError {
    pub fn code(&self) -> &'static str {
        match self {
            RegistryError::Io { .. } => "registry.io",
            RegistryError::Invalid { .. } => "registry.invalid",
            RegistryError::TooNew { .. } => "registry.too_new",
            RegistryError::Input(_) => "machine.invalid",
            RegistryError::Unknown(_) => "machine.unknown",
        }
    }
}

/// The machine list and the file it lives in. Mutations persist before they
/// return; [`crate::Pool`] applies them to a staged clone so readers of the
/// installed list never wait on file I/O.
#[derive(Debug, Clone)]
pub struct Registry {
    path: PathBuf,
    machines: Vec<Machine>,
}

impl Registry {
    /// Loads `path`, or starts with this device alone if the file doesn't exist.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, RegistryError> {
        let path = path.into();
        let text = match noli_platform::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let reg = Self {
                    path,
                    machines: vec![Machine::this_device()],
                };
                reg.save()?;
                return Ok(reg);
            }
            Err(source) => return Err(RegistryError::Io { path, source }),
        };
        let invalid = |reason: String| RegistryError::Invalid {
            path: path.clone(),
            reason,
        };
        let doc: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| invalid(e.to_string()))?;
        let found = doc
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v >= 1)
            .ok_or_else(|| invalid("no format version".into()))?;
        if found > CURRENT_VERSION {
            return Err(RegistryError::TooNew {
                path: path.clone(),
                found,
            });
        }
        let file: RegistryFile = serde_json::from_value(doc).map_err(|e| invalid(e.to_string()))?;
        let mut reg = Self {
            path: path.clone(),
            machines: file.machines,
        };
        reg.normalize().map_err(invalid)?;
        Ok(reg)
    }

    /// This device first, unique ids, every target valid.
    fn normalize(&mut self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        let mut instances = std::collections::HashSet::new();
        for m in &self.machines {
            if !seen.insert(m.id.as_str()) {
                return Err(format!("machine id {} appears twice", m.id));
            }
            match (&m.transport, m.id == THIS_DEVICE) {
                (TransportSpec::Local, true) => {}
                (TransportSpec::Mesh { instance_id }, false) => {
                    validate_instance_id(instance_id)?;
                    if !instances.insert(instance_id) {
                        return Err("a paired instance appears twice".into());
                    }
                }
                _ => return Err(format!("machine {} has the wrong transport", m.id)),
            }
        }
        match self.machines.iter().position(|m| m.id == THIS_DEVICE) {
            Some(0) => {}
            Some(i) => {
                let local = self.machines.remove(i);
                self.machines.insert(0, local);
            }
            None => self.machines.insert(0, Machine::this_device()),
        }
        self.machines[0].hostname = Machine::this_device().hostname;
        for machine in &mut self.machines {
            if let Some(name) = &machine.name_override {
                let name = Self::label(name, "").map_err(|e| e.to_string())?;
                machine.name_override = (!name.is_empty()).then_some(name);
            }
            machine.resolve_label();
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn machines(&self) -> &[Machine] {
        &self.machines
    }

    pub fn get(&self, id: &str) -> Option<&Machine> {
        self.machines.iter().find(|m| m.id == id)
    }

    fn label(label: &str, fallback: &str) -> Result<String, RegistryError> {
        let label = label.trim();
        let label = if label.is_empty() { fallback } else { label };
        if label.chars().any(char::is_control) || label.len() > 200 {
            return Err(RegistryError::Input(
                "Enter a shorter name without control characters.".into(),
            ));
        }
        Ok(label.to_owned())
    }

    /// Records an already-authorized outgoing server. Pool is the trust
    /// boundary: it supplies only entries from the helper's durable grants.
    pub(crate) fn add(
        &mut self,
        label: &str,
        server: &PairedServer,
    ) -> Result<Machine, RegistryError> {
        validate_instance_id(&server.instance_id).map_err(RegistryError::Input)?;
        if self.machines.iter().any(|machine| {
            matches!(&machine.transport, TransportSpec::Mesh { instance_id } if instance_id == &server.instance_id)
        }) {
            return Err(RegistryError::Input("This paired server is already added.".into()));
        }
        let machine = Self::paired_machine(label, server)?;
        self.machines.push(machine.clone());
        self.save_or_undo(|reg| {
            reg.machines.pop();
        })?;
        Ok(machine)
    }

    fn paired_machine(label: &str, server: &PairedServer) -> Result<Machine, RegistryError> {
        let name = Self::label(label, "")?;
        // Helper names are bounded to 80 Unicode scalar values, not 200
        // UTF-8 bytes like user overrides. Display metadata cannot block sync.
        let hostname: String = server
            .name
            .trim()
            .chars()
            .filter(|character| !character.is_control())
            .take(80)
            .collect();
        let mut machine = Machine {
            // This mapping survives removal and re-pairing, and cannot be
            // confused with a hostname or the local machine's id.
            id: format!("mesh-{}", server.instance_id),
            label: String::new(),
            name_override: (!name.is_empty()).then_some(name),
            hostname: (!hostname.is_empty()).then_some(hostname),
            transport: TransportSpec::Mesh {
                instance_id: server.instance_id.clone(),
            },
        };
        machine.resolve_label();
        Ok(machine)
    }

    /// Reconciles only the outgoing grants. Discovered peers and incoming
    /// controllers are never interpreted as permission to connect outward.
    pub(crate) fn sync_mesh(
        &mut self,
        servers: &[PairedServer],
    ) -> Result<RegistryChanges, RegistryError> {
        let mut paired = std::collections::HashSet::with_capacity(servers.len());
        for server in servers {
            validate_instance_id(&server.instance_id).map_err(RegistryError::Input)?;
            if !paired.insert(server.instance_id.as_str()) {
                return Err(RegistryError::Input(
                    "The helper reported a duplicate paired server.".into(),
                ));
            }
        }
        let removed: Vec<String> = self
            .machines
            .iter()
            .filter_map(|machine| match &machine.transport {
                TransportSpec::Mesh { instance_id } if !paired.contains(instance_id.as_str()) => {
                    Some(machine.id.clone())
                }
                _ => None,
            })
            .collect();
        let mut added = Vec::new();
        for server in servers {
            if !self.machines.iter().any(|machine| {
                matches!(&machine.transport, TransportSpec::Mesh { instance_id } if instance_id == &server.instance_id)
            }) {
                added.push(Self::paired_machine("", server)?);
            }
        }
        if !added.is_empty() || !removed.is_empty() {
            let before = self.machines.clone();
            self.machines
                .retain(|machine| !removed.contains(&machine.id));
            self.machines.extend(added.iter().cloned());
            self.save_or_undo(|reg| reg.machines = before)?;
        }
        Ok(RegistryChanges { added, removed })
    }

    /// Changes only the display-name override, never the pinned identity.
    pub fn update(&mut self, id: &str, label: &str) -> Result<Machine, RegistryError> {
        let idx = self
            .machines
            .iter()
            .position(|machine| machine.id == id)
            .ok_or_else(|| RegistryError::Unknown(id.into()))?;
        let name = Self::label(label, "")?;
        let before = self.machines[idx].clone();
        self.machines[idx].name_override = (!name.is_empty()).then_some(name);
        self.machines[idx].resolve_label();
        let after = self.machines[idx].clone();
        self.save_or_undo(|reg| reg.machines[idx] = before)?;
        Ok(after)
    }

    /// Cache a reported hostname without changing an explicit display name.
    pub fn observe_hostname(&mut self, id: &str, hostname: &str) -> Result<(), RegistryError> {
        if hostname.is_empty() {
            return Ok(());
        }
        let hostname = Self::label(hostname, "")?;
        let idx = self
            .machines
            .iter()
            .position(|m| m.id == id)
            .ok_or_else(|| RegistryError::Unknown(id.into()))?;
        if self.machines[idx].hostname.as_ref() == Some(&hostname) {
            return Ok(());
        }
        let before = self.machines[idx].clone();
        self.machines[idx].hostname = Some(hostname);
        self.machines[idx].resolve_label();
        self.save_or_undo(|reg| reg.machines[idx] = before)
    }

    pub fn remove(&mut self, id: &str) -> Result<Machine, RegistryError> {
        if id == THIS_DEVICE {
            return Err(RegistryError::Input(
                "The local computer can't be removed.".into(),
            ));
        }
        let idx = self
            .machines
            .iter()
            .position(|m| m.id == id)
            .ok_or_else(|| RegistryError::Unknown(id.into()))?;
        let removed = self.machines.remove(idx);
        let undo = removed.clone();
        self.save_or_undo(|reg| reg.machines.insert(idx, undo))?;
        Ok(removed)
    }

    fn save_or_undo(&mut self, undo: impl FnOnce(&mut Self)) -> Result<(), RegistryError> {
        let result = self.save();
        if result.is_err() {
            undo(self);
        }
        result
    }

    fn save(&self) -> Result<(), RegistryError> {
        use std::io::Write;
        let io = |source| RegistryError::Io {
            path: self.path.clone(),
            source,
        };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let file = RegistryFile {
            version: CURRENT_VERSION,
            machines: self.machines.clone(),
        };
        let mut text =
            serde_json::to_string_pretty(&file).map_err(|e| io(std::io::Error::other(e)))?;
        text.push('\n');
        let tmp = self
            .path
            .with_extension(format!("tmp.{}", std::process::id()));
        let write = || -> std::io::Result<()> {
            let mut f = noli_platform::fs::PrivateOpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        };
        write().map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io(e)
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn server(key: char, name: &str) -> PairedServer {
        PairedServer {
            instance_id: key.to_string().repeat(64),
            peer_id: format!("node-{key}"),
            name: name.into(),
        }
    }

    #[test]
    fn a_new_registry_has_this_device_and_round_trips() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("machines.json");
        let mut reg = Registry::load(&path).expect("load");
        assert_eq!(reg.machines(), [Machine::this_device()]);
        let added = reg.add("  ", &server('a', "worker")).expect("add");
        assert_eq!(added.label, "worker");
        let again = Registry::load(&path).expect("reload");
        assert_eq!(again.machines(), reg.machines());
        assert!(reg.add("dup", &server('a', "other-name")).is_err());
        assert!(reg.remove(THIS_DEVICE).is_err());
        assert_eq!(reg.update(THIS_DEVICE, "Mac").expect("rename").label, "Mac");
        reg.remove(&added.id).expect("remove");
        assert_eq!(Registry::load(&path).expect("reload").machines().len(), 1);
    }

    #[test]
    fn hostname_updates_preserve_overrides_and_reset_survives_reload() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("machines.json");
        let mut reg = Registry::load(&path).expect("load");
        let id = reg.add("", &server('a', "worker")).expect("add").id;
        reg.observe_hostname(&id, "worker.example.net")
            .expect("hostname");
        assert_eq!(reg.get(&id).unwrap().label, "worker.example.net");
        reg.update(&id, "Build box").expect("override");
        reg.observe_hostname(&id, "new-worker").expect("refresh");
        assert_eq!(reg.get(&id).unwrap().label, "Build box");
        reg.update(&id, "  ").expect("reset");
        let mut reg = Registry::load(&path).expect("reload");
        assert_eq!(reg.get(&id).unwrap().label, "new-worker");
        assert_eq!(reg.get(&id).unwrap().name_override, None);
        reg.observe_hostname(&id, "third-worker").expect("refresh");
        assert_eq!(reg.get(&id).unwrap().label, "third-worker");
        reg.update(THIS_DEVICE, "Desk").expect("local override");
        reg.update(THIS_DEVICE, "").expect("local reset");
        assert_eq!(
            reg.get(THIS_DEVICE).unwrap().label,
            Machine::this_device().label
        );
    }

    #[test]
    fn sync_maps_keys_not_names_and_preserves_ids_and_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("machines.json");
        let mut reg = Registry::load(&path).unwrap();
        let a = server('a', "same-name");
        let b = server('b', "same-name");
        let changes = reg.sync_mesh(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(changes.added.len(), 2);
        let a_id = changes.added[0].id.clone();
        let b_id = changes.added[1].id.clone();
        assert_ne!(a_id, b_id);
        reg.update(&a_id, "Build server").unwrap();
        let changes = reg.sync_mesh(&[a.clone(), b.clone()]).unwrap();
        assert!(changes.added.is_empty() && changes.removed.is_empty());
        assert_eq!(reg.get(&a_id).unwrap().label, "Build server");
        let changes = reg.sync_mesh(std::slice::from_ref(&b)).unwrap();
        assert_eq!(changes.removed.as_slice(), std::slice::from_ref(&a_id));
        assert!(reg.get(&a_id).is_none());
        let mut reg = Registry::load(&path).unwrap();
        let changes = reg.sync_mesh(&[a, b]).unwrap();
        assert_eq!(changes.added[0].id, a_id);
        assert!(reg.get(&b_id).is_some());
    }

    #[test]
    fn a_newer_format_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("machines.json");
        let text = r#"{"version": 2, "machines": [], "future": true}"#;
        std::fs::write(&path, text).expect("write");
        assert!(matches!(
            Registry::load(&path),
            Err(RegistryError::TooNew { found: 2, .. })
        ));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);
    }

    #[test]
    fn a_hand_edited_file_with_a_name_instead_of_a_key_is_refused() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("machines.json");
        std::fs::write(
            &path,
            r#"{"version":1,"machines":[{"id":"x","label":"x","name_override":null,"hostname":null,"transport":{"kind":"mesh","instance_id":"worker"}}]}"#,
        )
        .expect("write");
        assert!(matches!(
            Registry::load(&path),
            Err(RegistryError::Invalid { .. })
        ));
    }
}
