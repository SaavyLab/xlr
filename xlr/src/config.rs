//! This host's configuration: `$XLR_CONFIG`, or `~/.config/xlr/xlr.toml`.
//!
//! ```toml
//! # Dante devices attached to this host, such as a USB Dante adapter.
//! # (Dante Via running on this host is recognised automatically.)
//! [host]
//! name = "mac-mini"          # how other machines show this one
//! owns = ["dante/avio"]
//!
//! # Short names for devices, used in addresses.
//! [devices]
//! scarlett = "focusrite/P9H9Q9D240E9AA"
//!
//! # Your names for the things you use.
//! [names]
//! guitar = "focusrite/scarlett/input/1"
//! desktop-left = "dante/AVIOUSBC-0563aa/rx/Left"
//! ```

use crate::address::Address;
use serde::Deserialize;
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

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    host: HostSection,
    #[serde(default)]
    devices: BTreeMap<String, String>,
    #[serde(default)]
    names: BTreeMap<String, String>,
}

/// A validated configuration.
#[derive(Default)]
pub struct Config {
    pub path: Option<PathBuf>,
    /// `(backend, alias)` → device identifier.
    devices: HashMap<(String, String), String>,
    /// Name → address, in name order.
    pub names: BTreeMap<String, Address>,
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
        for (name, text) in &file.names {
            if name.contains('/') || name.contains('@') {
                return Err(format!("name `{name}` must not contain `/` or `@`"));
            }
            let address = config
                .parse_address(text)
                .map_err(|error| format!("name `{name}`: {error}"))?;
            config.names.insert(name.clone(), address);
        }
        Ok(config)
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
