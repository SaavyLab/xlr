//! This host's configuration: `$XLR_CONFIG`, or `~/.config/xlr/xlr.toml`.
//!
//! ```toml
//! # Dante devices attached to this host, such as a USB Dante adapter.
//! # (Dante Via running on this host is recognised automatically.)
//! [host]
//! name = "mac-mini"          # how other machines show this one
//! address = "mac-mini.taildc0632.ts.net"
//! owns = ["dante/avio"]
//!
//! # Short names for devices, used in addresses.
//! [devices]
//! scarlett = "focusrite/P9H9Q9D240E9AA"
//!
//! # Your names for the things you use. Plain strings or detailed tables:
//! [names]
//! desktop-left = "dante/AVIOUSBC-0563aa/rx/Left"
//!
//! [names.guitar]
//! at = "focusrite/scarlett/input/1"
//! note = "direct in, all effects in software"
//! expect = { instrument = true, phantom = false }
//! forbid = ["phantom"]
//! ```

use crate::address::Address;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    env, fs, io,
    path::PathBuf,
};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostSection {
    /// This host's name, as other machines will show it. Defaults to the
    /// hostname, lowercased, without `.local`.
    #[serde(default)]
    name: Option<String>,
    /// Address other machines should use to reach this host's `xlr serve`
    /// during mutual pairing (`xlr pair`), e.g. `desktop.taildc0632.ts.net`.
    #[serde(default)]
    address: Option<String>,
    /// Dante devices attached to this host (for example a USB Dante adapter),
    /// as `dante/<device or alias>`.
    #[serde(default)]
    owns: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NameEntry {
    Address(String),
    Detailed(NameSpec),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameSpec {
    at: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    expect: Option<ExpectSpec>,
    #[serde(default)]
    locked: bool,
    #[serde(default)]
    forbid: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectSpec {
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    default: Option<bool>,
    #[serde(default)]
    phantom: Option<bool>,
    #[serde(default)]
    pad: Option<bool>,
    #[serde(default)]
    air: Option<bool>,
    #[serde(default)]
    instrument: Option<bool>,
    #[serde(default)]
    mute: Option<bool>,
    #[serde(default)]
    dim: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    host: HostSection,
    #[serde(default)]
    devices: BTreeMap<String, String>,
    #[serde(default)]
    names: BTreeMap<String, NameEntry>,
}

/// Expected Dante subscription for a receiver.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum ExpectedSource {
    Unsubscribed,
    Subscribed { device: String, channel: String },
}

/// Declared expectations for one named resource, checked by `xlr check`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Expect {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ExpectedSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phantom: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim: Option<bool>,
}

impl Expect {
    pub fn is_empty(&self) -> bool {
        self.source.is_none()
            && self.default.is_none()
            && self.phantom.is_none()
            && self.pad.is_none()
            && self.air.is_none()
            && self.instrument.is_none()
            && self.mute.is_none()
            && self.dim.is_none()
    }
}

/// One configured name together with its optional note, expectations, and
/// guardrails.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamedItem {
    pub address: Address,
    pub note: Option<String>,
    pub expect: Expect,
    pub locked: bool,
    pub forbid: Vec<String>,
}

/// Wire-serializable form of a host's named intent, sent inside `Setup`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostIntent {
    pub name: String,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Expect::is_empty")]
    pub expect: Expect,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid: Vec<String>,
}

/// A validated configuration.
#[derive(Default)]
pub struct Config {
    pub path: Option<PathBuf>,
    /// `(backend, alias)` → device identifier.
    devices: HashMap<(String, String), String>,
    /// Name → address, in name order.
    pub names: BTreeMap<String, Address>,
    /// Name → full item (address, note, expectations, guardrails).
    pub items: BTreeMap<String, NamedItem>,
    /// Dante device names this host owns, from `[host] owns`.
    pub owned_dante: Vec<String>,
    /// From `[host] name`.
    pub host_name: Option<String>,
    /// From `[host] address`.
    pub host_address: Option<String>,
}

impl Config {
    /// Loads the configuration; a missing file is an empty configuration.
    pub fn load() -> Result<Self, String> {
        let Some(path) = path() else {
            return Ok(Self::default());
        };
        match fs::read_to_string(&path) {
            Ok(text) => {
                let mut config =
                    Self::parse(&text).map_err(|error| format!("{}: {error}", path.display()))?;
                config.path = Some(path);
                Ok(config)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|error| error.to_string())?;
        let mut devices = HashMap::new();
        for (alias, target) in &file.devices {
            let (backend, device) = target
                .split_once('/')
                .filter(|(backend, device)| {
                    matches!(*backend, "dante" | "focusrite") && !device.is_empty() && !device.contains('/')
                })
                .ok_or_else(|| {
                    format!("device `{alias}` = `{target}` must be `dante/<device>` or `focusrite/<device>`")
                })?;
            devices.insert((backend.to_owned(), alias.clone()), device.to_owned());
        }
        let mut config = Self {
            path: None,
            devices,
            names: BTreeMap::new(),
            items: BTreeMap::new(),
            owned_dante: Vec::new(),
            host_name: None,
            host_address: None,
        };
        if let Some(name) = &file.host.name {
            if name.is_empty() || name.contains(['/', '@']) || name.contains(char::is_whitespace) {
                return Err(format!(
                    "[host] name `{name}` must be one word without `/` or `@`"
                ));
            }
            config.host_name = Some(name.clone());
        }
        if let Some(address) = &file.host.address {
            let trimmed = address.trim();
            if trimmed.is_empty()
                || trimmed.len() > 253
                || trimmed
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                return Err(format!(
                    "[host] address `{address}` must be a non-empty host or host:port without whitespace"
                ));
            }
            config.host_address = Some(trimmed.to_owned());
        }
        for owned in &file.host.owns {
            let device = owned
                .strip_prefix("dante/")
                .filter(|device| !device.is_empty() && !device.contains('/'))
                .ok_or_else(|| format!("[host] owns entry `{owned}` must be `dante/<device>`"))?;
            let device = config
                .devices
                .get(&("dante".to_owned(), device.to_owned()))
                .cloned()
                .unwrap_or_else(|| device.to_owned());
            config.owned_dante.push(device);
        }
        // Pass 1: parse all name addresses so expect.source can reference other names.
        for (name, entry) in &file.names {
            if name.contains('/') || name.contains('@') {
                return Err(format!("name `{name}` must not contain `/` or `@`"));
            }
            let raw = match entry {
                NameEntry::Address(text) => text.as_str(),
                NameEntry::Detailed(spec) => spec.at.as_str(),
            };
            let address = config
                .parse_address(raw)
                .map_err(|error| format!("name `{name}`: {error}"))?;
            config.names.insert(name.clone(), address);
        }
        // Pass 2: validate notes, expectations, and guardrails against each address kind.
        for (name, entry) in &file.names {
            let address = config.names[name].clone();
            let item = match entry {
                NameEntry::Address(_) => NamedItem {
                    address,
                    note: None,
                    expect: Expect::default(),
                    locked: false,
                    forbid: Vec::new(),
                },
                NameEntry::Detailed(spec) => {
                    let expect = match &spec.expect {
                        Some(raw) => config
                            .parse_expect(&address, raw)
                            .map_err(|error| format!("name `{name}`: {error}"))?,
                        None => Expect::default(),
                    };
                    let mut forbid = Vec::with_capacity(spec.forbid.len());
                    for rule in &spec.forbid {
                        validate_forbid(&address, rule)
                            .map_err(|error| format!("name `{name}`: {error}"))?;
                        if !forbid.contains(rule) {
                            forbid.push(rule.clone());
                        }
                    }
                    forbid.sort();
                    NamedItem {
                        address,
                        note: spec
                            .note
                            .as_deref()
                            .map(str::trim)
                            .and_then(|note| (!note.is_empty()).then(|| note.to_owned())),
                        expect,
                        locked: spec.locked,
                        forbid,
                    }
                }
            };
            config.items.insert(name.clone(), item);
        }
        Ok(config)
    }

    fn parse_expect(&self, address: &Address, spec: &ExpectSpec) -> Result<Expect, String> {
        let mut expect = Expect::default();
        if let Some(raw_source) = &spec.source {
            if !matches!(address, Address::DanteRx { .. }) {
                return Err("`expect.source` is only valid on a Dante receiver".to_owned());
            }
            expect.source = Some(self.resolve_expected_source(raw_source)?);
        }
        if let Some(default) = spec.default {
            if !matches!(
                address,
                Address::PipewireSink { .. } | Address::PipewireSource { .. }
            ) {
                return Err(
                    "`expect.default` is only valid on a PipeWire sink or source".to_owned(),
                );
            }
            expect.default = Some(default);
        }
        let is_focusrite_input = matches!(address, Address::FocusriteInput { .. });
        for (field, value) in [
            ("phantom", spec.phantom),
            ("pad", spec.pad),
            ("air", spec.air),
            ("instrument", spec.instrument),
        ] {
            if value.is_some() && !is_focusrite_input {
                return Err(format!(
                    "`expect.{field}` is only valid on a Focusrite input"
                ));
            }
        }
        expect.phantom = spec.phantom;
        expect.pad = spec.pad;
        expect.air = spec.air;
        expect.instrument = spec.instrument;

        let is_focusrite_monitor = matches!(address, Address::FocusriteMonitor { .. });
        for (field, value) in [("mute", spec.mute), ("dim", spec.dim)] {
            if value.is_some() && !is_focusrite_monitor {
                return Err(format!(
                    "`expect.{field}` is only valid on a Focusrite monitor"
                ));
            }
        }
        expect.mute = spec.mute;
        expect.dim = spec.dim;
        Ok(expect)
    }

    fn resolve_expected_source(&self, text: &str) -> Result<ExpectedSource, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            return Ok(ExpectedSource::Unsubscribed);
        }
        if let Some(address) = self.names.get(trimmed) {
            return match address {
                Address::DanteTx { device, channel } => Ok(ExpectedSource::Subscribed {
                    device: device.clone(),
                    channel: channel.clone(),
                }),
                other => Err(format!(
                    "`expect.source = \"{trimmed}\"` resolves to {other}, not a Dante transmitter"
                )),
            };
        }
        if trimmed.starts_with("dante/") {
            return match self.parse_address(trimmed)? {
                Address::DanteTx { device, channel } => {
                    Ok(ExpectedSource::Subscribed { device, channel })
                }
                other => Err(format!(
                    "`expect.source = \"{trimmed}\"` is {other}, not a Dante transmitter"
                )),
            };
        }
        if let Some((channel, device)) = trimmed.rsplit_once('@')
            && !channel.is_empty()
            && !device.is_empty()
        {
            let device = self
                .devices
                .get(&("dante".to_owned(), device.to_owned()))
                .cloned()
                .unwrap_or_else(|| device.to_owned());
            return Ok(ExpectedSource::Subscribed {
                device,
                channel: channel.to_owned(),
            });
        }
        Err(format!(
            "`expect.source = \"{trimmed}\"` must be \"none\", a Dante tx name, `dante/<device>/tx/<channel>`, or `<channel>@<device>`"
        ))
    }

    /// Parses an address, resolving device aliases.
    pub fn parse_address(&self, text: &str) -> Result<Address, String> {
        Address::parse(text, &|backend, alias| {
            self.devices
                .get(&(backend.to_owned(), alias.to_owned()))
                .cloned()
        })
    }

    /// Every name for `address`, in name order.
    pub fn names_for(&self, address: &Address) -> Vec<String> {
        self.names
            .iter()
            .filter(|(_, target)| *target == address)
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Exports this host's configured names, notes, expectations, and
    /// guardrails for `Setup`.
    pub fn host_intent(&self) -> Vec<HostIntent> {
        self.items
            .iter()
            .map(|(name, item)| HostIntent {
                name: name.clone(),
                address: item.address.to_string(),
                note: item.note.clone(),
                expect: item.expect.clone(),
                locked: item.locked,
                forbid: item.forbid.clone(),
            })
            .collect()
    }

    /// Checks whether modifying `address` (optionally with a forbidden action
    /// key such as `"clear"` or `"phantom"`) violates any local guardrail.
    pub fn check_guardrails(&self, address: &Address, action: Option<&str>) -> Result<(), String> {
        for (name, item) in &self.items {
            if &item.address != address {
                continue;
            }
            if item.locked {
                let note = item
                    .note
                    .as_deref()
                    .map_or_else(String::new, |note| format!(" ({note})"));
                return Err(format!(
                    "guardrail: `{name}` ({address}) is locked in xlr.toml{note}"
                ));
            }
            if let Some(action) = action
                && item.forbid.iter().any(|rule| rule == action)
            {
                let note = item
                    .note
                    .as_deref()
                    .map_or_else(String::new, |note| format!(" ({note})"));
                return Err(format!(
                    "guardrail: `{action}` is forbidden on `{name}` ({address}) in xlr.toml{note}"
                ));
            }
        }
        Ok(())
    }
}

fn validate_forbid(address: &Address, rule: &str) -> Result<(), String> {
    let valid: &[&str] = match address {
        Address::FocusriteInput { .. } => &["phantom", "pad", "air", "instrument"],
        Address::FocusriteMonitor { .. } => &["mute", "dim"],
        Address::DanteRx { .. } => &["clear"],
        Address::DanteTx { .. } | Address::PipewireSink { .. } | Address::PipewireSource { .. } => {
            &[]
        }
    };
    if valid.contains(&rule) {
        Ok(())
    } else if valid.is_empty() {
        Err(format!(
            "`forbid = [\"{rule}\"]` is not supported on {address}; use `locked = true` instead"
        ))
    } else {
        Err(format!(
            "unknown `forbid` rule `{rule}` for {address} (expected one of: {})",
            valid.join(", ")
        ))
    }
}

fn path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("XLR_CONFIG") {
        return Some(PathBuf::from(path));
    }
    Some(home()?.join("xlr.toml"))
}

/// This host's name: `[host] name` from its configuration, or else its
/// hostname, lowercased and without `.local`.
pub fn host_name() -> String {
    Config::load()
        .ok()
        .and_then(|config| config.host_name)
        .unwrap_or_else(default_host_name)
}

/// This host's configured serve address (`[host] address`), if set.
pub fn host_address() -> Option<String> {
    Config::load().ok().and_then(|config| config.host_address)
}

fn default_host_name() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|name| name.trim().trim_end_matches(".local").to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "this-host".to_owned())
}

/// This machine's xlr directory: `$XLR_HOME`, or `~/.config/xlr`. It holds
/// `xlr.toml`, the identity, known hosts, and approved peers.
pub fn home() -> Option<PathBuf> {
    if let Some(home) = env::var_os("XLR_HOME") {
        return Some(PathBuf::from(home));
    }
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("xlr"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
        [devices]
        scarlett = "focusrite/P9H9"

        [names]
        guitar = "focusrite/scarlett/input/1"
        desktop-left = "dante/AVIOUSBC-0563aa/rx/Left"
        also-left = "dante/AVIOUSBC-0563aa/rx/Left"
    "#;

    #[test]
    fn names_resolve_through_device_aliases() {
        let config = Config::parse(SAMPLE).unwrap();
        assert_eq!(
            config.names["guitar"],
            Address::FocusriteInput {
                device: "P9H9".to_owned(),
                input: 1
            }
        );
        let left = config.names["desktop-left"].clone();
        assert_eq!(config.names_for(&left), ["also-left", "desktop-left"]);
    }

    #[test]
    fn detailed_names_parse_notes_expectations_and_guardrails() {
        let config = Config::parse(
            r#"
            [devices]
            scarlett = "focusrite/P9H9"
            avio = "dante/AVIOUSBC-0563aa"
            via = "dante/saavys-Mac-mini"

            [names]
            mac-send-left = "dante/via/tx/Scarlett 18i20:Channel 9"

            [names.guitar]
            at = "focusrite/scarlett/input/1"
            note = "direct in, all effects in software"
            expect = { instrument = true, phantom = false }
            forbid = ["phantom"]

            [names.desktop-in-left]
            at = "dante/avio/rx/Left"
            expect = { source = "mac-send-left" }
            locked = true

            [names.desktop-out]
            at = "pipewire/sink/alsa_output.usb-Audinate.analog-stereo"
            expect = { default = true }
            "#,
        )
        .unwrap();

        let guitar = &config.items["guitar"];
        assert_eq!(
            guitar.note.as_deref(),
            Some("direct in, all effects in software")
        );
        assert_eq!(guitar.expect.instrument, Some(true));
        assert_eq!(guitar.expect.phantom, Some(false));
        assert_eq!(guitar.forbid, ["phantom"]);

        let rx = &config.items["desktop-in-left"];
        assert!(rx.locked);
        assert_eq!(
            rx.expect.source,
            Some(ExpectedSource::Subscribed {
                device: "saavys-Mac-mini".to_owned(),
                channel: "Scarlett 18i20:Channel 9".to_owned(),
            })
        );

        let rx_addr = rx.address.clone();
        assert!(config.check_guardrails(&rx_addr, None).is_err());
        let guitar_addr = guitar.address.clone();
        assert!(
            config
                .check_guardrails(&guitar_addr, Some("phantom"))
                .is_err()
        );
        assert!(config.check_guardrails(&guitar_addr, Some("pad")).is_ok());
    }

    #[test]
    fn mismatched_expectations_and_forbid_rules_are_rejected() {
        for text in [
            "[names.a]\nat = \"dante/dev/rx/Left\"\nexpect = { instrument = true }",
            "[names.a]\nat = \"focusrite/P9/input/1\"\nexpect = { source = \"none\" }",
            "[names.a]\nat = \"focusrite/P9/input/1\"\nexpect = { default = true }",
            "[names.a]\nat = \"focusrite/P9/input/1\"\nexpect = { mute = false }",
            "[names.a]\nat = \"focusrite/P9/input/1\"\nforbid = [\"clear\"]",
            "[names.a]\nat = \"dante/dev/rx/Left\"\nexpect = { source = \"not-a-source\" }",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn invalid_configuration_is_rejected_with_context() {
        for text in [
            "[names]\nguitar = \"nowhere\"",
            "[names]\n\"a/b\" = \"focusrite/x/monitor\"",
            "[devices]\nx = \"pipewire/y\"",
            "[typo]\nx = 1",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn owned_devices_resolve_aliases() {
        let config = Config::parse(
            "[host]\nowns = [\"dante/avio\", \"dante/Other-1\"]\n[devices]\navio = \"dante/AVIO-1\"",
        )
        .unwrap();
        assert_eq!(config.owned_dante, ["AVIO-1", "Other-1"]);
        assert!(Config::parse("[host]\nowns = [\"focusrite/x\"]").is_err());
    }

    #[test]
    fn host_names_are_single_words() {
        let config = Config::parse("[host]\nname = \"mac-mini\"").unwrap();
        assert_eq!(config.host_name.as_deref(), Some("mac-mini"));
        for bad in ["\"\"", "\"a b\"", "\"a/b\""] {
            assert!(
                Config::parse(&format!("[host]\nname = {bad}")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn host_address_is_validated() {
        let config = Config::parse("[host]\naddress = \"desktop.taildc0632.ts.net:7373\"").unwrap();
        assert_eq!(
            config.host_address.as_deref(),
            Some("desktop.taildc0632.ts.net:7373")
        );
        for bad in ["\"\"", "\"   \"", "\"bad host\""] {
            assert!(
                Config::parse(&format!("[host]\naddress = {bad}")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn empty_configuration_is_valid() {
        assert!(Config::parse("").unwrap().names.is_empty());
    }
}
