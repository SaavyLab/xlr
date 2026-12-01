//! Host-side and remote control execution: routing, PipeWire defaults, and
//! journaled undo.

use crate::{
    config::Config,
    dante::Options,
    identity::{Fingerprint, Identity},
    journal::{self, Change, Entry, SourceRef},
    pipewire::{self, DefaultOutcome},
    remote::{self, Request},
    route,
    trust::Hosts,
    ui::Palette,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::path::Path;

#[derive(Deserialize, Serialize)]
pub struct UndoOutcome {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
    pub dry_run: bool,
    pub reverted: bool,
    pub ok: bool,
    pub detail: String,
}

impl UndoOutcome {
    pub fn render_styled(&self, ui: Palette) -> String {
        let Some(id) = self.entry_id else {
            return ui.dim("· nothing to undo");
        };
        if self.dry_run {
            return format!(
                "{} would undo {}  {}",
                ui.yellow("! dry-run"),
                ui.dim(&format!("#{id}")),
                self.detail
            );
        }
        if self.ok {
            format!(
                "{} {}  {}",
                ui.green("✓ undone"),
                ui.dim(&format!("#{id}")),
                self.detail
            )
        } else {
            format!(
                "{} {}  {}",
                ui.bold_red("✗ undo failed"),
                ui.dim(&format!("#{id}")),
                self.detail
            )
        }
    }
}

/// Runs a Dante route locally and records confirmed writes in the journal.
pub fn route_local(
    options: &Options,
    config: &Config,
    home: Option<&Path>,
    actor: &str,
    receiver: &str,
    source: Option<&str>,
    dry_run: bool,
) -> Result<route::Outcome, String> {
    let outcome = route::run(options, config, receiver, source, dry_run)
        .map_err(|error| error.to_string())?;
    if !dry_run
        && outcome.wrote
        && outcome.ok
        && let Some(home) = home
    {
        let _ = journal::record(
            home,
            actor,
            Change::DanteRoute {
                device: outcome.device.clone(),
                receiver_channel: outcome.receiver.channel,
                receiver_name: outcome.receiver.name.clone(),
                before: outcome.before.as_ref().map(|src| SourceRef {
                    device: src.device.clone(),
                    channel: src.channel.clone(),
                }),
                after: outcome.after.as_ref().map(|src| SourceRef {
                    device: src.device.clone(),
                    channel: src.channel.clone(),
                }),
            },
        );
    }
    Ok(outcome)
}

/// Sets the local PipeWire default sink/source and journals confirmed writes.
pub fn pipewire_default_local(
    config: &Config,
    home: Option<&Path>,
    actor: &str,
    target: &str,
    dry_run: bool,
) -> Result<DefaultOutcome, String> {
    let outcome = pipewire::set_default(config, target, dry_run)?;
    if !dry_run
        && outcome.wrote
        && outcome.ok
        && let Some(home) = home
    {
        let _ = journal::record(
            home,
            actor,
            Change::PipewireDefault {
                direction: outcome.direction.clone(),
                before: outcome.before.clone(),
                after: outcome
                    .after
                    .clone()
                    .unwrap_or_else(|| outcome.requested.clone()),
            },
        );
    }
    Ok(outcome)
}

/// Reverts the most recent unreverted journal entry on this host.
pub fn undo_local(
    options: &Options,
    config: &Config,
    home: &Path,
    dry_run: bool,
) -> Result<UndoOutcome, String> {
    let Some(entry) = journal::latest_unreverted(home)? else {
        return Ok(UndoOutcome {
            entry_id: None,
            change: None,
            dry_run,
            reverted: false,
            ok: true,
            detail: "nothing to undo".to_owned(),
        });
    };
    revert_entry(options, config, home, entry, dry_run)
}

fn revert_entry(
    options: &Options,
    config: &Config,
    home: &Path,
    entry: Entry,
    dry_run: bool,
) -> Result<UndoOutcome, String> {
    match &entry.change {
        Change::DanteRoute {
            device,
            receiver_channel,
            receiver_name,
            before,
            ..
        } => {
            let rx_addr = format!("dante/{device}/rx/{receiver_channel}");
            let restore_src = before
                .as_ref()
                .map(|src| format!("dante/{}/tx/{}", src.device, src.channel));
            let outcome = route::run(options, config, &rx_addr, restore_src.as_deref(), dry_run)
                .map_err(|error| error.to_string())?;
            let rx_label = receiver_name.as_deref().map_or_else(
                || format!("rx {receiver_channel}@{device}"),
                |n| format!("{n}@{device}"),
            );
            let target_label = before.as_ref().map_or_else(
                || "(nothing)".to_owned(),
                |src| format!("{}@{}", src.channel, src.device),
            );
            if !dry_run && outcome.ok {
                journal::mark_reverted(home, entry.id)?;
            }
            Ok(UndoOutcome {
                entry_id: Some(entry.id),
                change: Some(entry.change),
                dry_run,
                reverted: !dry_run && outcome.ok,
                ok: outcome.ok,
                detail: format!("route {rx_label} ← {target_label}"),
            })
        }
        Change::PipewireDefault {
            direction, before, ..
        } => {
            let Some(previous) = before else {
                return Err(format!(
                    "journal entry #{} has no previous default {direction} to restore",
                    entry.id
                ));
            };
            let target = format!("pipewire/{direction}/{previous}");
            let outcome = pipewire::set_default(config, &target, dry_run)?;
            if !dry_run && outcome.ok {
                journal::mark_reverted(home, entry.id)?;
            }
            let detail = format!("default {direction} → {previous}");
            Ok(UndoOutcome {
                entry_id: Some(entry.id),
                change: Some(entry.change),
                dry_run,
                reverted: !dry_run && outcome.ok,
                ok: outcome.ok,
                detail,
            })
        }
    }
}

/// Dispatches an authenticated `Role::Control` request inside `xlr serve`.
pub fn serve_control(
    options: &Options,
    home: &Path,
    request: &Request,
    actor: &str,
) -> Result<Value, String> {
    let config = Config::load()?;
    match request {
        Request::Route {
            receiver,
            source,
            dry_run,
        } => {
            let outcome = route_local(
                options,
                &config,
                Some(home),
                actor,
                receiver,
                source.as_deref(),
                *dry_run,
            )?;
            serde_json::to_value(outcome).map_err(|error| error.to_string())
        }
        Request::PipewireDefault { target, dry_run } => {
            let outcome = pipewire_default_local(&config, Some(home), actor, target, *dry_run)?;
            serde_json::to_value(outcome).map_err(|error| error.to_string())
        }
        Request::Undo { dry_run } => {
            let outcome = undo_local(options, &config, home, *dry_run)?;
            serde_json::to_value(outcome).map_err(|error| error.to_string())
        }
        Request::Hello { .. } | Request::Status => {
            Err("unexpected non-control request in control handler".to_owned())
        }
    }
}

/// Sends a control request to a named paired host in `hosts.toml`.
pub fn call_remote<T: DeserializeOwned>(
    home: &Path,
    host_name: &str,
    request: &Request,
) -> Result<T, String> {
    let hosts = Hosts::load(home)?;
    let host = hosts
        .hosts
        .get(host_name)
        .ok_or_else(|| format!("no paired host named `{host_name}`; see `xlr hosts`"))?;
    let pinned = Fingerprint::parse(&host.fingerprint)?;
    let identity = Identity::load_or_create(home)?;
    let (response, _) = remote::call(&identity, &host.address, Some(pinned), request)?;
    if let Some(error) = response.error {
        return Err(format!("{host_name}: {}", error.message));
    }
    serde_json::from_value(response.result.unwrap_or_default())
        .map_err(|error| format!("{host_name}: unexpected response shape: {error}"))
}
