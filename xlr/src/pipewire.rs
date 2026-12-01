//! PipeWire backend: the desktop audio graph, read-only.

use crate::ui::Palette;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use xlr_pipewire::{Direction, PipewireError};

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
