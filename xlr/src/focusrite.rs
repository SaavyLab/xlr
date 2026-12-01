//! Focusrite backend: USB identification and read-only settings.

use crate::ui::Palette;
use serde::{Deserialize, Serialize};
use std::{fmt::Write as _, time::Duration};
use xlr_focusrite::usb::{FoundDevice, Session, UsbError, find_devices};

#[derive(Deserialize, Serialize)]
pub struct Identity {
    /// The device segment of this device's addresses: its serial number.
    pub id: String,
    pub product: Option<String>,
    pub model: Option<String>,
    pub product_id: String,
    pub serial: Option<String>,
    pub supported: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Status {
    #[serde(flatten)]
    pub identity: Identity,
    pub firmware: Option<u32>,
    pub monitor: Option<Monitor>,
    pub phantom_groups: Vec<PhantomGroup>,
    pub inputs: Vec<Input>,
    /// Why settings were not read, when that is expected (for example,
    /// Focusrite Control holds the device). Not a failure.
    pub unavailable: Option<String>,
    pub error: Option<String>,
}

/// Every Focusrite device on this machine.
#[derive(Deserialize, Serialize)]
pub struct FocusriteStatus {
    pub devices: Vec<Status>,
    /// Why USB enumeration itself failed, if it did.
    pub error: Option<String>,
}

impl FocusriteStatus {
    pub fn has_errors(&self) -> bool {
        self.error.is_some() || self.devices.iter().any(|device| device.error.is_some())
    }

    pub fn render_styled(&self, ui: Palette) -> String {
        match &self.error {
            Some(error) => format!(
                "{}\n",
                ui.bold_red(&format!("✗ Focusrite USB enumeration failed: {error}"))
            ),
            None => render_statuses(&self.devices, ui),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Monitor {
    pub mute: bool,
    pub dim: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

#[derive(Deserialize, Serialize)]
pub struct PhantomGroup {
    pub inputs: String,
    pub on: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Input {
    pub input: u8,
    pub phantom: bool,
    pub pad: bool,
    pub air: bool,
    /// `true` for instrument, `false` for line; absent on inputs without a
    /// software switch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instrument: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

fn identity(device: &FoundDevice) -> Identity {
    Identity {
        id: device_id(device),
        product: device.product().map(str::to_owned),
        model: device.model().map(|model| model.name().to_owned()),
        product_id: format!("0x{:04x}", device.product_id()),
        serial: device.serial_number().map(str::to_owned),
        supported: device.model().is_some(),
    }
}

pub fn identify() -> Result<Vec<Identity>, Box<dyn std::error::Error>> {
    Ok(find_devices()?.iter().map(identity).collect())
}

pub fn status(timeout: Duration) -> FocusriteStatus {
    match find_devices() {
        Ok(devices) => FocusriteStatus {
            devices: devices.iter().map(|device| read(device, timeout)).collect(),
            error: None,
        },
        Err(error) => FocusriteStatus {
            devices: Vec::new(),
            error: Some(error.to_string()),
        },
    }
}

fn read(device: &FoundDevice, timeout: Duration) -> Status {
    let mut status = Status {
        identity: identity(device),
        firmware: None,
        monitor: None,
        phantom_groups: Vec::new(),
        inputs: Vec::new(),
        unavailable: None,
        error: None,
    };
    if device.model().is_none() {
        status.unavailable = Some("model not supported yet".to_owned());
        return status;
    }
    let result = Session::open(device, timeout).and_then(|mut session| {
        status.firmware = session.firmware();
        session.read_gen3_settings()
    });
    match result {
        Ok(settings) => {
            status.monitor = Some(Monitor {
                mute: settings.mute,
                dim: settings.dim,
                names: Vec::new(),
            });
            status.phantom_groups = settings
                .phantom_groups
                .iter()
                .enumerate()
                .map(|(index, &on)| PhantomGroup {
                    inputs: format!("{}-{}", index * 4 + 1, index * 4 + 4),
                    on,
                })
                .collect();
            status.inputs = settings
                .inputs
                .iter()
                .map(|input| Input {
                    input: input.number,
                    phantom: input.phantom,
                    pad: input.pad,
                    air: input.air,
                    instrument: input.instrument,
                    names: Vec::new(),
                })
                .collect();
        }
        Err(UsbError::Claim(_)) => {
            status.unavailable =
                Some("Focusrite Control is using the device; quit it to read settings".to_owned());
        }
        Err(error) => status.error = Some(error.to_string()),
    }
    status
}

pub fn render_identities(identities: &[Identity], ui: Palette) -> String {
    let mut out = String::new();
    if identities.is_empty() {
        let _ = writeln!(out, "{}", ui.dim("No Focusrite USB devices found."));
        return out;
    }
    for device in identities {
        let badge = if device.supported {
            ui.green("supported")
        } else {
            ui.yellow("unsupported")
        };
        let meta = format!(
            "{} · {} · serial {}",
            device.model.as_deref().unwrap_or("unknown model"),
            device.product_id,
            device.serial.as_deref().unwrap_or("?"),
        );
        let _ = writeln!(
            out,
            "{}  {}  {badge}",
            ui.bold(device.product.as_deref().unwrap_or("Focusrite device")),
            ui.dim(&meta),
        );
    }
    out
}

pub fn render_statuses(statuses: &[Status], ui: Palette) -> String {
    let mut out = String::new();
    if statuses.is_empty() {
        let _ = writeln!(out, "{}", ui.dim("No Focusrite USB devices found."));
        return out;
    }
    for device in statuses {
        let meta = format!(
            "{} · fw {}",
            device
                .identity
                .model
                .as_deref()
                .unwrap_or("unsupported model"),
            device
                .firmware
                .map_or_else(|| "?".to_owned(), |firmware| firmware.to_string()),
        );
        let _ = writeln!(
            out,
            "{}  {}",
            ui.bold(
                device
                    .identity
                    .product
                    .as_deref()
                    .unwrap_or("Focusrite device")
            ),
            ui.dim(&meta),
        );
        if let Some(reason) = &device.unavailable {
            let _ = writeln!(out, "  {}", ui.yellow(&format!("! unavailable: {reason}")));
            continue;
        }
        if let Some(error) = &device.error {
            let _ = writeln!(out, "  {}", ui.bold_red(&format!("✗ error: {error}")));
            continue;
        }
        if let Some(monitor) = &device.monitor {
            let mute = if monitor.mute {
                ui.bold_red("on")
            } else {
                ui.dim("off")
            };
            let dim = if monitor.dim {
                ui.yellow("on")
            } else {
                ui.dim("off")
            };
            let (tag_str, _) = ui.tags(&monitor.names);
            let suffix = if tag_str.is_empty() {
                String::new()
            } else {
                format!("  {tag_str}")
            };
            let _ = writeln!(
                out,
                "  {}  mute {mute}  dim {dim}{suffix}",
                ui.dim("monitor")
            );
        }
        if !device.phantom_groups.is_empty() {
            let groups: Vec<String> = device
                .phantom_groups
                .iter()
                .map(|group| {
                    let state = if group.on {
                        ui.bold_yellow("on")
                    } else {
                        ui.dim("off")
                    };
                    format!("{} {state}", ui.dim(&group.inputs))
                })
                .collect();
            let _ = writeln!(out, "  {}      {}", ui.dim("48V"), groups.join("   "));
        }
        for input in &device.inputs {
            let pad = if input.pad {
                ui.yellow("on ")
            } else {
                ui.dim("off")
            };
            let air = if input.air {
                ui.green("on ")
            } else {
                ui.dim("off")
            };
            let mode = match input.instrument {
                Some(true) => format!("  {}", ui.green("inst")),
                Some(false) => format!("  {}", ui.dim("line")),
                None => "      ".to_owned(),
            };
            let (tag_str, _) = ui.tags(&input.names);
            let suffix = if tag_str.is_empty() {
                String::new()
            } else {
                format!("  {tag_str}")
            };
            let line = format!(
                "  {}  pad {pad}  air {air}{mode}{suffix}",
                ui.dim(&format!("in {:>2}", input.input)),
            );
            let _ = writeln!(out, "{}", line.trim_end());
        }
    }
    out
}

/// The address device segment for a Focusrite device: its serial number,
/// or its product ID when it reports none.
fn device_id(device: &FoundDevice) -> String {
    device
        .serial_number()
        .map_or_else(|| format!("{:04x}", device.product_id()), str::to_owned)
}
