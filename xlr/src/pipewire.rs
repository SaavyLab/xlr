//! PipeWire backend: the desktop audio graph, read-only.

use crate::{address::Address, config::Config, ui::Palette};
use serde::{Deserialize, Serialize};
use std::{fmt::Write as _, thread, time::Duration};
use xlr_pipewire::{Direction, PipewireError};

const READ_BACK_ATTEMPTS: u32 = 5;
const READ_BACK_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Deserialize, Serialize)]
pub struct DefaultOutcome {
    pub direction: String,
    pub before: Option<String>,
    pub requested: String,
    pub after: Option<String>,
    pub wrote: bool,
    pub dry_run: bool,
    pub write_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restored: Option<bool>,
    pub ok: bool,
}

#[derive(Deserialize, Serialize)]
pub struct PipewireStatus {
    pub outputs: Vec<Endpoint>,
    pub inputs: Vec<Endpoint>,
    /// Streams that are not linked to any output or input.
    pub unlinked_streams: Vec<String>,
    /// Why the graph was not read, when that is expected (no PipeWire here).
    pub unavailable: Option<String>,
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Endpoint {
    /// The stable node name, used in `pipewire/sink/<node>` addresses.
    pub node: String,
    pub description: Option<String>,
    pub device: Option<String>,
    pub state: Option<String>,
    pub default: bool,
    /// Applications playing to (outputs) or recording from (inputs) it.
    pub streams: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

pub fn status() -> PipewireStatus {
    let mut status = PipewireStatus {
        outputs: Vec::new(),
        inputs: Vec::new(),
        unlinked_streams: Vec::new(),
        unavailable: None,
        error: None,
    };
    let graph = match xlr_pipewire::read() {
        Ok(graph) => graph,
        Err(PipewireError::NotInstalled) => {
            status.unavailable = Some("PipeWire is not installed on this host".to_owned());
            return status;
        }
        Err(error) => {
            status.error = Some(error.to_string());
            return status;
        }
    };
    let label = |stream: &xlr_pipewire::Stream| {
        stream
            .application
            .clone()
            .or_else(|| stream.node_name.clone())
            .unwrap_or_else(|| format!("stream {}", stream.id))
    };
    for endpoint in &graph.endpoints {
        let view = Endpoint {
            node: endpoint.name.clone(),
            description: endpoint.description.clone(),
            device: endpoint.device.clone(),
            state: endpoint.state.clone(),
            default: endpoint.is_default,
            streams: graph
                .streams
                .iter()
                .filter(|stream| stream.endpoints.contains(&endpoint.name))
                .map(label)
                .collect(),
            names: Vec::new(),
        };
        match endpoint.direction {
            Direction::Sink => status.outputs.push(view),
            Direction::Source => status.inputs.push(view),
        }
    }
    status.unlinked_streams = graph
        .streams
        .iter()
        .filter(|stream| stream.endpoints.is_empty())
        .map(label)
        .collect();
    status
}

impl PipewireStatus {
    pub fn has_errors(&self) -> bool {
        self.error.is_some()
    }

    pub fn render_styled(&self, ui: Palette) -> String {
        if let Some(reason) = &self.unavailable {
            return format!("  {}\n", ui.yellow(&format!("! unavailable: {reason}")));
        }
        if let Some(error) = &self.error {
            return format!("  {}\n", ui.bold_red(&format!("✗ error: {error}")));
        }
        let mut out = String::new();
        for (heading, endpoints, arrow) in [
            ("outputs", &self.outputs, "←"),
            ("inputs", &self.inputs, "→"),
        ] {
            let _ = writeln!(out, "  {}", ui.dim(heading));
            if endpoints.is_empty() {
                let _ = writeln!(out, "    {}", ui.dim("(none)"));
                continue;
            }
            for endpoint in endpoints {
                let state = endpoint.state.as_deref().unwrap_or("?");
                let marker = match (endpoint.default, state) {
                    (true, "running") => ui.green("●"),
                    (true, _) => ui.yellow("●"),
                    (false, "running") => ui.green("○"),
                    (false, _) => ui.dim("○"),
                };
                let label = endpoint.description.as_deref().unwrap_or(&endpoint.node);
                let label_styled = if endpoint.default {
                    ui.bold(label)
                } else {
                    label.to_owned()
                };
                let state_styled = match state {
                    "running" => ui.green(state),
                    "idle" => ui.dim(state),
                    "suspended" => ui.dim(state),
                    other => ui.yellow(other),
                };
                let (tag_str, _) = ui.tags(&endpoint.names);
                let tag_suffix = if tag_str.is_empty() {
                    String::new()
                } else {
                    format!("  {tag_str}")
                };
                let _ = writeln!(
                    out,
                    "    {marker} {label_styled}  {state_styled}{tag_suffix}",
                );
                if !endpoint.streams.is_empty() {
                    let _ = writeln!(
                        out,
                        "        {} {}",
                        ui.cyan(arrow),
                        endpoint.streams.join(", ")
                    );
                }
            }
        }
        if !self.unlinked_streams.is_empty() {
            let _ = writeln!(
                out,
                "  {} {}",
                ui.yellow("! unlinked streams:"),
                self.unlinked_streams.join(", ")
            );
        }
        out
    }
}

/// Sets the default PipeWire sink or source, with guardrail check, read-back
/// verification, and restore-on-failure.
pub fn set_default(config: &Config, target: &str, dry_run: bool) -> Result<DefaultOutcome, String> {
    let graph = xlr_pipewire::read().map_err(|error| error.to_string())?;
    let (direction, node_name, address) = resolve_endpoint(config, &graph, target)?;
    let endpoint = graph
        .endpoints
        .iter()
        .find(|ep| ep.direction == direction && ep.name == node_name)
        .ok_or_else(|| {
            format!(
                "PipeWire {} `{node_name}` not found",
                direction_label(direction)
            )
        })?;
    let before_ep = graph
        .endpoints
        .iter()
        .find(|ep| ep.direction == direction && ep.is_default);
    let before = before_ep.map(|ep| ep.name.clone());
    let before_id = before_ep.map(|ep| ep.id);

    let mut outcome = DefaultOutcome {
        direction: direction_label(direction).to_owned(),
        before: before.clone(),
        requested: node_name.clone(),
        after: before.clone(),
        wrote: false,
        dry_run,
        write_error: None,
        restored: None,
        ok: true,
    };
    if before.as_deref() == Some(node_name.as_str()) {
        return Ok(outcome);
    }
    config.check_guardrails(&address, None)?;
    if let Some(prev) = &before {
        let prev_addr = match direction {
            Direction::Sink => Address::PipewireSink { node: prev.clone() },
            Direction::Source => Address::PipewireSource { node: prev.clone() },
        };
        config.check_guardrails(&prev_addr, None)?;
    }
    if dry_run {
        return Ok(outcome);
    }

    let write_res = xlr_pipewire::set_default(endpoint.id);
    outcome.wrote = true;
    outcome.write_error = write_res.err().map(|error| error.to_string());

    outcome.after = read_back_default(direction, &node_name)?;
    outcome.ok = outcome.after.as_deref() == Some(node_name.as_str());
    if !outcome.ok && outcome.after != before {
        if let Some(prev_id) = before_id {
            let _ = xlr_pipewire::set_default(prev_id);
            if let Some(prev_name) = &before
                && let Ok(restored_now) = read_back_default(direction, prev_name)
            {
                outcome.restored = Some(restored_now.as_deref() == Some(prev_name.as_str()));
                outcome.after = restored_now;
            } else {
                outcome.restored = Some(false);
            }
        } else {
            outcome.restored = Some(false);
        }
    }
    Ok(outcome)
}

fn read_back_default(direction: Direction, expected: &str) -> Result<Option<String>, String> {
    let mut current = None;
    for attempt in 0..READ_BACK_ATTEMPTS {
        if attempt > 0 {
            thread::sleep(READ_BACK_INTERVAL);
        }
        let graph = xlr_pipewire::read().map_err(|error| error.to_string())?;
        current = graph
            .endpoints
            .into_iter()
            .find(|ep| ep.direction == direction && ep.is_default)
            .map(|ep| ep.name);
        if current.as_deref() == Some(expected) {
            break;
        }
    }
    Ok(current)
}

fn resolve_endpoint(
    config: &Config,
    graph: &xlr_pipewire::Graph,
    target: &str,
) -> Result<(Direction, String, Address), String> {
    let address = match config.names.get(target) {
        Some(address) => Some(address.clone()),
        None if target.starts_with("pipewire/") => Some(config.parse_address(target)?),
        None => None,
    };
    if let Some(address) = address {
        return match address {
            Address::PipewireSink { ref node } => Ok((Direction::Sink, node.clone(), address)),
            Address::PipewireSource { ref node } => Ok((Direction::Source, node.clone(), address)),
            other => Err(format!(
                "`{target}` is {other}, which is not a PipeWire sink or source"
            )),
        };
    }
    let matches: Vec<&xlr_pipewire::Endpoint> = graph
        .endpoints
        .iter()
        .filter(|ep| ep.name == target)
        .collect();
    match matches.as_slice() {
        [ep] => {
            let addr = match ep.direction {
                Direction::Sink => Address::PipewireSink {
                    node: ep.name.clone(),
                },
                Direction::Source => Address::PipewireSource {
                    node: ep.name.clone(),
                },
            };
            Ok((ep.direction, ep.name.clone(), addr))
        }
        [] => Err(format!(
            "`{target}` is not a configured PipeWire name or active node"
        )),
        _ => Err(format!(
            "`{target}` matches both a sink and a source; use `pipewire/sink/{target}` or `pipewire/source/{target}`"
        )),
    }
}

fn direction_label(direction: Direction) -> &'static str {
    match direction {
        Direction::Sink => "sink",
        Direction::Source => "source",
    }
}

impl DefaultOutcome {
    pub fn render_styled(&self, ui: Palette) -> String {
        let before = self.before.as_deref().unwrap_or("(none)");
        if self.before.as_deref() == Some(self.requested.as_str()) {
            return format!(
                "{} default {} is already {}",
                ui.dim("· unchanged"),
                self.direction,
                ui.bold(&self.requested)
            );
        }
        if self.dry_run {
            return format!(
                "{} default {}  {} {} {}",
                ui.yellow("! dry-run"),
                self.direction,
                ui.dim(before),
                ui.cyan("→"),
                ui.bold(&self.requested)
            );
        }
        let mut line = if self.ok {
            format!(
                "{} default {} {} {} {}",
                ui.green("✓ updated"),
                self.direction,
                ui.cyan("→"),
                ui.bold(self.after.as_deref().unwrap_or(&self.requested)),
                ui.dim(&format!("(was {before})"))
            )
        } else {
            format!(
                "{} default {}: requested {}, PipeWire reports {}",
                ui.bold_red("✗ not confirmed"),
                self.direction,
                self.requested,
                self.after.as_deref().unwrap_or("(none)")
            )
        };
        if let Some(error) = &self.write_error {
            line.push_str(&format!(
                "\n  {}",
                ui.red(&format!("write reported: {error}"))
            ));
        }
        if let Some(restored) = self.restored {
            line.push_str(&format!(
                "\n  {}",
                if restored {
                    ui.yellow("previous default restored and verified")
                } else {
                    ui.bold_red(
                        "attempted to restore previous default, but restore did not confirm",
                    )
                }
            ));
        }
        line
    }
}
