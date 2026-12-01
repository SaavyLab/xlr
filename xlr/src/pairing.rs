//! `xlr id`, `xlr hosts`, `xlr peers`, and `xlr pair`: identity and pairing.

use crate::{
    config,
    identity::{Fingerprint, Identity, pairing_code},
    remote::{self, Request},
    trust::{Host, Hosts, Peer, Peers, Role},
    ui::Palette,
};
use serde::Serialize;
use std::path::Path;

#[derive(Serialize)]
pub struct IdInfo {
    pub name: String,
    pub short: String,
    pub fingerprint: String,
}

#[derive(Serialize)]
pub struct HostEntry {
    pub name: String,
    pub address: String,
    pub fingerprint: String,
    pub short: String,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Serialize)]
pub struct PeersList {
    pub approved: Vec<ApprovedPeer>,
    pub pending: Vec<PendingPeer>,
}

#[derive(Serialize)]
pub struct ApprovedPeer {
    pub name: String,
    pub fingerprint: String,
    pub short: String,
    pub role: Role,
}

#[derive(Serialize)]
pub struct PendingPeer {
    pub name: String,
    pub fingerprint: String,
    pub short: String,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub requested_at: u64,
}

pub fn id_info(home: &Path) -> Result<IdInfo, String> {
    let identity = Identity::load_or_create(home)?;
    Ok(IdInfo {
        name: remote::hostname(),
        short: identity.fingerprint.short(),
        fingerprint: identity.fingerprint.to_string(),
    })
}

pub fn render_id(info: &IdInfo, ui: Palette) -> String {
    format!(
        "{}  {}\n{} {}",
        ui.bold(&info.name),
        ui.cyan(&info.short),
        ui.dim("fingerprint"),
        ui.dim(&info.fingerprint)
    )
}

pub fn list_hosts_data(home: &Path) -> Result<Vec<HostEntry>, String> {
    let hosts = Hosts::load(home)?;
    if hosts.hosts.is_empty() {
        return Ok(Vec::new());
    }
    let identity = Identity::load_or_create(home)?;
    let mut entries = Vec::with_capacity(hosts.hosts.len());
    for (name, host) in &hosts.hosts {
        let pinned = Fingerprint::parse(&host.fingerprint)?;
        let (state, role, code, detail) = match remote::call(
            &identity,
            &host.address,
            Some(pinned.clone()),
            &Request::Hello {
                name: remote::hostname(),
                serve_port: None,
                serve_address: None,
            },
        ) {
            Ok((response, _)) => match (response.result, response.error) {
                (Some(result), _) => (
                    "paired",
                    Some(result["role"].as_str().unwrap_or("?").to_owned()),
                    None,
                    None,
                ),
                (_, Some(error)) if error.kind == "pairing-required" => {
                    ("pending", None, error.code, None)
                }
                (_, Some(error)) => ("error", None, None, Some(error.message)),
                _ => ("error", None, None, Some("empty response".to_owned())),
            },
            Err(error) => ("unreachable", None, None, Some(error)),
        };
        entries.push(HostEntry {
            name: name.clone(),
            address: host.address.clone(),
            fingerprint: host.fingerprint.clone(),
            short: pinned.short(),
            state,
            role,
            code,
            detail,
        });
    }
    Ok(entries)
}

pub fn render_hosts(entries: &[HostEntry], ui: Palette) -> String {
    if entries.is_empty() {
        return ui.dim("No hosts. Add one with `xlr hosts add <address>` or `xlr pair <address>`.");
    }
    let name_width = entries
        .iter()
        .map(|entry| entry.name.chars().count())
        .max()
        .unwrap_or(0);
    let addr_width = entries
        .iter()
        .map(|entry| entry.address.chars().count())
        .max()
        .unwrap_or(0);
    entries
        .iter()
        .map(|entry| {
            let name_col = Palette::pad_right(
                &ui.bold(&entry.name),
                entry.name.chars().count(),
                name_width,
            );
            let addr_col = Palette::pad_right(
                &ui.dim(&entry.address),
                entry.address.chars().count(),
                addr_width,
            );
            let status = match entry.state {
                "paired" => {
                    let role = entry.role.as_deref().unwrap_or("?");
                    let role_styled = if role == "control" {
                        ui.magenta(role)
                    } else {
                        ui.cyan(role)
                    };
                    format!("{} ({role_styled})", ui.green("● paired"))
                }
                "pending" => format!(
                    "{}  {}",
                    ui.yellow("◐ pending"),
                    ui.dim(&format!(
                        "on {}, run `xlr peers approve {}`",
                        entry.name,
                        entry.code.as_deref().unwrap_or_default().replace(' ', "")
                    ))
                ),
                "unreachable" => {
                    let raw = entry.detail.as_deref().unwrap_or("?");
                    let prefix = format!("{}: ", entry.address);
                    let concise = raw.strip_prefix(&prefix).unwrap_or(raw);
                    format!("{}  {}", ui.bold_red("✗ unreachable"), ui.dim(concise))
                }
                _ => format!(
                    "{}  {}",
                    ui.bold_red("✗ error"),
                    entry.detail.as_deref().unwrap_or("?")
                ),
            };
            format!("{name_col}  {addr_col}  {}  {status}", ui.dim(&entry.short))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One-way: this machine reads the host.
pub fn add_host(
    home: &Path,
    name: Option<&str>,
    address: &str,
    fingerprint: Option<&str>,
) -> Result<String, String> {
    connect(home, name, address, fingerprint, None)
}

/// Both ways: this machine reads the host, and the host (once it approves)
/// reads this machine, with the host granted `grant` here.
pub fn pair(
    home: &Path,
    name: Option<&str>,
    address: &str,
    fingerprint: Option<&str>,
    port: u16,
    advertise: Option<&str>,
    grant: Role,
) -> Result<String, String> {
    let advertised = match advertise {
        Some(raw) => Some(remote::validate_address(raw, port)?),
        None => config::host_address()
            .as_deref()
            .map(|raw| remote::validate_address(raw, port))
            .transpose()?,
    };
    connect(
        home,
        name,
        address,
        fingerprint,
        Some(Mutual {
            port,
            advertise: advertised,
            grant,
        }),
    )
}

struct Mutual {
    port: u16,
    advertise: Option<String>,
    grant: Role,
}

fn connect(
    home: &Path,
    name: Option<&str>,
    address: &str,
    fingerprint: Option<&str>,
    mutual: Option<Mutual>,
) -> Result<String, String> {
    let identity = Identity::load_or_create(home)?;
    let pinned = fingerprint.map(Fingerprint::parse).transpose()?;
    let address = remote::validate_address(address, remote::DEFAULT_PORT)?;
    let (serve_port, serve_address) = match &mutual {
        Some(mutual) if mutual.advertise.is_some() => (None, mutual.advertise.clone()),
        Some(mutual) => (Some(mutual.port), None),
        None => (None, None),
    };
    let (response, seen) = remote::call(
        &identity,
        &address,
        pinned,
        &Request::Hello {
            name: remote::hostname(),
            serve_port,
            serve_address,
        },
    )?;
    // The host's own name, unless the caller chose an alias.
    let name = match (name, response.host.as_deref()) {
        (Some(alias), _) => alias.to_owned(),
        (None, Some(announced)) => announced.to_owned(),
        (None, None) => return Err("the host did not announce a name; pass --as <name>".to_owned()),
    };

    // Verify before trusting anything: nothing is saved until the host's
    // pairing code matches the one computed here.
    let next_step = match (response.result, response.error) {
        (Some(result), _) => {
            format!(
                " Already paired ({}).",
                result["role"].as_str().unwrap_or("?")
            )
        }
        (_, Some(error)) if error.kind == "pairing-required" => {
            let expected = pairing_code(&seen, &identity.fingerprint);
            let code = error.code.unwrap_or_default();
            if code != expected {
                return Err(format!(
                    "{name} reported pairing code {code} but this machine computed {expected}; \
                     something may be intercepting the connection. Nothing was saved."
                ));
            }
            format!(
                "\nTo finish pairing, on {name} run:\n\n  xlr peers approve {}\n\n\
                 and check that it shows code {code} for {} ({}).",
                code.replace(' ', ""),
                remote::hostname(),
                identity.fingerprint.short()
            )
        }
        (_, Some(error)) => return Err(error.message),
        _ => return Err("empty response".to_owned()),
    };

    Hosts::update(home, |hosts| {
        if hosts.hosts.contains_key(&name) {
            return Err(format!(
                "host `{name}` already exists; remove it first with `xlr hosts remove {name}`"
            ));
        }
        hosts.hosts.insert(
            name.clone(),
            Host {
                address: address.clone(),
                fingerprint: seen.to_string(),
            },
        );
        Ok(())
    })?;
    let mut message = format!("Pinned {name} at {address} as {}.", seen.short());
    if let Some(mutual) = mutual {
        let grant = mutual.grant;
        Peers::update(home, |peers| {
            peers.approved.insert(
                seen.to_string(),
                Peer {
                    name: name.clone(),
                    role: grant,
                },
            );
            peers.pending.remove(seen.as_str());
            Ok(())
        })?;
        message.push_str(&format!(
            " It may {} this machine ({}).",
            match grant {
                Role::Read => "read",
                Role::Control => "control",
            },
            format!("{grant:?}").to_lowercase()
        ));
    }
    message.push_str(&next_step);
    Ok(message)
}

pub fn set_host_address(home: &Path, name: &str, address: &str) -> Result<String, String> {
    let validated = remote::validate_address(address, remote::DEFAULT_PORT)?;
    let previous = Hosts::update(home, |hosts| hosts.set_address(name, validated.clone()))?;
    Ok(format!(
        "Updated {name} address: {previous} -> {validated}."
    ))
}

pub fn remove_host(home: &Path, name: &str) -> Result<String, String> {
    Hosts::update(home, |hosts| {
        hosts
            .hosts
            .remove(name)
            .ok_or_else(|| format!("no host named `{name}`"))?;
        Ok(())
    })?;
    Ok(format!("Removed {name}."))
}

pub fn list_peers_data(home: &Path) -> Result<PeersList, String> {
    let peers = Peers::load(home)?;
    let approved = peers
        .approved
        .into_iter()
        .map(|(fingerprint, peer)| {
            let short = Fingerprint::parse(&fingerprint)
                .map_or_else(|_| fingerprint.clone(), |f| f.short());
            ApprovedPeer {
                name: peer.name,
                fingerprint,
                short,
                role: peer.role,
            }
        })
        .collect();
    let pending = peers
        .pending
        .into_iter()
        .map(|(fingerprint, pending)| {
            let short = Fingerprint::parse(&fingerprint)
                .map_or_else(|_| fingerprint.clone(), |f| f.short());
            PendingPeer {
                name: pending.name,
                fingerprint,
                short,
                code: pending.code,
                address: pending.address,
                requested_at: pending.requested_at,
            }
        })
        .collect();
    Ok(PeersList { approved, pending })
}

pub fn render_peers(list: &PeersList, ui: Palette) -> String {
    if list.approved.is_empty() && list.pending.is_empty() {
        return ui.dim("No peers. Another machine can request access with `xlr pair <address>`.");
    }
    let name_width = list
        .approved
        .iter()
        .map(|p| p.name.chars().count())
        .chain(list.pending.iter().map(|p| p.name.chars().count()))
        .max()
        .unwrap_or(0);
    let mut lines = Vec::new();
    for peer in &list.approved {
        let name_col =
            Palette::pad_right(&ui.bold(&peer.name), peer.name.chars().count(), name_width);
        let role = match peer.role {
            Role::Read => ui.cyan("read"),
            Role::Control => ui.magenta("control"),
        };
        lines.push(format!(
            "{}  {name_col}  {}  {role}",
            ui.green("●"),
            ui.dim(&peer.short)
        ));
    }
    for pending in &list.pending {
        let name_col = Palette::pad_right(
            &ui.bold(&pending.name),
            pending.name.chars().count(),
            name_width,
        );
        lines.push(format!(
            "{}  {name_col}  {}  {}  {}",
            ui.yellow("◐"),
            ui.dim(&pending.short),
            ui.yellow(&format!("pending ({})", pending.code)),
            ui.dim(&format!(
                "approve: `xlr peers approve {}`",
                pending.code.replace(' ', "")
            ))
        ));
    }
    lines.join("\n")
}

pub fn approve(home: &Path, selector: &str, role: Role) -> Result<String, String> {
    let (fingerprint, pending) = Peers::update(home, |peers| peers.approve(selector, role))?;
    let short =
        Fingerprint::parse(&fingerprint).map_or_else(|_| fingerprint.clone(), |f| f.short());
    let name = &pending.name;
    let mut message = format!(
        "Approved {name} ({short}) as {}.",
        format!("{role:?}").to_lowercase()
    );
    // A mutual request (from `xlr pair`): read the requester back.
    if let Some(address) = pending.address {
        let added = Hosts::update(home, |hosts| match hosts.hosts.get(name) {
            Some(host) if host.fingerprint != fingerprint => Ok(false),
            _ => {
                hosts.hosts.insert(
                    name.clone(),
                    Host {
                        address: address.clone(),
                        fingerprint: fingerprint.clone(),
                    },
                );
                Ok(true)
            }
        })?;
        if added {
            message.push_str(&format!(
                " Added {name} at {address} as a host: {} ⇄ {name} paired.",
                remote::hostname()
            ));
        } else {
            message.push_str(&format!(
                " A different host is already named {name} here, so it was not added back; \
                 remove it and run `xlr hosts add {address} --as {name}` to read it."
            ));
        }
    }
    Ok(message)
}

pub fn set_peer_role(home: &Path, selector: &str, role: Role) -> Result<String, String> {
    let (fingerprint, peer) = Peers::update(home, |peers| peers.set_role(selector, role))?;
    let short =
        Fingerprint::parse(&fingerprint).map_or_else(|_| fingerprint.clone(), |f| f.short());
    Ok(format!(
        "Updated {} ({short}) to {}.",
        peer.name,
        format!("{role:?}").to_lowercase()
    ))
}

pub fn remove_peer(home: &Path, selector: &str) -> Result<String, String> {
    let (_, peer) = Peers::update(home, |peers| peers.remove(selector))?;
    Ok(format!("Removed {}.", peer.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};

    #[test]
    fn one_approval_pairs_both_directions() {
        let base = std::env::temp_dir().join(format!("xlr-pair-test-{}", std::process::id()));
        let (host_home, client_home) = (base.join("host"), base.join("client"));
        let host_identity = Identity::load_or_create(&host_home).unwrap();
        let host_fingerprint = host_identity.fingerprint.clone();
        let client_fingerprint = Identity::load_or_create(&client_home).unwrap().fingerprint;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let serve_home = host_home.clone();
        thread::spawn(move || {
            remote::serve_listener(
                listener,
                remote::Server {
                    home: serve_home,
                    identity: host_identity,
                    status: Box::new(|| Ok(serde_json::json!({}))),
                    control: None,
                },
            )
        });

        let message = pair(
            &client_home,
            None,
            &address,
            None,
            9999,
            Some("desktop.taildc0632.ts.net"),
            Role::Read,
        )
        .unwrap();
        assert!(message.contains("xlr peers approve"), "{message}");
        // Named after what the host announced, since no alias was given.
        let client_hosts = Hosts::load(&client_home).unwrap();
        assert_eq!(client_hosts.hosts.len(), 1);
        let host_name = client_hosts.hosts.keys().next().unwrap().clone();
        assert_eq!(host_name, crate::config::host_name());

        // Before approval: the client already trusts the host, not vice versa.
        let client_peers = Peers::load(&client_home).unwrap();
        assert_eq!(client_peers.role(&host_fingerprint), Some(Role::Read));
        assert_eq!(
            Peers::load(&host_home).unwrap().role(&client_fingerprint),
            None
        );

        let code = pairing_code(&host_fingerprint, &client_fingerprint);
        let approved = approve(&host_home, &code, Role::Read).unwrap();
        assert!(approved.contains("paired"), "{approved}");

        assert_eq!(
            Peers::load(&host_home).unwrap().role(&client_fingerprint),
            Some(Role::Read)
        );
        let host_hosts = Hosts::load(&host_home).unwrap();
        let (_, back) = host_hosts.hosts.iter().next().expect("client added back");
        assert_eq!(back.address, "desktop.taildc0632.ts.net:9999");
        assert_eq!(back.fingerprint, client_fingerprint.to_string());

        // Host address update preserves pinned fingerprint.
        let updated = set_host_address(&client_home, &host_name, "mac-mini.local").unwrap();
        assert!(updated.contains("mac-mini.local:7373"), "{updated}");
        let refreshed = Hosts::load(&client_home).unwrap();
        assert_eq!(refreshed.hosts[&host_name].address, "mac-mini.local:7373");
        assert_eq!(
            refreshed.hosts[&host_name].fingerprint,
            host_fingerprint.to_string()
        );

        // Peer role can be promoted without re-pairing.
        let promoted =
            set_peer_role(&host_home, &client_fingerprint.as_str()[..8], Role::Control).unwrap();
        assert!(promoted.contains("control"), "{promoted}");
        assert_eq!(
            Peers::load(&host_home).unwrap().role(&client_fingerprint),
            Some(Role::Control)
        );

        std::fs::remove_dir_all(base).unwrap();
    }
}
