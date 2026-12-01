//! `xlr check`: compare live hardware across hosts against declared intent.

use crate::{
    address::Address,
    config::{ExpectedSource, HostIntent},
    dante::{Device as DanteDevice, Receiver as DanteReceiver},
    studio::{HostStatus, Studio},
    ui::{Palette, StatusKind},
};
use serde::Serialize;
use std::fmt::Write as _;

#[derive(Serialize)]
pub struct CheckReport {
    pub ok: bool,
    pub summary: Summary,
    pub items: Vec<ItemCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_issues: Vec<HostIssue>,
}

#[derive(Default, Serialize)]
pub struct Summary {
    pub ok: usize,
    pub drift: usize,
    pub missing: usize,
    pub unverified: usize,
}

#[derive(Serialize)]
pub struct HostIssue {
    pub host: String,
    pub kind: &'static str,
    pub message: String,
}

#[derive(Serialize)]
pub struct ItemCheck {
    pub host: String,
    pub name: String,
    pub address: String,
    /// `ok`, `drift`, `missing`, or `unverified`.
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldCheck>,
}

#[derive(Serialize)]
pub struct FieldCheck {
    pub field: &'static str,
    pub expected: String,
    pub actual: String,
    pub ok: bool,
}

pub fn evaluate(studio: &Studio) -> CheckReport {
    let mut items = Vec::new();
    let mut host_issues = Vec::new();
    let mut summary = Summary::default();

    for host in &studio.hosts {
        if let Some(reason) = &host.unavailable {
            host_issues.push(HostIssue {
                host: host.name.clone(),
                kind: "unavailable",
                message: reason.clone(),
            });
        }
        if let Some(error) = &host.error {
            host_issues.push(HostIssue {
                host: host.name.clone(),
                kind: "error",
                message: error.clone(),
            });
        }
        for intent in &host.intent {
            let check = check_item(studio, host, intent);
            match check.state {
                "ok" => summary.ok += 1,
                "drift" => summary.drift += 1,
                "missing" => summary.missing += 1,
                _ => summary.unverified += 1,
            }
            items.push(check);
        }
    }

    let ok = summary.drift == 0 && summary.missing == 0 && !studio.has_errors();
    CheckReport {
        ok,
        summary,
        items,
        host_issues,
    }
}

fn check_item(studio: &Studio, host: &HostStatus, intent: &HostIntent) -> ItemCheck {
    let mut item = ItemCheck {
        host: host.name.clone(),
        name: intent.name.clone(),
        address: intent.address.clone(),
        state: "ok",
        note: intent.note.clone(),
        locked: intent.locked,
        forbid: intent.forbid.clone(),
        reason: None,
        fields: Vec::new(),
    };
    let Ok(address) = Address::parse(&intent.address, &|_, _| None) else {
        item.state = "unverified";
        item.reason = Some(format!("unrecognized address `{}`", intent.address));
        return item;
    };

    match address {
        Address::DanteTx { device, channel } => {
            check_dante_tx(&mut item, studio, &device, &channel);
        }
        Address::DanteRx { device, channel } => {
            check_dante_rx(&mut item, studio, &device, &channel, intent);
        }
        Address::FocusriteInput { device, input } => {
            check_focusrite_input(&mut item, host, &device, input, intent);
        }
        Address::FocusriteMonitor { device } => {
            check_focusrite_monitor(&mut item, host, &device, intent);
        }
        Address::PipewireSink { node } => {
            check_pipewire(&mut item, host, &node, true, intent);
        }
        Address::PipewireSource { node } => {
            check_pipewire(&mut item, host, &node, false, intent);
        }
    }
    item
}

fn find_dante_device<'a>(studio: &'a Studio, name: &str) -> Option<&'a DanteDevice> {
    studio
        .dante
        .devices
        .iter()
        .find(|device| device.name == name)
        .or_else(|| {
            studio
                .dante
                .devices
                .iter()
                .find(|device| device.name.eq_ignore_ascii_case(name))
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

fn check_dante_tx(item: &mut ItemCheck, studio: &Studio, device_name: &str, channel: &str) {
    if let Some(error) = &studio.dante.error {
        item.state = "unverified";
        item.reason = Some(format!("Dante discovery failed: {error}"));
        return;
    }
    let Some(device) = find_dante_device(studio, device_name) else {
        item.state = "missing";
        item.reason = Some(format!("Dante device `{device_name}` not found"));
        return;
    };
    if let Some(error) = &device.error {
        item.state = "unverified";
        item.reason = Some(format!("Dante device `{device_name}` error: {error}"));
        return;
    }
    if !device.transmitters.iter().any(|tx| tx.name == channel) {
        item.state = "missing";
        item.reason = Some(format!(
            "transmitter `{channel}` not found on `{}`",
            device.name
        ));
    }
}

fn check_dante_rx(
    item: &mut ItemCheck,
    studio: &Studio,
    device_name: &str,
    channel: &str,
    intent: &HostIntent,
) {
    if let Some(error) = &studio.dante.error {
        item.state = "unverified";
        item.reason = Some(format!("Dante discovery failed: {error}"));
        return;
    }
    let Some(device) = find_dante_device(studio, device_name) else {
        item.state = "missing";
        item.reason = Some(format!("Dante device `{device_name}` not found"));
        return;
    };
    if let Some(error) = &device.error {
        item.state = "unverified";
        item.reason = Some(format!("Dante device `{device_name}` error: {error}"));
        return;
    }
    let Some(rx) = find_dante_rx(device, channel) else {
        item.state = "missing";
        item.reason = Some(format!(
            "receiver `{channel}` not found on `{}`",
            device.name
        ));
        return;
    };
    if let Some(expected_source) = &intent.expect.source {
        let actual_str = match &rx.source {
            Some(source) => format!("{}@{}", source.channel, source.device),
            None => "none".to_owned(),
        };
        let (expected_str, matches) = match expected_source {
            ExpectedSource::Unsubscribed => ("none".to_owned(), rx.source.is_none()),
            ExpectedSource::Subscribed {
                device: exp_dev,
                channel: exp_ch,
            } => (
                format!("{exp_ch}@{exp_dev}"),
                rx.source.as_ref().is_some_and(|src| {
                    src.device.eq_ignore_ascii_case(exp_dev) && src.channel == *exp_ch
                }),
            ),
        };
        item.fields.push(FieldCheck {
            field: "source",
            expected: expected_str,
            actual: actual_str,
            ok: matches,
        });
        if !matches {
            item.state = "drift";
        }
    }
}

fn check_focusrite_input(
    item: &mut ItemCheck,
    host: &HostStatus,
    device_id: &str,
    input_number: u8,
    intent: &HostIntent,
) {
    let Some(focusrite) = &host.focusrite else {
        item.state = "unverified";
        item.reason = Some(format!("Focusrite status not available on {}", host.name));
        return;
    };
    if let Some(error) = &focusrite.error {
        item.state = "unverified";
        item.reason = Some(format!("Focusrite USB error: {error}"));
        return;
    }
    let Some(device) = focusrite
        .devices
        .iter()
        .find(|device| device.identity.id == device_id)
    else {
        item.state = "missing";
        item.reason = Some(format!("Focusrite `{device_id}` not connected"));
        return;
    };
    if let Some(reason) = &device.unavailable {
        item.state = "unverified";
        item.reason = Some(reason.clone());
        return;
    }
    if let Some(error) = &device.error {
        item.state = "unverified";
        item.reason = Some(error.clone());
        return;
    }
    let Some(input) = device
        .inputs
        .iter()
        .find(|input| input.input == input_number)
    else {
        item.state = "missing";
        item.reason = Some(format!("input {input_number} not found on `{device_id}`"));
        return;
    };
    push_bool_check(item, "phantom", intent.expect.phantom, input.phantom);
    push_bool_check(item, "pad", intent.expect.pad, input.pad);
    push_bool_check(item, "air", intent.expect.air, input.air);
    if let Some(expected) = intent.expect.instrument {
        match input.instrument {
            Some(actual) => push_bool_check(item, "instrument", Some(expected), actual),
            None => {
                item.fields.push(FieldCheck {
                    field: "instrument",
                    expected: expected.to_string(),
                    actual: "unsupported".to_owned(),
                    ok: false,
                });
                item.state = "drift";
            }
        }
    }
}

fn check_focusrite_monitor(
    item: &mut ItemCheck,
    host: &HostStatus,
    device_id: &str,
    intent: &HostIntent,
) {
    let Some(focusrite) = &host.focusrite else {
        item.state = "unverified";
        item.reason = Some(format!("Focusrite status not available on {}", host.name));
        return;
    };
    if let Some(error) = &focusrite.error {
        item.state = "unverified";
        item.reason = Some(format!("Focusrite USB error: {error}"));
        return;
    }
    let Some(device) = focusrite
        .devices
        .iter()
        .find(|device| device.identity.id == device_id)
    else {
        item.state = "missing";
        item.reason = Some(format!("Focusrite `{device_id}` not connected"));
        return;
    };
    if let Some(reason) = &device.unavailable {
        item.state = "unverified";
        item.reason = Some(reason.clone());
        return;
    }
    if let Some(error) = &device.error {
        item.state = "unverified";
        item.reason = Some(error.clone());
        return;
    }
    let Some(monitor) = &device.monitor else {
        item.state = "missing";
        item.reason = Some(format!("monitor section not reported by `{device_id}`"));
        return;
    };
    push_bool_check(item, "mute", intent.expect.mute, monitor.mute);
    push_bool_check(item, "dim", intent.expect.dim, monitor.dim);
}

fn check_pipewire(
    item: &mut ItemCheck,
    host: &HostStatus,
    node: &str,
    is_sink: bool,
    intent: &HostIntent,
) {
    let Some(pipewire) = &host.pipewire else {
        item.state = "unverified";
        item.reason = Some(format!("PipeWire status not available on {}", host.name));
        return;
    };
    if let Some(reason) = &pipewire.unavailable {
        item.state = "unverified";
        item.reason = Some(reason.clone());
        return;
    }
    if let Some(error) = &pipewire.error {
        item.state = "unverified";
        item.reason = Some(error.clone());
        return;
    }
    let list = if is_sink {
        &pipewire.outputs
    } else {
        &pipewire.inputs
    };
    let Some(endpoint) = list.iter().find(|endpoint| endpoint.node == node) else {
        item.state = "missing";
        item.reason = Some(format!(
            "PipeWire {} `{node}` not found",
            if is_sink { "sink" } else { "source" }
        ));
        return;
    };
    push_bool_check(item, "default", intent.expect.default, endpoint.default);
}

fn push_bool_check(
    item: &mut ItemCheck,
    field: &'static str,
    expected: Option<bool>,
    actual: bool,
) {
    let Some(expected) = expected else { return };
    let ok = expected == actual;
    item.fields.push(FieldCheck {
        field,
        expected: expected.to_string(),
        actual: actual.to_string(),
        ok,
    });
    if !ok {
        item.state = "drift";
    }
}

impl CheckReport {
    #[cfg(test)]
    pub fn render(&self) -> String {
        self.render_styled(Palette::plain())
    }

    pub fn render_styled(&self, ui: Palette) -> String {
        let mut out = String::new();
        for issue in &self.host_issues {
            let badge = if issue.kind == "error" {
                ui.status_badge(StatusKind::Err, "host error", 12)
            } else {
                ui.status_badge(StatusKind::Warn, "host unavail", 14)
            };
            let _ = writeln!(out, "{badge}  {}  {}", ui.bold(&issue.host), issue.message);
        }
        if !self.host_issues.is_empty() && !self.items.is_empty() {
            out.push('\n');
        }
        if self.items.is_empty() {
            let _ = writeln!(
                out,
                "{}",
                ui.dim("No named items configured. Add [names] entries to xlr.toml; see `xlr names --help`.")
            );
            return out;
        }
        let host_width = self
            .items
            .iter()
            .map(|item| item.host.chars().count())
            .max()
            .unwrap_or(0);
        let name_width = self
            .items
            .iter()
            .map(|item| item.name.chars().count())
            .max()
            .unwrap_or(0);
        for item in &self.items {
            let badge = match item.state {
                "ok" => ui.status_badge(StatusKind::Ok, "ok", 12),
                "drift" => ui.status_badge(StatusKind::Err, "drift", 12),
                "missing" => ui.status_badge(StatusKind::Err, "missing", 12),
                _ => ui.status_badge(StatusKind::Warn, "unverified", 12),
            };
            let host_col =
                Palette::pad_right(&ui.dim(&item.host), item.host.chars().count(), host_width);
            let name_col =
                Palette::pad_right(&ui.cyan(&item.name), item.name.chars().count(), name_width);
            let detail = match item.state {
                "drift" => item
                    .fields
                    .iter()
                    .filter(|field| !field.ok)
                    .map(|field| {
                        format!(
                            "{}: expected {}, actual {}",
                            ui.bold(field.field),
                            ui.green(&field.expected),
                            ui.red(&field.actual)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
                "missing" => ui.red(item.reason.as_deref().unwrap_or_default()),
                "unverified" => ui.yellow(item.reason.as_deref().unwrap_or_default()),
                _ => {
                    if item.fields.is_empty() {
                        ui.dim(&item.address)
                    } else {
                        item.fields
                            .iter()
                            .map(|field| {
                                format!("{}={}", ui.dim(field.field), ui.green(&field.actual))
                            })
                            .collect::<Vec<_>>()
                            .join("  ")
                    }
                }
            };
            let note = item
                .note
                .as_deref()
                .filter(|_| item.state != "ok")
                .map_or_else(String::new, |note| {
                    format!("  {}", ui.dim(&format!("(note: {note})")))
                });
            let _ = writeln!(out, "{badge}  {host_col}  {name_col}  {detail}{note}");
        }
        let mut parts = vec![ui.green(&format!("{} ok", self.summary.ok))];
        if self.summary.drift > 0 {
            parts.push(ui.bold_red(&format!("{} drift", self.summary.drift)));
        } else {
            parts.push(ui.dim("0 drift"));
        }
        if self.summary.missing > 0 {
            parts.push(ui.bold_red(&format!("{} missing", self.summary.missing)));
        } else {
            parts.push(ui.dim("0 missing"));
        }
        if self.summary.unverified > 0 {
            parts.push(ui.yellow(&format!("{} unverified", self.summary.unverified)));
        } else {
            parts.push(ui.dim("0 unverified"));
        }
        let _ = writeln!(out, "\n{}", parts.join(&ui.dim(" · ")));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Expect,
        dante::{DanteStatus, Device, Receiver, Source, Transmitter},
        focusrite::{FocusriteStatus, Identity as FocusriteId, Input, Monitor, Status as FrStatus},
        pipewire::{Endpoint, PipewireStatus},
    };

    fn sample_studio(guitar_inst: bool, rx_subscribed: bool, focusrite_busy: bool) -> Studio {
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
                            names: vec![],
                        }],
                        receivers: vec![Receiver {
                            channel: 1,
                            name: Some("Left".to_owned()),
                            source: rx_subscribed.then(|| Source {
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
                        receivers: vec![],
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
                    focusrite: Some(FocusriteStatus {
                        devices: vec![],
                        error: None,
                    }),
                    pipewire: Some(PipewireStatus {
                        outputs: vec![Endpoint {
                            node: "alsa_output.avio".to_owned(),
                            description: Some("Dante USB I/O Module".to_owned()),
                            device: None,
                            state: Some("running".to_owned()),
                            default: true,
                            streams: vec![],
                            names: vec!["desktop-out".to_owned()],
                        }],
                        inputs: vec![],
                        unlinked_streams: vec![],
                        unavailable: None,
                        error: None,
                    }),
                    intent: vec![
                        HostIntent {
                            name: "desktop-in-left".to_owned(),
                            address: "dante/AVIOUSBC-0563aa/rx/Left".to_owned(),
                            note: Some("Mac Scarlett ch9 into desktop AVIO".to_owned()),
                            expect: Expect {
                                source: Some(ExpectedSource::Subscribed {
                                    device: "saavys-Mac-mini".to_owned(),
                                    channel: "Scarlett 18i20:Channel 9".to_owned(),
                                }),
                                ..Expect::default()
                            },
                            locked: true,
                            forbid: vec![],
                        },
                        HostIntent {
                            name: "desktop-out".to_owned(),
                            address: "pipewire/sink/alsa_output.avio".to_owned(),
                            note: None,
                            expect: Expect {
                                default: Some(true),
                                ..Expect::default()
                            },
                            locked: false,
                            forbid: vec![],
                        },
                    ],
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
                            monitor: (!focusrite_busy).then_some(Monitor {
                                mute: false,
                                dim: false,
                                names: vec![],
                            }),
                            phantom_groups: vec![],
                            inputs: if focusrite_busy {
                                vec![]
                            } else {
                                vec![Input {
                                    input: 1,
                                    phantom: false,
                                    pad: false,
                                    air: false,
                                    instrument: Some(guitar_inst),
                                    names: vec!["guitar".to_owned()],
                                }]
                            },
                            unavailable: focusrite_busy
                                .then(|| "Focusrite Control is using the device".to_owned()),
                            error: None,
                        }],
                        error: None,
                    }),
                    pipewire: Some(PipewireStatus {
                        outputs: vec![],
                        inputs: vec![],
                        unlinked_streams: vec![],
                        unavailable: Some("PipeWire is not installed on this host".to_owned()),
                        error: None,
                    }),
                    intent: vec![HostIntent {
                        name: "guitar".to_owned(),
                        address: "focusrite/P9H9/input/1".to_owned(),
                        note: Some("direct in".to_owned()),
                        expect: Expect {
                            instrument: Some(true),
                            phantom: Some(false),
                            ..Expect::default()
                        },
                        locked: false,
                        forbid: vec!["phantom".to_owned()],
                    }],
                    unavailable: None,
                    error: None,
                },
            ],
        }
    }

    #[test]
    fn clean_studio_passes_check() {
        let report = evaluate(&sample_studio(true, true, false));
        assert!(report.ok);
        assert_eq!(report.summary.ok, 3);
        assert_eq!(report.summary.drift, 0);
    }

    #[test]
    fn detects_focusrite_and_dante_drift_with_notes() {
        let report = evaluate(&sample_studio(false, false, false));
        assert!(!report.ok);
        assert_eq!(report.summary.drift, 2);
        let rendered = report.render();
        assert!(rendered.contains("drift"), "{rendered}");
        assert!(rendered.contains("note: direct in"), "{rendered}");
        assert!(
            rendered.contains("expected Scarlett 18i20:Channel 9@saavys-Mac-mini, actual none"),
            "{rendered}"
        );
    }

    #[test]
    fn unavailable_focusrite_is_unverified_not_drift() {
        let report = evaluate(&sample_studio(true, true, true));
        assert!(report.ok);
        assert_eq!(report.summary.ok, 2);
        assert_eq!(report.summary.unverified, 1);
    }
}
