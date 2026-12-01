//! `xlr agent-guide`: single-call vocabulary, JSON contract, and safe workflow
//! for AI agents.

use crate::{
    config::{Config, HostIntent},
    ui::Palette,
};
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
                command: "xlr route <receiver> <source> [--host <h>] [--dry-run] [--json]",
                purpose: "Change one Dante receiver subscription (or `--clear`), read-back verified and journaled",
                mutates: true,
            },
            CommandDoc {
                command: "xlr default <target> [--host <h>] [--dry-run] [--json]",
                purpose: "Set the default PipeWire sink or source, read-back verified and journaled",
                mutates: true,
            },
            CommandDoc {
                command: "xlr undo [--host <h>] [--dry-run] [--json]",
                purpose: "Revert the most recent journaled change on this host or a paired host",
                mutates: true,
            },
            CommandDoc {
                command: "xlr history [--limit <n>] [--json]",
                purpose: "Show recent journaled changes on this host",
                mutates: false,
            },
            CommandDoc {
                command: "xlr snapshot <scene> [--description <text>] [--local] [--json]",
                purpose: "Save current Dante routes and per-host PipeWire defaults to a TOML scene",
                mutates: false,
            },
            CommandDoc {
                command: "xlr apply <scene> [--dry-run] [--local] [--json]",
                purpose: "Preview or apply a TOML scene across Dante routes and PipeWire defaults",
                mutates: true,
            },
            CommandDoc {
                command: "xlr scenes [--json]",
                purpose: "List saved scenes in `~/.config/xlr/scenes/`",
                mutates: false,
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
    pub fn render_styled(&self, ui: Palette) -> String {
        let mut out = format!(
            "{}\n\n",
            ui.section("xlr agent guide", Some(&format!("v{}", self.version)))
        );
        let _ = writeln!(out, "{}", ui.subhead("Safe workflow"));
        for step in &self.workflow {
            let _ = writeln!(out, "  {step}");
        }
        let _ = writeln!(out, "\n{}", ui.subhead("Conventions"));
        for item in &self.conventions {
            let _ = writeln!(out, "  {} {item}", ui.dim("·"));
        }
        let _ = writeln!(out, "\n{}", ui.subhead("Canonical addresses"));
        let pat_width = self
            .addresses
            .iter()
            .map(|f| f.pattern.chars().count())
            .max()
            .unwrap_or(0);
        for form in &self.addresses {
            let pat = Palette::pad_right(
                &ui.cyan(form.pattern),
                form.pattern.chars().count(),
                pat_width,
            );
            let _ = writeln!(
                out,
                "  {pat}  {}  {}",
                form.meaning,
                ui.dim(&format!("e.g. {}", form.example))
            );
        }
        let _ = writeln!(out, "\n{}", ui.subhead("Commands"));
        let cmd_width = self
            .commands
            .iter()
            .map(|c| c.command.chars().count())
            .max()
            .unwrap_or(0);
        for cmd in &self.commands {
            let cmd_col = Palette::pad_right(
                &ui.bold(cmd.command),
                cmd.command.chars().count(),
                cmd_width,
            );
            let tag = if cmd.mutates {
                ui.yellow("writes   ")
            } else {
                ui.dim("read-only")
            };
            let _ = writeln!(out, "  {cmd_col}  {tag}  {}", cmd.purpose);
        }
        if !self.local_names.is_empty() {
            let _ = writeln!(
                out,
                "\n{}",
                ui.subhead(&format!(
                    "Local names ({})",
                    self.local_config.as_deref().unwrap_or("xlr.toml")
                ))
            );
            let name_width = self
                .local_names
                .iter()
                .map(|item| item.name.chars().count())
                .max()
                .unwrap_or(0);
            for item in &self.local_names {
                let name_col =
                    Palette::pad_right(&ui.cyan(&item.name), item.name.chars().count(), name_width);
                let mut extras = Vec::new();
                if item.locked {
                    extras.push(ui.magenta("locked"));
                }
                if !item.forbid.is_empty() {
                    extras.push(ui.yellow(&format!("forbid: {}", item.forbid.join(", "))));
                }
                if let Some(note) = &item.note {
                    extras.push(ui.dim(note));
                }
                let suffix = if extras.is_empty() {
                    String::new()
                } else {
                    format!("  {}", extras.join("  "))
                };
                let _ = writeln!(
                    out,
                    "  {name_col}  {} {}{suffix}",
                    ui.dim("→"),
                    ui.dim(&item.address)
                );
            }
        }
        out
    }
}
