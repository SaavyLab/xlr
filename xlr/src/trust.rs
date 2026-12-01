//! Who this machine trusts, in two small files under the xlr home:
//!
//! - `hosts.toml` (client side): hosts this machine talks to, with the
//!   fingerprint pinned when they were added;
//! - `peers.toml` (host side): peers approved to talk to this machine and
//!   their roles, plus pairing requests awaiting approval.
//!
//! The files are the only shared state between `xlr serve` and the
//! `xlr peers` commands, so approving a peer needs no running daemon.

use crate::identity::{Fingerprint, write_private};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// At most this many pairing requests are kept; older ones are dropped.
const MAX_PENDING: usize = 16;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Status, names, and other reads.
    Read,
    /// Reads plus changes (routes, switches, scenes).
    Control,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Hosts {
    #[serde(default)]
    pub hosts: BTreeMap<String, Host>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Host {
    /// `address:port` of its `xlr serve`.
    pub address: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Peers {
    /// Approved peers, by fingerprint.
    #[serde(default)]
    pub approved: BTreeMap<String, Peer>,
    /// Pairing requests awaiting approval, by fingerprint.
    #[serde(default)]
    pub pending: BTreeMap<String, Pending>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Peer {
    pub name: String,
    pub role: Role,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Pending {
    pub name: String,
    pub code: String,
    /// Where the requester serves, for `xlr pair` requests: approving one
    /// also adds the requester as a host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Seconds since the Unix epoch.
    pub requested_at: u64,
}

impl Hosts {
    pub fn load(home: &Path) -> Result<Self, String> {
        load(&home.join("hosts.toml"))
    }

    pub fn save(&self, home: &Path) -> Result<(), String> {
        save(&home.join("hosts.toml"), self)
    }

    /// Runs `mutate` against `hosts.toml` under an exclusive cross-process
    /// lock, saving atomically on success.
    pub fn update<R>(
        home: &Path,
        mutate: impl FnOnce(&mut Self) -> Result<R, String>,
    ) -> Result<R, String> {
        let _lock = lock(home)?;
        let mut hosts = Self::load(home)?;
        let result = mutate(&mut hosts)?;
        hosts.save(home)?;
        Ok(result)
    }

    /// Updates a known host's address while keeping its pinned fingerprint.
    pub fn set_address(&mut self, name: &str, address: String) -> Result<String, String> {
        let host = self
            .hosts
            .get_mut(name)
            .ok_or_else(|| format!("no host named `{name}`"))?;
        let previous = std::mem::replace(&mut host.address, address);
        Ok(previous)
    }
}

impl Peers {
    pub fn load(home: &Path) -> Result<Self, String> {
        load(&home.join("peers.toml"))
    }

    pub fn save(&self, home: &Path) -> Result<(), String> {
        save(&home.join("peers.toml"), self)
    }

    /// Runs `mutate` against `peers.toml` under an exclusive cross-process
    /// lock, saving atomically on success.
    pub fn update<R>(
        home: &Path,
        mutate: impl FnOnce(&mut Self) -> Result<R, String>,
    ) -> Result<R, String> {
        let _lock = lock(home)?;
        let mut peers = Self::load(home)?;
        let result = mutate(&mut peers)?;
        peers.save(home)?;
        Ok(result)
    }

    pub fn role(&self, fingerprint: &Fingerprint) -> Option<Role> {
        self.approved
            .get(fingerprint.as_str())
            .map(|peer| peer.role)
    }

    /// Records (or refreshes) a pairing request.
    ///
    /// A follow-up unauthenticated request (such as `status`) may arrive
    /// without a name or callback address; preserve any values already
    /// recorded by an earlier `hello`.
    pub fn request(
        &mut self,
        fingerprint: &Fingerprint,
        name: &str,
        code: String,
        address: Option<String>,
    ) {
        let previous = self.pending.get(fingerprint.as_str());
        let name = if name.is_empty() {
            previous
                .map(|p| p.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "(unnamed)".to_owned())
        } else {
            name.to_owned()
        };
        let address = address.or_else(|| previous.and_then(|p| p.address.clone()));
        self.pending.insert(
            fingerprint.to_string(),
            Pending {
                name,
                code,
                address,
                requested_at: now(),
            },
        );
        while self.pending.len() > MAX_PENDING {
            let oldest = self
                .pending
                .iter()
                .min_by_key(|(_, pending)| pending.requested_at)
                .map(|(key, _)| key.clone())
                .expect("nonempty");
            self.pending.remove(&oldest);
        }
    }

    /// Approves the pending request whose code or fingerprint prefix
    /// matches `selector`, returning its fingerprint and the request.
    pub fn approve(&mut self, selector: &str, role: Role) -> Result<(String, Pending), String> {
        let wanted = selector.replace([' ', '-'], "").to_ascii_lowercase();
        let matches: Vec<String> = self
            .pending
            .iter()
            .filter(|(fingerprint, pending)| {
                pending.code.replace(' ', "") == wanted
                    || (wanted.len() >= 8 && fingerprint.starts_with(&wanted))
            })
            .map(|(fingerprint, _)| fingerprint.clone())
            .collect();
        let fingerprint = match matches.as_slice() {
            [one] => one.clone(),
            [] => {
                return Err(format!(
                    "no pending request matches `{selector}`; see `xlr peers`"
                ));
            }
            _ => {
                return Err(format!(
                    "`{selector}` matches several requests; use a fingerprint"
                ));
            }
        };
        let pending = self.pending.remove(&fingerprint).expect("matched");
        self.approved.insert(
            fingerprint.clone(),
            Peer {
                name: pending.name.clone(),
                role,
            },
        );
        Ok((fingerprint, pending))
    }

    /// Changes an approved peer's role, matching by name or fingerprint prefix.
    pub fn set_role(&mut self, selector: &str, role: Role) -> Result<(String, Peer), String> {
        let fingerprint = self.find_approved(selector)?;
        let peer = self.approved.get_mut(&fingerprint).expect("matched");
        peer.role = role;
        Ok((fingerprint, peer.clone()))
    }

    /// Removes an approved peer, matching by name or fingerprint prefix.
    pub fn remove(&mut self, selector: &str) -> Result<(String, Peer), String> {
        let fingerprint = self.find_approved(selector)?;
        let peer = self.approved.remove(&fingerprint).expect("matched");
        Ok((fingerprint, peer))
    }

    fn find_approved(&self, selector: &str) -> Result<String, String> {
        let wanted = selector.replace('-', "").to_ascii_lowercase();
        let matches: Vec<String> = self
            .approved
            .iter()
            .filter(|(fingerprint, peer)| {
                peer.name == selector || (wanted.len() >= 8 && fingerprint.starts_with(&wanted))
            })
            .map(|(fingerprint, _)| fingerprint.clone())
            .collect();
        match matches.as_slice() {
            [one] => Ok(one.clone()),
            [] => Err(format!("no approved peer matches `{selector}`")),
            _ => Err(format!(
                "`{selector}` matches several peers; use a fingerprint prefix"
            )),
        }
    }
}

fn lock(home: &Path) -> Result<fs::File, String> {
    fs::create_dir_all(home).map_err(|error| format!("{}: {error}", home.display()))?;
    let path = home.join(".trust.lock");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.lock()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(file)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn load<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Writes atomically: a unique sibling temporary file synced and renamed over
/// the target.
fn save<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text = toml::to_string(value).map_err(|error| error.to_string())?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("trust");
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    if let Err(error) = write_private(&temporary, text.as_bytes()) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("{}: {error}", path.display()));
    }
    #[cfg(unix)]
    if let Some(dir) = path.parent()
        && let Ok(handle) = fs::File::open(dir)
    {
        let _ = handle.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_approved_by_code_or_fingerprint_prefix() {
        let mut peers = Peers::default();
        let a = Fingerprint::of(b"a");
        let b = Fingerprint::of(b"b");
        peers.request(&a, "laptop", "123 456".to_owned(), None);
        peers.request(
            &b,
            "desktop",
            "654 321".to_owned(),
            Some("10.0.0.9:7373".to_owned()),
        );
        assert_eq!(peers.role(&a), None);
        let (approved, pending) = peers.approve("123456", Role::Read).unwrap();
        assert_eq!(
            (approved.as_str(), pending.name.as_str()),
            (a.as_str(), "laptop")
        );
        assert_eq!(pending.address, None);
        assert_eq!(peers.role(&a), Some(Role::Read));
        let (_, mutual) = peers.approve(&b.as_str()[..8], Role::Control).unwrap();
        assert_eq!(mutual.address.as_deref(), Some("10.0.0.9:7373"));
        assert_eq!(peers.role(&b), Some(Role::Control));
        assert!(peers.pending.is_empty());
        assert!(peers.approve("000000", Role::Read).is_err());
    }

    #[test]
    fn pending_requests_are_bounded() {
        let mut peers = Peers::default();
        for index in 0..(MAX_PENDING + 5) {
            peers.request(
                &Fingerprint::of(&index.to_be_bytes()),
                "x",
                "000 000".to_owned(),
                None,
            );
        }
        assert_eq!(peers.pending.len(), MAX_PENDING);
    }

    #[test]
    fn files_round_trip() {
        let home = std::env::temp_dir().join(format!("xlr-trust-test-{}", std::process::id()));
        let mut peers = Peers::default();
        peers.request(&Fingerprint::of(b"a"), "laptop", "123 456".to_owned(), None);
        peers.approve("123456", Role::Control).unwrap();
        peers.save(&home).unwrap();
        assert_eq!(Peers::load(&home).unwrap().approved.len(), 1);
        let mut hosts = Hosts::default();
        hosts.hosts.insert(
            "mac".to_owned(),
            Host {
                address: "10.0.0.2:7373".to_owned(),
                fingerprint: Fingerprint::of(b"m").to_string(),
            },
        );
        hosts.save(&home).unwrap();
        assert_eq!(
            Hosts::load(&home).unwrap().hosts["mac"].address,
            "10.0.0.2:7373"
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn set_address_preserves_fingerprint() {
        let mut hosts = Hosts::default();
        let fp = Fingerprint::of(b"mac").to_string();
        hosts.hosts.insert(
            "mac".to_owned(),
            Host {
                address: "100.77.115.121:7373".to_owned(),
                fingerprint: fp.clone(),
            },
        );
        let previous = hosts
            .set_address("mac", "mac-mini.taildc0632.ts.net:7373".to_owned())
            .unwrap();
        assert_eq!(previous, "100.77.115.121:7373");
        assert_eq!(
            hosts.hosts["mac"].address,
            "mac-mini.taildc0632.ts.net:7373"
        );
        assert_eq!(hosts.hosts["mac"].fingerprint, fp);
        assert!(
            hosts
                .set_address("missing", "1.2.3.4:7373".to_owned())
                .is_err()
        );
    }

    #[test]
    fn set_role_updates_by_name_or_fingerprint_prefix() {
        let mut peers = Peers::default();
        let a = Fingerprint::of(b"peer-a");
        peers.request(&a, "desktop", "111 222".to_owned(), None);
        peers.approve("111222", Role::Read).unwrap();
        let (_, peer) = peers.set_role("desktop", Role::Control).unwrap();
        assert_eq!(peer.role, Role::Control);
        assert_eq!(peers.role(&a), Some(Role::Control));
        let (_, peer) = peers.set_role(&a.as_str()[..8], Role::Read).unwrap();
        assert_eq!(peer.role, Role::Read);
        assert!(peers.set_role("nobody", Role::Control).is_err());
    }

    #[test]
    fn concurrent_updates_do_not_lose_entries() {
        let home = std::env::temp_dir().join(format!(
            "xlr-trust-concurrent-{}-{}",
            std::process::id(),
            now()
        ));
        std::thread::scope(|scope| {
            for index in 0u32..8 {
                let home = &home;
                scope.spawn(move || {
                    Peers::update(home, |peers| {
                        let fp = Fingerprint::of(&index.to_be_bytes());
                        peers.approved.insert(
                            fp.to_string(),
                            Peer {
                                name: format!("peer-{index}"),
                                role: Role::Read,
                            },
                        );
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
        let loaded = Peers::load(&home).unwrap();
        assert_eq!(loaded.approved.len(), 8);
        fs::remove_dir_all(home).unwrap();
    }
}
