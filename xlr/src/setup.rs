//! The whole setup: every backend's view in one report.

use crate::{
    address::Address,
    config::{Config, HostIntent},
    dante::{self, DanteStatus},
    focusrite::{self, FocusriteStatus},
    pipewire::{self, PipewireStatus},
    ui::{Palette, StatusKind},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt::Write as _};

#[derive(Deserialize, Serialize)]
pub struct Setup {
    /// Dante devices attached to this host: those declared in `[host] owns`,
    /// plus any (such as Dante Via) at this host's own address.
    #[serde(default)]
    pub owned_dante: Vec<String>,
    /// Configured names, notes, expectations, and guardrails on this host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub intent: Vec<HostIntent>,
    pub dante: DanteStatus,
    pub focusrite: FocusriteStatus,
    pub pipewire: PipewireStatus,
}

pub fn read(options: &dante::Options, config: &Config) -> Setup {
    let dante = dante::status(options);
    let mut owned_dante = config.owned_dante.clone();
    for device in &dante.devices {
        let at_this_host = device
            .address
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|address| address.ip() == std::net::IpAddr::V4(options.interface));
        if at_this_host && !owned_dante.contains(&device.name) {
            owned_dante.push(device.name.clone());
        }
    }
    let mut setup = Setup {
        owned_dante,
        intent: config.host_intent(),
        dante,
        focusrite: focusrite::status(options.timeout),
        pipewire: pipewire::status(),
    };
    setup.annotate(config);
    setup
}

impl Setup {
    /// Attaches your names to everything they refer to.
    fn annotate(&mut self, config: &Config) {
        for output in &mut self.pipewire.outputs {
            output.names = config.names_for(&Address::PipewireSink {
                node: output.node.clone(),
            });
        }
        for input in &mut self.pipewire.inputs {
            input.names = config.names_for(&Address::PipewireSource {
                node: input.node.clone(),
            });
        }
        for device in &mut self.dante.devices {
            for tx in &mut device.transmitters {
                tx.names = config.names_for(&Address::DanteTx {
                    device: device.name.clone(),
                    channel: tx.name.clone(),
                });
            }
            for rx in &mut device.receivers {
                rx.names = receiver_addresses(&device.name, rx.channel, rx.name.as_deref())
                    .iter()
                    .flat_map(|address| config.names_for(address))
                    .collect();
                if let Some(source) = &mut rx.source {
                    source.names = config.names_for(&Address::DanteTx {
                        device: source.device.clone(),
                        channel: source.channel.clone(),
                    });
                }
            }
        }
        for device in &mut self.focusrite.devices {
            let id = device.identity.id.clone();
            if let Some(monitor) = &mut device.monitor {
                monitor.names = config.names_for(&Address::FocusriteMonitor { device: id.clone() });
            }
            for input in &mut device.inputs {
                input.names = config.names_for(&Address::FocusriteInput {
                    device: id.clone(),
                    input: input.input,
                });
            }
        }
    }

    /// Every address that currently exists, and every device segment whose
    /// backend could not be read (so its addresses cannot be checked).
    pub fn addresses(&self) -> (BTreeSet<Address>, BTreeSet<String>) {
        let mut live = BTreeSet::new();
        let mut unverified = BTreeSet::new();
        for device in &self.dante.devices {
            if device.error.is_some() {
                unverified.insert(format!("dante/{}", device.name));
            }
            for tx in &device.transmitters {
                live.insert(Address::DanteTx {
                    device: device.name.clone(),
                    channel: tx.name.clone(),
                });
            }
            for rx in &device.receivers {
                live.extend(receiver_addresses(
                    &device.name,
                    rx.channel,
                    rx.name.as_deref(),
                ));
            }
        }
        for device in &self.focusrite.devices {
            let id = device.identity.id.clone();
            if device.error.is_some() || device.unavailable.is_some() {
                unverified.insert(format!("focusrite/{id}"));
            }
            if device.monitor.is_some() {
                live.insert(Address::FocusriteMonitor { device: id.clone() });
            }
            for input in &device.inputs {
                live.insert(Address::FocusriteInput {
                    device: id.clone(),
                    input: input.input,
                });
            }
        }
        if self.pipewire.unavailable.is_some() || self.pipewire.error.is_some() {
            unverified.insert("pipewire/sink".to_owned());
            unverified.insert("pipewire/source".to_owned());
        }
        live.extend(
            self.pipewire
                .outputs
                .iter()
                .map(|output| Address::PipewireSink {
                    node: output.node.clone(),
                }),
        );
        live.extend(
            self.pipewire
                .inputs
                .iter()
                .map(|input| Address::PipewireSource {
                    node: input.node.clone(),
                }),
        );
        (live, unverified)
    }
}

/// A receiver is addressable by its name and by its number.
fn receiver_addresses(device: &str, channel: u16, name: Option<&str>) -> Vec<Address> {
    let mut addresses = vec![Address::DanteRx {
        device: device.to_owned(),
        channel: channel.to_string(),
    }];
    if let Some(name) = name {
        addresses.push(Address::DanteRx {
            device: device.to_owned(),
            channel: name.to_owned(),
        });
    }
    addresses
}

/// One configured name and whether it matches live hardware.
#[derive(Serialize)]
pub struct NameCheck {
    pub name: String,
    pub address: String,
    /// `found`, `missing`, or `unverified` (its device could not be read).
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid: Vec<String>,
}

pub fn check_names(config: &Config, setup: &Setup) -> Vec<NameCheck> {
    let (live, unverified) = setup.addresses();
    config
        .names
        .iter()
        .map(|(name, address)| {
            let text = address.to_string();
            let device_prefix: String = text.splitn(3, '/').take(2).collect::<Vec<_>>().join("/");
            let state = if live.contains(address) {
                "found"
            } else if unverified.contains(&device_prefix) {
                "unverified"
            } else {
                "missing"
            };
            let item = config.items.get(name);
            NameCheck {
                name: name.clone(),
                address: text,
                state,
                note: item.and_then(|item| item.note.clone()),
                locked: item.is_some_and(|item| item.locked),
                forbid: item.map_or_else(Vec::new, |item| item.forbid.clone()),
            }
        })
        .collect()
}

pub fn render_names(checks: &[NameCheck], config: &Config, ui: Palette) -> String {
    if checks.is_empty() {
        return format!(
            "{}\n",
            ui.dim(&format!(
                "No names defined. Add a [names] table to {}; see `xlr names --help`.",
                config.path.as_deref().map_or_else(
                    || "~/.config/xlr/xlr.toml".to_owned(),
                    |path| path.display().to_string()
                )
            ))
        );
    }
    let name_width = checks
        .iter()
        .map(|check| check.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for check in checks {
        let badge = match check.state {
            "found" => ui.status_badge(StatusKind::Ok, "found", 12),
            "missing" => ui.status_badge(StatusKind::Err, "missing", 12),
            _ => ui.status_badge(StatusKind::Warn, "unverified", 12),
        };
        let name_col = Palette::pad_right(
            &ui.cyan(&check.name),
            check.name.chars().count(),
            name_width,
        );
        let mut extras = Vec::new();
        if check.locked {
            extras.push(ui.magenta("locked"));
        }
        if !check.forbid.is_empty() {
            extras.push(ui.yellow(&format!("forbid: {}", check.forbid.join(", "))));
        }
        if let Some(note) = &check.note {
            extras.push(ui.dim(&format!("({note})")));
        }
        let suffix = if extras.is_empty() {
            String::new()
        } else {
            format!("  {}", extras.join("  "))
        };
        let _ = writeln!(
            out,
            "{badge}  {name_col}  {}{suffix}",
            ui.dim(&check.address)
        );
    }
    out
}
