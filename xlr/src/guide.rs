//! `xlr agent-guide`: single-call vocabulary, JSON contract, and safe workflow
//! for AI agents.

use crate::config::{Config, HostIntent};
use serde::Serialize;
use std::fmt::Write as _;

#[derive(Serialize)]
pub struct AgentGuide {
    pub version: &'static str,
    pub workflow: Vec<&'static str>,
    pub conventions: Vec<&'static str>,
    pub addresses: Vec<AddressForm>,
    pub commands: Vec<CommandDoc>,
    pub local_config: Option<String>,
    pub local_names: Vec<HostIntent>,
}

#[derive(Serialize)]
pub struct AddressForm {
    pub pattern: &'static str,
    pub example: &'static str,
    pub meaning: &'static str,
}

#[derive(Serialize)]
pub struct CommandDoc {
    pub command: &'static str,
    pub purpose: &'static str,
    pub mutates: bool,
}

pub fn build(config: &Config) -> AgentGuide {
    AgentGuide {
        version: env!("CARGO_PKG_VERSION"),
        workflow: vec![
            "1. Inspect: `xlr status --json` (read-only merged view of Dante + all paired hosts)",
            "2. Check intent: `xlr check --json` (diffs live state against declared expectations and notes)",
            "3. Diagnose: `xlr trace <name-or-stream> --json` (follows PipeWire <-> Dante <-> interface hops and surfaces breaks)",
            "4. Preview: pass `--dry-run --json` before any write (`xlr route <rx> <tx> --dry-run --json`)",
            "5. Apply and verify: run the write command; xlr reads hardware back and restores prior state on failed verification",
        ],
        conventions: vec![
            "Every command accepts `--json` for stable machine-readable output.",
            "Exit code 0 means success (or zero drift on `xlr check`); non-zero means error, missing name, drift, or unconfirmed write.",
            "`unavailable` means an expected condition (for example, Focusrite Control holds USB or a peer awaits pairing); `error` means an unexpected failure.",
            "Guardrails (`locked = true`, `forbid = [...]`) in `xlr.toml` are enforced before hardware writes.",
            "Prefer user-defined names from `local_names` (or `xlr status --json`) over raw vendor channel names.",
        ],
        addresses: vec![
            AddressForm {
                pattern: "dante/<device>/rx/<channel>",
                example: "dante/AVIOUSBC-0563aa/rx/Left",
                meaning: "Dante receiver channel (by name or 1-based number)",
            },
            AddressForm {
                pattern: "dante/<device>/tx/<channel>",
                example: "dante/saavys-Mac-mini/tx/Scarlett 18i20:Channel 9",
                meaning: "Dante transmitter channel",
            },
            AddressForm {
                pattern: "focusrite/<device>/input/<n>",
                example: "focusrite/scarlett/input/1",
                meaning: "Focusrite input channel (1-based)",
            },
            AddressForm {
                pattern: "focusrite/<device>/monitor",
                example: "focusrite/scarlett/monitor",
                meaning: "Focusrite monitor mute/dim section",
            },
            AddressForm {
                pattern: "pipewire/sink/<node>",
                example: "pipewire/sink/alsa_output.usb-Audinate_Dante_USB_I_O_Module-00.analog-stereo",
                meaning: "PipeWire output (sink) node",
            },
            AddressForm {
                pattern: "pipewire/source/<node>",
                example: "pipewire/source/alsa_input.usb-Audinate_Dante_USB_I_O_Module-00.analog-stereo",
                meaning: "PipeWire input (source) node",
            },
        ],
        commands: vec![
            CommandDoc {
                command: "xlr status [--local] [--json]",
                purpose: "Full merged view of Dante, Focusrite, PipeWire, and configured intent across paired hosts",
                mutates: false,
            },
            CommandDoc {
                command: "xlr check [--local] [--json]",
                purpose: "Compare live hardware against declared names and expectations across hosts",
                mutates: false,
            },
            CommandDoc {
                command: "xlr trace <target> [--local] [--json]",
                purpose: "Trace a signal path end to end from a name, address, channel@device, or PipeWire stream",
                mutates: false,
            },
            CommandDoc {
                command: "xlr route <receiver> <source> [--dry-run] [--json]",
                purpose: "Change one Dante receiver subscription (or `--clear`), with read-back verification and restore-on-failure",
                mutates: true,
            },
            CommandDoc {
                command: "xlr names [--json]",
                purpose: "Check local xlr.toml names against live hardware",
                mutates: false,
            },
            CommandDoc {
                command: "xlr id [--json] | xlr hosts [--json] | xlr peers [--json]",
                purpose: "Inspect host identity, paired hosts, and approved/pending peers",
                mutates: false,
            },
            CommandDoc {
                command: "xlr agent-guide [--json]",
                purpose: "Print this guide together with local names, notes, and guardrails",
                mutates: false,
            },
        ],
        local_config: config.path.as_ref().map(|path| path.display().to_string()),
        local_names: config.host_intent(),
    }
}

impl AgentGuide {
    pub fn render(&self) -> String {
        let mut out = format!(
            "# xlr agent guide (v{})\n\n## Safe workflow\n",
            self.version
        );
        for step in &self.workflow {
            let _ = writeln!(out, "{step}");
        }
        let _ = writeln!(out, "\n## Conventions");
        for item in &self.conventions {
            let _ = writeln!(out, "- {item}");
        }
        let _ = writeln!(out, "\n## Canonical addresses");
        for form in &self.addresses {
            let _ = writeln!(
                out,
                "- `{}`: {} (e.g. `{}`)",
                form.pattern, form.meaning, form.example
            );
        }
        let _ = writeln!(out, "\n## Commands");
        for cmd in &self.commands {
            let tag = if cmd.mutates {
                "[writes]"
            } else {
                "[read-only]"
            };
            let _ = writeln!(out, "- `{}` {tag}: {}", cmd.command, cmd.purpose);
        }
        if !self.local_names.is_empty() {
            let _ = writeln!(
                out,
                "\n## Local names ({})",
                self.local_config.as_deref().unwrap_or("xlr.toml")
            );
            for item in &self.local_names {
                let mut extras = Vec::new();
                if item.locked {
                    extras.push("locked".to_owned());
                }
                if !item.forbid.is_empty() {
                    extras.push(format!("forbid: {}", item.forbid.join(", ")));
                }
                if let Some(note) = &item.note {
                    extras.push(note.clone());
                }
                let suffix = if extras.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", extras.join("; "))
                };
                let _ = writeln!(out, "- `{}` -> `{}`{suffix}", item.name, item.address);
            }
        }
        out
    }
}
