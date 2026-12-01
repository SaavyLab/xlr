//! `xlr trace`: follow a signal path across PipeWire, Dante, and Focusrite.

use crate::{
    address::Address,
    config::HostIntent,
    dante::{Device as DanteDevice, Receiver as DanteReceiver},
    pipewire::Endpoint as PwEndpoint,
    studio::{HostStatus, Studio},
    ui::Palette,
};
use serde::Serialize;
use std::fmt::Write as _;

#[derive(Serialize)]
pub struct Trace {
    pub query: String,
    pub resolved: String,
    pub hops: Vec<Hop>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

#[derive(Serialize)]
pub struct Hop {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub address: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

enum Target {
    Address {
        host: Option<String>,
        address: Address,
    },
    Stream {
        host: String,
        stream: String,
        is_sink: bool,
        endpoint: Option<String>,
    },
}

pub fn run(studio: &Studio, query: &str) -> Result<Trace, String> {
    let target = resolve_target(studio, query)?;
    let mut trace = Trace {
        query: query.to_owned(),
        resolved: match &target {
            Target::Address { address, .. } => address.to_string(),
            Target::Stream { host, stream, .. } => format!("pipewire/stream/{stream}@{host}"),
        },
        hops: Vec::new(),
        problems: Vec::new(),
    };

    match target {
        Target::Stream {
            host,
            stream,
            is_sink,
            endpoint,
        } => {
            if let Some(node) = endpoint {
                if is_sink {
                    trace.hops.push(Hop {
                        kind: "pipewire-stream",
                        host: Some(host.clone()),
                        address: format!("pipewire/stream/{stream}"),
                        label: format!("playback stream `{stream}`"),
                        names: vec![],
                        state: "linked".to_owned(),
                        note: None,
                    });
                    trace_pipewire_sink(&mut trace, studio, &host, &node, false);
                } else {
                    trace_pipewire_source(&mut trace, studio, &host, &node, false);
                    trace.hops.push(Hop {
                        kind: "pipewire-stream",
                        host: Some(host),
                        address: format!("pipewire/stream/{stream}"),
                        label: format!("capture stream `{stream}`"),
                        names: vec![],
                        state: "linked".to_owned(),
                        note: None,
                    });
                }
            } else {
                trace.hops.push(Hop {
                    kind: "pipewire-stream",
                    host: Some(host.clone()),
                    address: format!("pipewire/stream/{stream}"),
                    label: format!("stream `{stream}`"),
                    names: vec![],
                    state: "unlinked".to_owned(),
                    note: None,
                });
                trace.problems.push(format!(
                    "stream `{stream}` on {host} is not linked to any PipeWire endpoint"
                ));
            }
        }
        Target::Address { host, address } => match address {
            Address::PipewireSink { node } => {
                let host = host
                    .or_else(|| find_pipewire_host(studio, &node, true))
                    .ok_or_else(|| format!("PipeWire sink `{node}` not found on any host"))?;
                trace_pipewire_sink(&mut trace, studio, &host, &node, true);
            }
            Address::PipewireSource { node } => {
                let host = host
                    .or_else(|| find_pipewire_host(studio, &node, false))
                    .ok_or_else(|| format!("PipeWire source `{node}` not found on any host"))?;
                trace_pipewire_source(&mut trace, studio, &host, &node, true);
            }
            Address::DanteRx { device, channel } => {
                trace_dante_rx(&mut trace, studio, &device, &channel, true);
            }
            Address::DanteTx { device, channel } => {
                trace_dante_tx(&mut trace, studio, &device, &channel, true);
            }
            Address::FocusriteInput { device, input } => {
                let host = host
                    .or_else(|| find_focusrite_host(studio, &device))
                    .ok_or_else(|| format!("Focusrite `{device}` not found on any host"))?;
                trace_focusrite_input(&mut trace, studio, &host, &device, input);
            }
            Address::FocusriteMonitor { device } => {
                let host = host
                    .or_else(|| find_focusrite_host(studio, &device))
                    .ok_or_else(|| format!("Focusrite `{device}` not found on any host"))?;
                trace_focusrite_monitor(&mut trace, studio, &host, &device);
            }
        },
    }

    Ok(trace)
}

fn resolve_target(studio: &Studio, query: &str) -> Result<Target, String> {
    // 1. Exact configured name on any host (prefer local host first because studio.hosts[0] is local).
    for host in &studio.hosts {
        if let Some(intent) = host.intent.iter().find(|intent| intent.name == query) {
            let address = Address::parse(&intent.address, &|_, _| None)?;
            return Ok(Target::Address {
                host: Some(host.name.clone()),
                address,
            });
        }
    }

    // 2. Canonical address.
    if let Ok(address) = Address::parse(query, &|_, _| None) {
        return Ok(Target::Address {
            host: None,
            address,
        });
    }

    // 3. Dante `channel@device`.
    if let Some((channel, device)) = query.rsplit_once('@')
        && !channel.is_empty()
        && !device.is_empty()
        && let Some(dante_dev) = find_dante_device(studio, device)
    {
        if dante_dev.transmitters.iter().any(|tx| tx.name == channel) {
            return Ok(Target::Address {
                host: dante_dev.host.clone(),
                address: Address::DanteTx {
                    device: dante_dev.name.clone(),
                    channel: channel.to_owned(),
                },
            });
        }
        if find_dante_rx(dante_dev, channel).is_some() {
            return Ok(Target::Address {
                host: dante_dev.host.clone(),
                address: Address::DanteRx {
                    device: dante_dev.name.clone(),
                    channel: channel.to_owned(),
                },
            });
        }
    }

    // 4. PipeWire stream name (case-insensitive exact, then substring).
    let needle = query.to_ascii_lowercase();
    for exact in [true, false] {
        for host in &studio.hosts {
            let Some(pw) = &host.pipewire else { continue };
            let matches = |name: &str| {
                if exact {
                    name.eq_ignore_ascii_case(query)
                } else {
                    name.to_ascii_lowercase().contains(&needle)
                }
            };
            for sink in &pw.outputs {
                if let Some(stream) = sink.streams.iter().find(|s| matches(s)) {
                    return Ok(Target::Stream {
                        host: host.name.clone(),
                        stream: stream.clone(),
                        is_sink: true,
                        endpoint: Some(sink.node.clone()),
                    });
                }
            }
            for source in &pw.inputs {
                if let Some(stream) = source.streams.iter().find(|s| matches(s)) {
                    return Ok(Target::Stream {
                        host: host.name.clone(),
                        stream: stream.clone(),
                        is_sink: false,
                        endpoint: Some(source.node.clone()),
                    });
                }
            }
            if let Some(stream) = pw.unlinked_streams.iter().find(|s| matches(s)) {
                return Ok(Target::Stream {
                    host: host.name.clone(),
                    stream: stream.clone(),
                    is_sink: true,
                    endpoint: None,
                });
            }
        }
    }

    Err(format!(
        "could not resolve `{query}` to a known name, address, channel@device, or PipeWire stream"
    ))
}

fn trace_pipewire_sink(
    trace: &mut Trace,
    studio: &Studio,
    host_name: &str,
    node: &str,
    include_streams: bool,
) {
    let Some(host) = find_host(studio, host_name) else {
        trace
            .problems
            .push(format!("host `{host_name}` not present in status"));
        return;
    };
    let Some(endpoint) = host
        .pipewire
        .as_ref()
        .and_then(|pw| pw.outputs.iter().find(|ep| ep.node == node))
    else {
        trace
            .problems
            .push(format!("PipeWire sink `{node}` not found on `{host_name}`"));
        return;
    };
    if include_streams && !endpoint.streams.is_empty() {
        trace.hops.push(Hop {
            kind: "pipewire-streams",
            host: Some(host_name.to_owned()),
            address: format!("pipewire/sink/{node}"),
            label: format!("playback streams: {}", endpoint.streams.join(", ")),
            names: vec![],
            state: "linked".to_owned(),
            note: None,
        });
    }
    let addr = Address::PipewireSink {
        node: node.to_owned(),
    };
    let note = note_for(studio, &addr);
    let state = format!(
        "{}{}",
        endpoint.state.as_deref().unwrap_or("?"),
        if endpoint.default { ", default" } else { "" }
    );
    trace.hops.push(Hop {
        kind: "pipewire-sink",
        host: Some(host_name.to_owned()),
        address: addr.to_string(),
        label: endpoint
            .description
            .clone()
            .unwrap_or_else(|| endpoint.node.clone()),
        names: endpoint.names.clone(),
        state,
        note,
    });
    if let Some(dante_dev) = bridged_dante_device(studio, host_name, endpoint) {
        if let Some(error) = &dante_dev.error {
            trace
                .problems
                .push(format!("Dante device `{}` error: {error}", dante_dev.name));
            return;
        }
        let mut any_subscriber = false;
        for tx in &dante_dev.transmitters {
            let tx_addr = Address::DanteTx {
                device: dante_dev.name.clone(),
                channel: tx.name.clone(),
            };
            trace.hops.push(Hop {
                kind: "dante-tx",
                host: dante_dev.host.clone(),
                address: tx_addr.to_string(),
                label: format!("{}@{}", tx.name, dante_dev.name),
                names: tx.names.clone(),
                state: format!("tx {}", tx.channel),
                note: note_for(studio, &tx_addr),
            });
            for (rx_dev, rx) in find_subscribers(studio, &dante_dev.name, &tx.name) {
                any_subscriber = true;
                let rx_addr = Address::DanteRx {
                    device: rx_dev.name.clone(),
                    channel: rx.name.clone().unwrap_or_else(|| rx.channel.to_string()),
                };
                trace.hops.push(Hop {
                    kind: "dante-rx",
                    host: rx_dev.host.clone(),
                    address: rx_addr.to_string(),
                    label: format!(
                        "{}@{}",
                        rx.name
                            .as_deref()
                            .map_or_else(|| format!("rx {}", rx.channel), str::to_owned),
                        rx_dev.name
                    ),
                    names: rx.names.clone(),
                    state: format!("subscribed ← {}@{}", tx.name, dante_dev.name),
                    note: note_for(studio, &rx_addr),
                });
                if let Some(rx_host) = rx_dev.host.as_deref() {
                    attach_focusrite_context(trace, studio, rx_host, None);
                }
            }
        }
        if !any_subscriber {
            trace.problems.push(format!(
                "no Dante receiver is subscribed to `{}` transmitters",
                dante_dev.name
            ));
        }
    }
}

fn trace_pipewire_source(
    trace: &mut Trace,
    studio: &Studio,
    host_name: &str,
    node: &str,
    include_streams: bool,
) {
    let Some(host) = find_host(studio, host_name) else {
        trace
            .problems
            .push(format!("host `{host_name}` not present in status"));
        return;
    };
    let Some(endpoint) = host
        .pipewire
        .as_ref()
        .and_then(|pw| pw.inputs.iter().find(|ep| ep.node == node))
    else {
        trace.problems.push(format!(
            "PipeWire source `{node}` not found on `{host_name}`"
        ));
        return;
    };
    if let Some(dante_dev) = bridged_dante_device(studio, host_name, endpoint) {
        if let Some(error) = &dante_dev.error {
            trace
                .problems
                .push(format!("Dante device `{}` error: {error}", dante_dev.name));
        } else if dante_dev.receivers.is_empty() {
            trace.problems.push(format!(
                "Dante device `{}` has no receivers",
                dante_dev.name
            ));
        } else {
            for rx in &dante_dev.receivers {
                let channel = rx.name.clone().unwrap_or_else(|| rx.channel.to_string());
                trace_dante_rx(trace, studio, &dante_dev.name, &channel, false);
            }
        }
    }
    let addr = Address::PipewireSource {
        node: node.to_owned(),
    };
    let state = format!(
        "{}{}",
        endpoint.state.as_deref().unwrap_or("?"),
        if endpoint.default { ", default" } else { "" }
    );
    trace.hops.push(Hop {
        kind: "pipewire-source",
        host: Some(host_name.to_owned()),
        address: addr.to_string(),
        label: endpoint
            .description
            .clone()
            .unwrap_or_else(|| endpoint.node.clone()),
        names: endpoint.names.clone(),
        state,
        note: note_for(studio, &addr),
    });
    if include_streams && !endpoint.streams.is_empty() {
        trace.hops.push(Hop {
            kind: "pipewire-streams",
            host: Some(host_name.to_owned()),
            address: format!("pipewire/source/{node}"),
            label: format!("capture streams: {}", endpoint.streams.join(", ")),
            names: vec![],
            state: "linked".to_owned(),
            note: None,
        });
    }
}

fn trace_dante_rx(
    trace: &mut Trace,
    studio: &Studio,
    device_name: &str,
    channel: &str,
    include_downstream_pipewire: bool,
) {
    let Some(device) = find_dante_device(studio, device_name) else {
        trace
            .problems
            .push(format!("Dante device `{device_name}` not found"));
        return;
    };
    if let Some(error) = &device.error {
        trace
            .problems
            .push(format!("Dante device `{}` error: {error}", device.name));
        return;
    }
    let Some(rx) = find_dante_rx(device, channel) else {
        trace.problems.push(format!(
            "Dante receiver `{channel}` not found on `{}`",
            device.name
        ));
        return;
    };
    match &rx.source {
        None => {
            trace.problems.push(format!(
                "Dante receiver {}@{} is unsubscribed",
                rx.name
                    .as_deref()
                    .map_or_else(|| format!("rx {}", rx.channel), str::to_owned),
                device.name
            ));
        }
        Some(source) => {
            if let Some(src_dev) = find_dante_device(studio, &source.device) {
                if let Some(error) = &src_dev.error {
                    trace.problems.push(format!(
                        "source Dante device `{}` error: {error}",
                        src_dev.name
                    ));
                }
                if let Some(src_host) = src_dev.host.as_deref() {
                    attach_focusrite_context(trace, studio, src_host, Some(&source.channel));
                }
                let tx_exists = src_dev
                    .transmitters
                    .iter()
                    .any(|tx| tx.name == source.channel);
                let tx_addr = Address::DanteTx {
                    device: src_dev.name.clone(),
                    channel: source.channel.clone(),
                };
                trace.hops.push(Hop {
                    kind: "dante-tx",
                    host: src_dev.host.clone(),
                    address: tx_addr.to_string(),
                    label: format!("{}@{}", source.channel, src_dev.name),
                    names: source.names.clone(),
                    state: if tx_exists {
                        "transmitting".to_owned()
                    } else {
                        "missing-channel".to_owned()
                    },
                    note: note_for(studio, &tx_addr),
                });
                if !tx_exists && src_dev.error.is_none() {
                    trace.problems.push(format!(
                        "subscribed source `{}@{}` does not exist on `{}`",
                        source.channel, src_dev.name, src_dev.name
                    ));
                }
            } else {
                trace.problems.push(format!(
                    "source Dante device `{}` (subscribed by {}@{}) is not visible on the network",
                    source.device,
                    rx.name
                        .as_deref()
                        .map_or_else(|| format!("rx {}", rx.channel), str::to_owned),
                    device.name
                ));
            }
        }
    }

    let rx_addr = Address::DanteRx {
        device: device.name.clone(),
        channel: rx.name.clone().unwrap_or_else(|| rx.channel.to_string()),
    };
    trace.hops.push(Hop {
        kind: "dante-rx",
        host: device.host.clone(),
        address: rx_addr.to_string(),
        label: format!(
            "{}@{}",
            rx.name
                .as_deref()
                .map_or_else(|| format!("rx {}", rx.channel), str::to_owned),
            device.name
        ),
        names: rx.names.clone(),
        state: match &rx.source {
            Some(source) => format!("subscribed ← {}@{}", source.channel, source.device),
            None => "unsubscribed".to_owned(),
        },
        note: note_for(studio, &rx_addr),
    });

    if include_downstream_pipewire
        && let Some(host_name) = device.host.as_deref()
        && let Some(host) = find_host(studio, host_name)
        && let Some(pw) = &host.pipewire
        && let Some(source_ep) = pw.inputs.iter().find(|ep| is_dante_pipewire_endpoint(ep))
    {
        let pw_addr = Address::PipewireSource {
            node: source_ep.node.clone(),
        };
        trace.hops.push(Hop {
            kind: "pipewire-source",
            host: Some(host_name.to_owned()),
            address: pw_addr.to_string(),
            label: source_ep
                .description
                .clone()
                .unwrap_or_else(|| source_ep.node.clone()),
            names: source_ep.names.clone(),
            state: format!(
                "{}{}",
                source_ep.state.as_deref().unwrap_or("?"),
                if source_ep.default { ", default" } else { "" }
            ),
            note: note_for(studio, &pw_addr),
        });
        if !source_ep.streams.is_empty() {
            trace.hops.push(Hop {
                kind: "pipewire-streams",
                host: Some(host_name.to_owned()),
                address: pw_addr.to_string(),
                label: format!("capture streams: {}", source_ep.streams.join(", ")),
                names: vec![],
                state: "linked".to_owned(),
                note: None,
            });
        }
    }
}

fn trace_dante_tx(
    trace: &mut Trace,
    studio: &Studio,
    device_name: &str,
    channel: &str,
    include_upstream: bool,
) {
    let Some(device) = find_dante_device(studio, device_name) else {
        trace
            .problems
            .push(format!("Dante device `{device_name}` not found"));
        return;
    };
    if let Some(error) = &device.error {
        trace
            .problems
            .push(format!("Dante device `{}` error: {error}", device.name));
        return;
    }
    let Some(tx) = device.transmitters.iter().find(|tx| tx.name == channel) else {
        trace.problems.push(format!(
            "Dante transmitter `{channel}` not found on `{}`",
            device.name
        ));
        return;
    };
    if include_upstream && let Some(host_name) = device.host.as_deref() {
        attach_focusrite_context(trace, studio, host_name, Some(&tx.name));
    }
    let tx_addr = Address::DanteTx {
        device: device.name.clone(),
        channel: tx.name.clone(),
    };
    trace.hops.push(Hop {
        kind: "dante-tx",
        host: device.host.clone(),
        address: tx_addr.to_string(),
        label: format!("{}@{}", tx.name, device.name),
        names: tx.names.clone(),
        state: format!("tx {}", tx.channel),
        note: note_for(studio, &tx_addr),
    });
    let subscribers = find_subscribers(studio, &device.name, &tx.name);
    if subscribers.is_empty() {
        trace.problems.push(format!(
            "no Dante receiver is subscribed to `{}@{}`",
            tx.name, device.name
        ));
        return;
    }
    for (rx_dev, rx) in subscribers {
        let rx_channel = rx.name.clone().unwrap_or_else(|| rx.channel.to_string());
        let rx_addr = Address::DanteRx {
            device: rx_dev.name.clone(),
            channel: rx_channel.clone(),
        };
        trace.hops.push(Hop {
            kind: "dante-rx",
            host: rx_dev.host.clone(),
            address: rx_addr.to_string(),
            label: format!("{}@{}", rx_channel, rx_dev.name),
            names: rx.names.clone(),
            state: format!("subscribed ← {}@{}", tx.name, device.name),
            note: note_for(studio, &rx_addr),
        });
        if let Some(rx_host) = rx_dev.host.as_deref()
            && let Some(host) = find_host(studio, rx_host)
            && let Some(pw) = &host.pipewire
            && let Some(ep) = pw.inputs.iter().find(|ep| is_dante_pipewire_endpoint(ep))
        {
            let pw_addr = Address::PipewireSource {
                node: ep.node.clone(),
            };
            trace.hops.push(Hop {
                kind: "pipewire-source",
                host: Some(rx_host.to_owned()),
                address: pw_addr.to_string(),
                label: ep.description.clone().unwrap_or_else(|| ep.node.clone()),
                names: ep.names.clone(),
                state: format!(
                    "{}{}",
                    ep.state.as_deref().unwrap_or("?"),
                    if ep.default { ", default" } else { "" }
                ),
                note: note_for(studio, &pw_addr),
            });
        }
    }
}

fn trace_focusrite_input(
    trace: &mut Trace,
    studio: &Studio,
    host_name: &str,
    device_id: &str,
    input_number: u8,
) {
    let Some(host) = find_host(studio, host_name) else {
        trace
            .problems
            .push(format!("host `{host_name}` not present in status"));
        return;
    };
    let addr = Address::FocusriteInput {
        device: device_id.to_owned(),
        input: input_number,
    };
    let Some(device) = host
        .focusrite
        .as_ref()
        .and_then(|fr| fr.devices.iter().find(|d| d.identity.id == device_id))
    else {
        trace.problems.push(format!(
            "Focusrite `{device_id}` not found on `{host_name}`"
        ));
        return;
    };
    if let Some(reason) = &device.unavailable {
        trace.hops.push(Hop {
            kind: "focusrite-input",
            host: Some(host_name.to_owned()),
            address: addr.to_string(),
            label: format!(
                "{} input {input_number}",
                device
                    .identity
                    .model
                    .as_deref()
                    .unwrap_or(&device.identity.id)
            ),
            names: names_for_intent(host, &addr),
            state: format!("unavailable: {reason}"),
            note: note_for(studio, &addr),
        });
        trace.problems.push(format!(
            "Focusrite `{device_id}` on `{host_name}` is unavailable: {reason}"
        ));
    } else if let Some(input) = device.inputs.iter().find(|i| i.input == input_number) {
        let mode = match input.instrument {
            Some(true) => "inst",
            Some(false) => "line",
            None => "mic/line",
        };
        trace.hops.push(Hop {
            kind: "focusrite-input",
            host: Some(host_name.to_owned()),
            address: addr.to_string(),
            label: format!(
                "{} input {input_number}",
                device
                    .identity
                    .model
                    .as_deref()
                    .unwrap_or(&device.identity.id)
            ),
            names: input.names.clone(),
            state: format!(
                "48V {}  pad {}  air {}  {mode}",
                on(input.phantom),
                on(input.pad),
                on(input.air)
            ),
            note: note_for(studio, &addr),
        });
    } else {
        trace.problems.push(format!(
            "input {input_number} not reported by Focusrite `{device_id}`"
        ));
    }

    // Show Dante Via transmitters on the same host whose name references this Focusrite product.
    let product_hint = device
        .identity
        .product
        .as_deref()
        .or(device.identity.model.as_deref())
        .unwrap_or("Scarlett");
    let first_word = product_hint.split_whitespace().next().unwrap_or("Scarlett");
    for dante_dev in studio
        .dante
        .devices
        .iter()
        .filter(|d| d.host.as_deref() == Some(host_name))
    {
        for tx in &dante_dev.transmitters {
            if tx
                .name
                .to_ascii_lowercase()
                .contains(&first_word.to_ascii_lowercase())
                && !find_subscribers(studio, &dante_dev.name, &tx.name).is_empty()
            {
                trace_dante_tx(trace, studio, &dante_dev.name, &tx.name, false);
            }
        }
    }
}

fn trace_focusrite_monitor(trace: &mut Trace, studio: &Studio, host_name: &str, device_id: &str) {
    let Some(host) = find_host(studio, host_name) else {
        trace
            .problems
            .push(format!("host `{host_name}` not present in status"));
        return;
    };
    let addr = Address::FocusriteMonitor {
        device: device_id.to_owned(),
    };
    let Some(device) = host
        .focusrite
        .as_ref()
        .and_then(|fr| fr.devices.iter().find(|d| d.identity.id == device_id))
    else {
        trace.problems.push(format!(
            "Focusrite `{device_id}` not found on `{host_name}`"
        ));
        return;
    };
    if let Some(reason) = &device.unavailable {
        trace.hops.push(Hop {
            kind: "focusrite-monitor",
            host: Some(host_name.to_owned()),
            address: addr.to_string(),
            label: format!(
                "{} monitor",
                device
                    .identity
                    .model
                    .as_deref()
                    .unwrap_or(&device.identity.id)
            ),
            names: names_for_intent(host, &addr),
            state: format!("unavailable: {reason}"),
            note: note_for(studio, &addr),
        });
        trace.problems.push(format!(
            "Focusrite `{device_id}` on `{host_name}` is unavailable: {reason}"
        ));
    } else if let Some(monitor) = &device.monitor {
        trace.hops.push(Hop {
            kind: "focusrite-monitor",
            host: Some(host_name.to_owned()),
            address: addr.to_string(),
            label: format!(
                "{} monitor",
                device
                    .identity
                    .model
                    .as_deref()
                    .unwrap_or(&device.identity.id)
            ),
            names: monitor.names.clone(),
            state: format!("mute {}  dim {}", on(monitor.mute), on(monitor.dim)),
            note: note_for(studio, &addr),
        });
        if monitor.mute {
            trace
                .problems
                .push(format!("Focusrite `{device_id}` monitor is MUTED"));
        }
    }
}

fn attach_focusrite_context(
    trace: &mut Trace,
    studio: &Studio,
    host_name: &str,
    channel_hint: Option<&str>,
) {
    let Some(host) = find_host(studio, host_name) else {
        return;
    };
    let Some(focusrite) = &host.focusrite else {
        return;
    };
    for device in &focusrite.devices {
        if let Some(hint) = channel_hint {
            let matches_product = device
                .identity
                .product
                .as_deref()
                .or(device.identity.model.as_deref())
                .and_then(|p| p.split_whitespace().next())
                .is_some_and(|word| {
                    hint.to_ascii_lowercase()
                        .contains(&word.to_ascii_lowercase())
                });
            if !matches_product {
                continue;
            }
        }
        let addr = Address::FocusriteMonitor {
            device: device.identity.id.clone(),
        };
        if trace.hops.iter().any(|hop| hop.address == addr.to_string()) {
            continue;
        }
        if let Some(reason) = &device.unavailable {
            trace.hops.push(Hop {
                kind: "focusrite",
                host: Some(host_name.to_owned()),
                address: addr.to_string(),
                label: device
                    .identity
                    .model
                    .clone()
                    .unwrap_or_else(|| device.identity.id.clone()),
                names: vec![],
                state: format!("unavailable: {reason}"),
                note: note_for(studio, &addr),
            });
            trace.problems.push(format!(
                "Focusrite `{}` on `{host_name}` settings unreadable: {reason}",
                device.identity.id
            ));
        } else if let Some(monitor) = &device.monitor {
            trace.hops.push(Hop {
                kind: "focusrite-monitor",
                host: Some(host_name.to_owned()),
                address: addr.to_string(),
                label: format!(
                    "{} monitor",
                    device
                        .identity
                        .model
                        .as_deref()
                        .unwrap_or(&device.identity.id)
                ),
                names: monitor.names.clone(),
                state: format!("mute {}  dim {}", on(monitor.mute), on(monitor.dim)),
                note: note_for(studio, &addr),
            });
            if monitor.mute {
                trace.problems.push(format!(
                    "Focusrite `{}` monitor on `{host_name}` is MUTED",
                    device.identity.id
                ));
            }
        }
    }
}

fn find_host<'a>(studio: &'a Studio, name: &str) -> Option<&'a HostStatus> {
    studio.hosts.iter().find(|host| host.name == name)
}

fn find_pipewire_host(studio: &Studio, node: &str, is_sink: bool) -> Option<String> {
    studio
        .hosts
        .iter()
        .find(|host| {
            host.pipewire.as_ref().is_some_and(|pw| {
                let list = if is_sink { &pw.outputs } else { &pw.inputs };
                list.iter().any(|ep| ep.node == node)
            })
        })
        .map(|host| host.name.clone())
}

fn find_focusrite_host(studio: &Studio, device_id: &str) -> Option<String> {
    studio
        .hosts
        .iter()
        .find(|host| {
            host.focusrite
                .as_ref()
                .is_some_and(|fr| fr.devices.iter().any(|d| d.identity.id == device_id))
        })
        .map(|host| host.name.clone())
}

fn find_dante_device<'a>(studio: &'a Studio, name: &str) -> Option<&'a DanteDevice> {
    studio
        .dante
        .devices
        .iter()
        .find(|d| d.name == name)
        .or_else(|| {
            studio
                .dante
                .devices
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(name))
        })
}

fn find_dante_rx<'a>(device: &'a DanteDevice, channel: &str) -> Option<&'a DanteReceiver> {
    device
        .receivers
        .iter()
        .find(|rx| rx.name.as_deref() == Some(channel))
        .or_else(|| {
            let number: u16 = channel.parse().ok()?;
            device.receivers.iter().find(|rx| rx.channel == number)
        })
}

fn find_subscribers<'a>(
    studio: &'a Studio,
    tx_device: &str,
    tx_channel: &str,
) -> Vec<(&'a DanteDevice, &'a DanteReceiver)> {
    let mut result = Vec::new();
    for device in &studio.dante.devices {
        for rx in &device.receivers {
            if rx.source.as_ref().is_some_and(|source| {
                source.device.eq_ignore_ascii_case(tx_device) && source.channel == tx_channel
            }) {
                result.push((device, rx));
            }
        }
    }
    result
}

fn is_dante_pipewire_endpoint(ep: &PwEndpoint) -> bool {
    let hay = format!(
        "{} {} {}",
        ep.node,
        ep.description.as_deref().unwrap_or(""),
        ep.device.as_deref().unwrap_or("")
    )
    .to_ascii_lowercase();
    hay.contains("dante") || hay.contains("audinate")
}

fn bridged_dante_device<'a>(
    studio: &'a Studio,
    host_name: &str,
    ep: &PwEndpoint,
) -> Option<&'a DanteDevice> {
    if !is_dante_pipewire_endpoint(ep) {
        return None;
    }
    studio
        .dante
        .devices
        .iter()
        .find(|device| device.host.as_deref() == Some(host_name))
}

fn note_for(studio: &Studio, address: &Address) -> Option<String> {
    let target = address.to_string();
    studio.hosts.iter().find_map(|host| {
        host.intent
            .iter()
            .find(|intent| intent.address == target)
            .and_then(|intent| intent.note.clone())
    })
}

fn names_for_intent(host: &HostStatus, address: &Address) -> Vec<String> {
    let target = address.to_string();
    host.intent
        .iter()
        .filter(|intent: &&HostIntent| intent.address == target)
        .map(|intent| intent.name.clone())
        .collect()
}

fn on(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

impl Trace {
    #[cfg(test)]
    pub fn render(&self) -> String {
        self.render_styled(Palette::plain())
    }

    pub fn render_styled(&self, ui: Palette) -> String {
        let mut out = format!(
            "{}\n{}\n\n",
            ui.section(&format!("Trace {}", self.query), None),
            ui.dim(&self.resolved),
        );
        let tags: Vec<String> = self
            .hops
            .iter()
            .map(|hop| match &hop.host {
                Some(host) => format!("{}@{host}", hop.kind),
                None => hop.kind.to_owned(),
            })
            .collect();
        let tag_width = tags.iter().map(|t| t.chars().count()).max().unwrap_or(0);
        for (index, (hop, tag)) in self.hops.iter().zip(&tags).enumerate() {
            let starts_branch = index == 0
                || (hop.kind == "dante-tx"
                    && self
                        .hops
                        .get(index - 1)
                        .is_some_and(|prev| prev.kind == "dante-rx"));
            let connector = if index == 0 {
                ui.cyan("●")
            } else if starts_branch {
                ui.cyan("├")
            } else {
                ui.cyan("↓")
            };
            let tag_styled = Palette::pad_right(&ui.dim(tag), tag.chars().count(), tag_width);
            let (names_str, _) = ui.tags(&hop.names);
            let names_suffix = if names_str.is_empty() {
                String::new()
            } else {
                format!("  {names_str}")
            };
            let state_styled = if hop.state.contains("unsubscribed")
                || hop.state.contains("missing")
                || hop.state.contains("unlinked")
                || hop.state.contains("mute on")
            {
                ui.bold_red(&hop.state)
            } else if hop.state.contains("unavailable") {
                ui.yellow(&hop.state)
            } else if hop.state.contains("running")
                || hop.state.contains("linked")
                || hop.state.contains("subscribed")
                || hop.state.contains("transmitting")
            {
                ui.green(&hop.state)
            } else {
                ui.dim(&hop.state)
            };
            let _ = writeln!(
                out,
                "  {connector} {tag_styled}  {}{names_suffix}  {}",
                ui.bold(&hop.label),
                state_styled
            );
            if let Some(note) = &hop.note {
                let _ = writeln!(out, "    {}", ui.dim(&format!("note: {note}")));
            }
        }
        if !self.problems.is_empty() {
            let _ = writeln!(out, "\n{}", ui.bold_red("Problems"));
            for problem in &self.problems {
                let _ = writeln!(out, "  {} {problem}", ui.bold_red("!"));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Expect,
        dante::{DanteStatus, Device, Receiver, Source, Transmitter},
        focusrite::{FocusriteStatus, Identity as FocusriteId, Monitor, Status as FrStatus},
        pipewire::{Endpoint, PipewireStatus},
    };

    fn studio(subscribed: bool, muted: bool) -> Studio {
        Studio {
            dante: DanteStatus {
                interface: "192.168.1.198".parse().unwrap(),
                devices: vec![
                    Device {
                        name: "AVIOUSBC-0563aa".to_owned(),
                        host: Some("desktop".to_owned()),
                        product: Some("Dante AVIO".to_owned()),
                        model: None,
                        manufacturer: None,
                        address: "192.168.1.59:4440".to_owned(),
                        transmitters: vec![Transmitter {
                            channel: 1,
                            name: "Left".to_owned(),
                            names: vec!["desktop-out-left".to_owned()],
                        }],
                        receivers: vec![Receiver {
                            channel: 1,
                            name: Some("Left".to_owned()),
                            source: subscribed.then(|| Source {
                                device: "saavys-Mac-mini".to_owned(),
                                channel: "Scarlett 18i20:Channel 9".to_owned(),
                                local: false,
                                names: vec!["mac-send-left".to_owned()],
                            }),
                            names: vec!["desktop-in-left".to_owned()],
                        }],
                        error: None,
                    },
                    Device {
                        name: "saavys-Mac-mini".to_owned(),
                        host: Some("mac-mini".to_owned()),
                        product: Some("Dante Via".to_owned()),
                        model: None,
                        manufacturer: None,
                        address: "192.168.1.111:24440".to_owned(),
                        transmitters: vec![Transmitter {
                            channel: 9,
                            name: "Scarlett 18i20:Channel 9".to_owned(),
                            names: vec!["mac-send-left".to_owned()],
                        }],
                        receivers: vec![Receiver {
                            channel: 3,
                            name: None,
                            source: Some(Source {
                                device: "AVIOUSBC-0563aa".to_owned(),
                                channel: "Left".to_owned(),
                                local: false,
                                names: vec!["desktop-out-left".to_owned()],
                            }),
                            names: vec!["mac-return-left".to_owned()],
                        }],
                        error: None,
                    },
                ],
                error: None,
            },
            hosts: vec![
                HostStatus {
                    name: "desktop".to_owned(),
                    local: true,
                    fingerprint: None,
                    focusrite: None,
                    pipewire: Some(PipewireStatus {
                        outputs: vec![Endpoint {
                            node: "alsa_output.usb-Audinate_Dante_USB_I_O_Module-00.analog-stereo"
                                .to_owned(),
                            description: Some("Dante USB I/O Module".to_owned()),
                            device: None,
                            state: Some("running".to_owned()),
                            default: true,
                            streams: vec!["Spotify".to_owned()],
                            names: vec!["desktop-out".to_owned()],
                        }],
                        inputs: vec![Endpoint {
                            node: "alsa_input.usb-Audinate_Dante_USB_I_O_Module-00.analog-stereo"
                                .to_owned(),
                            description: Some("Dante USB I/O Module".to_owned()),
                            device: None,
                            state: Some("running".to_owned()),
                            default: true,
                            streams: vec!["Discord".to_owned()],
                            names: vec!["desktop-in".to_owned()],
                        }],
                        unlinked_streams: vec![],
                        unavailable: None,
                        error: None,
                    }),
                    intent: vec![HostIntent {
                        name: "desktop-in".to_owned(),
                        address:
                            "pipewire/source/alsa_input.usb-Audinate_Dante_USB_I_O_Module-00.analog-stereo"
                                .to_owned(),
                        note: Some("desktop mic feed from Mac".to_owned()),
                        expect: Expect::default(),
                        locked: false,
                        forbid: vec![],
                    }],
                    unavailable: None,
                    error: None,
                },
                HostStatus {
                    name: "mac-mini".to_owned(),
                    local: false,
                    fingerprint: None,
                    focusrite: Some(FocusriteStatus {
                        devices: vec![FrStatus {
                            identity: FocusriteId {
                                id: "P9H9".to_owned(),
                                product: Some("Scarlett 18i20".to_owned()),
                                model: Some("Scarlett 18i20 3rd Gen".to_owned()),
                                product_id: "0x8215".to_owned(),
                                serial: Some("P9H9".to_owned()),
                                supported: true,
                            },
                            firmware: Some(1617),
                            monitor: Some(Monitor {
                                mute: muted,
                                dim: false,
                                names: vec![],
                            }),
                            phantom_groups: vec![],
                            inputs: vec![],
                            unavailable: None,
                            error: None,
                        }],
                        error: None,
                    }),
                    pipewire: None,
                    intent: vec![],
                    unavailable: None,
                    error: None,
                },
            ],
        }
    }

    #[test]
    fn traces_desktop_mic_end_to_end_across_hosts() {
        let trace = run(&studio(true, false), "desktop-in").unwrap();
        assert!(trace.problems.is_empty(), "{:?}", trace.problems);
        let kinds: Vec<&str> = trace.hops.iter().map(|h| h.kind).collect();
        assert_eq!(
            kinds,
            [
                "focusrite-monitor",
                "dante-tx",
                "dante-rx",
                "pipewire-source",
                "pipewire-streams"
            ]
        );
    }

    #[test]
    fn flags_unsubscribed_receiver_on_dead_mic_trace() {
        let trace = run(&studio(false, false), "desktop-in").unwrap();
        assert!(
            trace
                .problems
                .iter()
                .any(|problem| problem.contains("unsubscribed")),
            "{:?}",
            trace.problems
        );
    }

    #[test]
    fn traces_playback_stream_and_flags_muted_monitor() {
        let trace = run(&studio(true, true), "spotify").unwrap();
        assert!(
            trace
                .problems
                .iter()
                .any(|problem| problem.contains("MUTED")),
            "{:?}",
            trace.problems
        );
        let rendered = trace.render();
        assert!(rendered.contains("Spotify"), "{rendered}");
        assert!(rendered.contains("saavys-Mac-mini"), "{rendered}");
    }
}
