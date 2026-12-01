//! Declarative audio scenes: snapshot live studio state to TOML and apply it
//! back with diff previews, guardrails, read-back verification, and journaling.

use crate::{
    address::Address,
    config::Config,
    control,
    dante::{self, DanteStatus, Source},
    pipewire::DefaultOutcome,
    remote::{self, Request},
    route::Outcome as RouteOutcome,
    studio::Studio,
    ui::Palette,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub const SCENE_VERSION: u32 = 1;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Dante receiver → transmitter mappings. An empty string (`""`) clears
    /// the receiver's subscription.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dante: BTreeMap<String, String>,
    /// Per-host local audio state (PipeWire defaults, etc.).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hosts: BTreeMap<String, HostScene>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostScene {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipewire: Option<PipewireScene>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PipewireScene {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_sink: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_source: Option<String>,
}

fn default_version() -> u32 {
    SCENE_VERSION
}

#[derive(Serialize)]
pub struct SnapshotReport {
    pub path: String,
    pub dante_routes: usize,
    pub hosts: usize,
    pub warnings: Vec<String>,
    pub scene: Scene,
}

#[derive(Serialize)]
pub struct SceneSummary {
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub dante_routes: usize,
    pub host_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepStatus {
    Unchanged,
    WouldChange,
    Applied,
    Skipped,
    Failed,
}

#[derive(Serialize)]
pub struct StepReport {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub target: String,
    pub requested: String,
    pub status: StepStatus,
    pub detail: String,
    pub ok: bool,
}

#[derive(Serialize)]
pub struct ApplyReport {
    pub path: String,
    pub dry_run: bool,
    pub steps: Vec<StepReport>,
    pub ok: bool,
}

impl Scene {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|error| format!("cannot read scene `{}`: {error}", path.display()))?;
        let scene: Scene = toml::from_str(&text)
            .map_err(|error| format!("invalid scene `{}`: {error}", path.display()))?;
        if scene.version != SCENE_VERSION {
            return Err(format!(
                "unsupported scene version {} in `{}` (expected {SCENE_VERSION})",
                scene.version,
                path.display()
            ));
        }
        Ok(scene)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create `{}`: {error}", parent.display()))?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|error| format!("cannot serialize scene: {error}"))?;
        let text = format!("# Declarative xlr audio scene\n{body}");
        write_atomic(path, &text)
    }

    pub fn from_studio(studio: &Studio, description: Option<String>) -> (Self, Vec<String>) {
        let mut scene = Scene {
            version: SCENE_VERSION,
            description,
            dante: BTreeMap::new(),
            hosts: BTreeMap::new(),
        };
        let mut warnings = Vec::new();

        if let Some(error) = &studio.dante.error {
            warnings.push(format!("Dante discovery failed: {error}"));
        }
        for device in &studio.dante.devices {
            if let Some(error) = &device.error {
                warnings.push(format!(
                    "skipped Dante device `{}` (incomplete read: {error})",
                    device.name
                ));
                continue;
            }
            for rx in &device.receivers {
                if rx.source.as_ref().is_some_and(|s| s.local) {
                    continue;
                }
                let rx_key = rx.names.first().cloned().unwrap_or_else(|| {
                    let ch = rx.name.clone().unwrap_or_else(|| rx.channel.to_string());
                    format!("{ch}@{}", device.name)
                });
                match &rx.source {
                    Some(source) => {
                        let tx_val = source
                            .names
                            .first()
                            .cloned()
                            .unwrap_or_else(|| format!("{}@{}", source.channel, source.device));
                        scene.dante.insert(rx_key, tx_val);
                    }
                    None if !rx.names.is_empty() => {
                        scene.dante.insert(rx_key, String::new());
                    }
                    None => {}
                }
            }
        }

        for host in &studio.hosts {
            if let Some(error) = &host.error {
                warnings.push(format!("skipped host `{}`: {error}", host.name));
                continue;
            }
            if let Some(reason) = &host.unavailable {
                warnings.push(format!("skipped host `{}` ({reason})", host.name));
                continue;
            }
            let Some(pw) = &host.pipewire else {
                continue;
            };
            if pw.unavailable.is_some() || pw.error.is_some() {
                if let Some(error) = &pw.error {
                    warnings.push(format!("PipeWire error on `{}`: {error}", host.name));
                }
                continue;
            }
            let default_sink = pw
                .outputs
                .iter()
                .find(|e| e.default)
                .map(|e| e.names.first().cloned().unwrap_or_else(|| e.node.clone()));
            let default_source = pw
                .inputs
                .iter()
                .find(|e| e.default)
                .map(|e| e.names.first().cloned().unwrap_or_else(|| e.node.clone()));
            if default_sink.is_some() || default_source.is_some() {
                scene.hosts.insert(
                    host.name.clone(),
                    HostScene {
                        pipewire: Some(PipewireScene {
                            default_sink,
                            default_source,
                        }),
                    },
                );
            }
        }

        (scene, warnings)
    }
}

pub fn scenes_dir(home: &Path) -> PathBuf {
    home.join("scenes")
}

/// Resolves either a bare scene name (stored in `<home>/scenes/<name>.toml`)
/// or an explicit file path (containing a separator or ending with `.toml`).
pub fn resolve_scene_path(home: &Path, spec: &str) -> Result<PathBuf, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("scene name cannot be empty".to_owned());
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.ends_with(".toml") {
        return Ok(PathBuf::from(trimmed));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(format!("invalid scene name `{trimmed}`"));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "scene name `{trimmed}` may only contain letters, digits, `-`, and `_` (or pass a `.toml` path)"
        ));
    }
    Ok(scenes_dir(home).join(format!("{trimmed}.toml")))
}

pub fn snapshot(
    studio: &Studio,
    home: &Path,
    spec: &str,
    description: Option<String>,
) -> Result<SnapshotReport, String> {
    let path = resolve_scene_path(home, spec)?;
    let (scene, warnings) = Scene::from_studio(studio, description);
    scene.save(&path)?;
    Ok(SnapshotReport {
        path: path.display().to_string(),
        dante_routes: scene.dante.len(),
        hosts: scene.hosts.len(),
        warnings,
        scene,
    })
}

pub fn list(home: &Path) -> Result<Vec<SceneSummary>, String> {
    let dir = scenes_dir(home);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("toml"))
        .collect();
    paths.sort();

    let mut summaries = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("(unnamed)")
            .to_owned();
        match Scene::load(&path) {
            Ok(scene) => summaries.push(SceneSummary {
                name,
                path: path.display().to_string(),
                description: scene.description,
                dante_routes: scene.dante.len(),
                host_count: scene.hosts.len(),
                error: None,
            }),
            Err(error) => summaries.push(SceneSummary {
                name,
                path: path.display().to_string(),
                description: None,
                dante_routes: 0,
                host_count: 0,
                error: Some(error),
            }),
        }
    }
    Ok(summaries)
}

pub fn apply(
    config: &Config,
    home: &Path,
    options: &dante::Options,
    studio: Option<&Studio>,
    spec: &str,
    dry_run: bool,
    local_only: bool,
) -> Result<ApplyReport, String> {
    let path = resolve_scene_path(home, spec)?;
    let scene = Scene::load(&path)?;
    let local_name = remote::hostname();
    let mut steps = Vec::new();

    for (rx, tx) in &scene.dante {
        let tx_opt = if tx.is_empty() {
            None
        } else {
            Some(tx.as_str())
        };
        let requested_label = tx_opt.unwrap_or("(clear)").to_owned();

        // Fast path: if an upfront studio snapshot definitively confirms this
        // receiver already has the exact desired subscription, avoid repeating
        // mDNS discovery per unchanged route.
        if let Some(studio) = studio
            && matches_dante_state(&studio.dante, config, rx, tx_opt) == Some(true)
        {
            steps.push(StepReport {
                kind: "dante".to_owned(),
                host: None,
                target: rx.clone(),
                requested: requested_label.clone(),
                status: StepStatus::Unchanged,
                detail: format!("already ← {requested_label}"),
                ok: true,
            });
            continue;
        }

        match control::route_local(
            options,
            config,
            Some(home),
            "cli:scene",
            rx,
            tx_opt,
            dry_run,
        ) {
            Ok(outcome) => steps.push(route_step(rx, &requested_label, &outcome)),
            Err(error) => steps.push(StepReport {
                kind: "dante".to_owned(),
                host: None,
                target: rx.clone(),
                requested: requested_label,
                status: StepStatus::Failed,
                detail: error,
                ok: false,
            }),
        }
    }

    for (host_name, host_scene) in &scene.hosts {
        let Some(pw) = &host_scene.pipewire else {
            continue;
        };
        let is_local = host_name == &local_name || host_name == "local";
        for (slot, maybe_target) in [
            ("default-sink", pw.default_sink.as_deref()),
            ("default-source", pw.default_source.as_deref()),
        ] {
            let Some(target) = maybe_target else {
                continue;
            };
            if is_local {
                match control::pipewire_default_local(
                    config,
                    Some(home),
                    "cli:scene",
                    target,
                    dry_run,
                ) {
                    Ok(outcome) => {
                        steps.push(pipewire_step(host_name, slot, target, &outcome));
                    }
                    Err(error) => steps.push(StepReport {
                        kind: "pipewire".to_owned(),
                        host: Some(host_name.clone()),
                        target: slot.to_owned(),
                        requested: target.to_owned(),
                        status: StepStatus::Failed,
                        detail: error,
                        ok: false,
                    }),
                }
            } else if local_only {
                steps.push(StepReport {
                    kind: "pipewire".to_owned(),
                    host: Some(host_name.clone()),
                    target: slot.to_owned(),
                    requested: target.to_owned(),
                    status: StepStatus::Skipped,
                    detail: "skipped (--local)".to_owned(),
                    ok: true,
                });
            } else {
                let request = Request::PipewireDefault {
                    target: target.to_owned(),
                    dry_run,
                };
                match control::call_remote(home, host_name, &request).and_then(|value| {
                    serde_json::from_value::<DefaultOutcome>(value)
                        .map_err(|error| format!("bad response from `{host_name}`: {error}"))
                }) {
                    Ok(outcome) => {
                        steps.push(pipewire_step(host_name, slot, target, &outcome));
                    }
                    Err(error) => steps.push(StepReport {
                        kind: "pipewire".to_owned(),
                        host: Some(host_name.clone()),
                        target: slot.to_owned(),
                        requested: target.to_owned(),
                        status: StepStatus::Failed,
                        detail: error,
                        ok: false,
                    }),
                }
            }
        }
    }

    let ok = steps.iter().all(|step| step.ok);
    Ok(ApplyReport {
        path: path.display().to_string(),
        dry_run,
        steps,
        ok,
    })
}

fn route_step(rx: &str, requested_label: &str, outcome: &RouteOutcome) -> StepReport {
    let show = |source: &Option<Source>| match source {
        Some(s) => format!("{}@{}", s.channel, s.device),
        None => "(nothing)".to_owned(),
    };
    if outcome.before == outcome.requested {
        StepReport {
            kind: "dante".to_owned(),
            host: None,
            target: rx.to_owned(),
            requested: requested_label.to_owned(),
            status: StepStatus::Unchanged,
            detail: format!("already ← {}", show(&outcome.requested)),
            ok: true,
        }
    } else if outcome.dry_run {
        StepReport {
            kind: "dante".to_owned(),
            host: None,
            target: rx.to_owned(),
            requested: requested_label.to_owned(),
            status: StepStatus::WouldChange,
            detail: format!("{} → {}", show(&outcome.before), show(&outcome.requested)),
            ok: true,
        }
    } else if outcome.ok {
        StepReport {
            kind: "dante".to_owned(),
            host: None,
            target: rx.to_owned(),
            requested: requested_label.to_owned(),
            status: StepStatus::Applied,
            detail: format!("{} → {}", show(&outcome.before), show(&outcome.after)),
            ok: true,
        }
    } else {
        let reason = outcome
            .write_error
            .clone()
            .unwrap_or_else(|| format!("read back {}", show(&outcome.after)));
        StepReport {
            kind: "dante".to_owned(),
            host: None,
            target: rx.to_owned(),
            requested: requested_label.to_owned(),
            status: StepStatus::Failed,
            detail: reason,
            ok: false,
        }
    }
}

fn pipewire_step(host: &str, slot: &str, target: &str, outcome: &DefaultOutcome) -> StepReport {
    let before = outcome.before.as_deref().unwrap_or("(none)");
    if outcome.before.as_deref() == Some(outcome.requested.as_str()) {
        StepReport {
            kind: "pipewire".to_owned(),
            host: Some(host.to_owned()),
            target: slot.to_owned(),
            requested: target.to_owned(),
            status: StepStatus::Unchanged,
            detail: format!("already {target}"),
            ok: true,
        }
    } else if outcome.dry_run {
        StepReport {
            kind: "pipewire".to_owned(),
            host: Some(host.to_owned()),
            target: slot.to_owned(),
            requested: target.to_owned(),
            status: StepStatus::WouldChange,
            detail: format!("{before} → {}", outcome.requested),
            ok: true,
        }
    } else if outcome.ok {
        StepReport {
            kind: "pipewire".to_owned(),
            host: Some(host.to_owned()),
            target: slot.to_owned(),
            requested: target.to_owned(),
            status: StepStatus::Applied,
            detail: format!("{before} → {}", outcome.requested),
            ok: true,
        }
    } else {
        let reason = outcome.write_error.clone().unwrap_or_else(|| {
            format!("read back {}", outcome.after.as_deref().unwrap_or("(none)"))
        });
        StepReport {
            kind: "pipewire".to_owned(),
            host: Some(host.to_owned()),
            target: slot.to_owned(),
            requested: target.to_owned(),
            status: StepStatus::Failed,
            detail: reason,
            ok: false,
        }
    }
}

/// Checks whether a live `DanteStatus` definitively matches `(rx, tx)` so
/// unchanged scene entries can skip redundant per-route mDNS discovery.
///
/// Returns `None` whenever the receiver or transmitter cannot be resolved
/// unambiguously, falling back to full `route_local` execution.
fn matches_dante_state(
    dante: &DanteStatus,
    config: &Config,
    rx_spec: &str,
    tx_spec: Option<&str>,
) -> Option<bool> {
    let (rx_device, rx_channel) = resolve_dante_rx(config, rx_spec)?;
    let device = dante
        .devices
        .iter()
        .find(|d| d.error.is_none() && d.name.eq_ignore_ascii_case(&rx_device))?;
    let receiver = device.receivers.iter().find(|r| {
        r.channel.to_string() == rx_channel
            || r.name.as_deref().is_some_and(|name| name == rx_channel)
    })?;

    match tx_spec {
        None => Some(receiver.source.is_none()),
        Some(tx_spec) => {
            let (tx_device, tx_channel) = resolve_dante_tx(config, tx_spec)?;
            let Some(current) = receiver.source.as_ref() else {
                return Some(false);
            };
            Some(
                !current.local
                    && current.device.eq_ignore_ascii_case(&tx_device)
                    && current.channel == tx_channel,
            )
        }
    }
}

fn resolve_dante_rx(config: &Config, spec: &str) -> Option<(String, String)> {
    if let Some(Address::DanteRx { device, channel }) = config.names.get(spec) {
        return Some((device.clone(), channel.clone()));
    }
    if let Ok(Address::DanteRx { device, channel }) = config.parse_address(spec) {
        return Some((device, channel));
    }
    let (channel, device) = spec.rsplit_once('@')?;
    if channel.is_empty() || device.is_empty() {
        return None;
    }
    if let Ok(Address::DanteRx { device, channel }) =
        config.parse_address(&format!("dante/{device}/rx/{channel}"))
    {
        return Some((device, channel));
    }
    Some((device.to_owned(), channel.to_owned()))
}

fn resolve_dante_tx(config: &Config, spec: &str) -> Option<(String, String)> {
    if let Some(Address::DanteTx { device, channel }) = config.names.get(spec) {
        return Some((device.clone(), channel.clone()));
    }
    if let Ok(Address::DanteTx { device, channel }) = config.parse_address(spec) {
        return Some((device, channel));
    }
    let (channel, device) = spec.rsplit_once('@')?;
    if channel.is_empty() || device.is_empty() {
        return None;
    }
    if let Ok(Address::DanteTx { device, channel }) =
        config.parse_address(&format!("dante/{device}/tx/{channel}"))
    {
        return Some((device, channel));
    }
    Some((device.to_owned(), channel.to_owned()))
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("scene.toml");
    let temp = parent.join(format!(
        ".{file_name}.{}.{nanos}.{seq}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| format!("cannot create `{}`: {error}", temp.display()))?;
    if let Err(error) = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(&temp);
        return Err(format!("cannot write `{}`: {error}", path.display()));
    }
    drop(file);
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("cannot replace `{}`: {error}", path.display())
    })
}

impl SnapshotReport {
    pub fn render_styled(&self, ui: Palette) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{} Saved scene {}", ui.green("✓"), ui.bold(&self.path),);
        let _ = writeln!(
            out,
            "  {} {} · {} {}",
            ui.cyan(&self.dante_routes.to_string()),
            if self.dante_routes == 1 {
                "Dante route"
            } else {
                "Dante routes"
            },
            ui.cyan(&self.hosts.to_string()),
            if self.hosts == 1 { "host" } else { "hosts" },
        );
        if let Some(description) = &self.scene.description {
            let _ = writeln!(out, "  {}", ui.dim(description));
        }
        for warning in &self.warnings {
            let _ = writeln!(out, "  {} {warning}", ui.yellow("!"));
        }
        out
    }
}

pub fn render_list(summaries: &[SceneSummary], ui: Palette) -> String {
    if summaries.is_empty() {
        return format!(
            "{}\n",
            ui.dim("No saved scenes yet. Create one with `xlr snapshot <name>`.")
        );
    }
    let name_width = summaries
        .iter()
        .map(|s| s.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    let _ = writeln!(out, "{}", ui.section("scenes", None));
    for summary in summaries {
        let name = Palette::pad_right(
            &ui.bold(&summary.name),
            summary.name.chars().count(),
            name_width,
        );
        if let Some(error) = &summary.error {
            let _ = writeln!(out, "  {} {name}  {}", ui.bold_red("✗"), ui.red(error));
            continue;
        }
        let counts = format!(
            "{} Dante · {} {}",
            summary.dante_routes,
            summary.host_count,
            if summary.host_count == 1 {
                "host"
            } else {
                "hosts"
            }
        );
        match &summary.description {
            Some(desc) => {
                let _ = writeln!(
                    out,
                    "  {} {name}  {}  {}",
                    ui.cyan("·"),
                    ui.dim(&counts),
                    desc,
                );
            }
            None => {
                let _ = writeln!(out, "  {} {name}  {}", ui.cyan("·"), ui.dim(&counts));
            }
        }
    }
    out
}

impl ApplyReport {
    pub fn render_styled(&self, ui: Palette) -> String {
        let mut out = String::new();
        let title = if self.dry_run {
            "scene dry-run"
        } else {
            "scene apply"
        };
        let _ = writeln!(out, "{}", ui.section(title, Some(&self.path)));
        if self.steps.is_empty() {
            let _ = writeln!(out, "  {}", ui.dim("(empty scene — nothing to apply)"));
            return out;
        }

        let target_width = self.steps.iter().map(step_label_len).max().unwrap_or(0);

        for step in &self.steps {
            let badge = match step.status {
                StepStatus::Unchanged => ui.dim("·"),
                StepStatus::WouldChange => ui.yellow("~"),
                StepStatus::Applied => ui.green("✓"),
                StepStatus::Skipped => ui.yellow("!"),
                StepStatus::Failed => ui.bold_red("✗"),
            };
            let label = step_label(step, ui);
            let padded = Palette::pad_right(&label, step_label_len(step), target_width);
            let detail = match step.status {
                StepStatus::Unchanged => ui.dim(&step.detail),
                StepStatus::WouldChange => ui.yellow(&step.detail),
                StepStatus::Applied => step.detail.clone(),
                StepStatus::Skipped => ui.yellow(&step.detail),
                StepStatus::Failed => ui.red(&step.detail),
            };
            let _ = writeln!(out, "  {badge} {padded}  {detail}");
        }

        let unchanged = self
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::Unchanged)
            .count();
        let would_change = self
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::WouldChange)
            .count();
        let applied = self
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::Applied)
            .count();
        let skipped = self
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::Skipped)
            .count();
        let failed = self
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::Failed)
            .count();

        let mut parts = Vec::new();
        if applied > 0 {
            parts.push(ui.green(&format!("{applied} applied")));
        }
        if would_change > 0 {
            parts.push(ui.yellow(&format!("{would_change} would change")));
        }
        if unchanged > 0 {
            parts.push(ui.dim(&format!("{unchanged} unchanged")));
        }
        if skipped > 0 {
            parts.push(ui.yellow(&format!("{skipped} skipped")));
        }
        if failed > 0 {
            parts.push(ui.bold_red(&format!("{failed} failed")));
        }
        let _ = writeln!(out, "\n{}", parts.join(&ui.dim(" · ")));
        out
    }
}

fn step_label(step: &StepReport, ui: Palette) -> String {
    match &step.host {
        Some(host) => format!("{}{}", ui.dim(&format!("{host}:")), ui.bold(&step.target)),
        None => ui.bold(&step.target),
    }
}

fn step_label_len(step: &StepReport) -> usize {
    match &step.host {
        Some(host) => host.chars().count() + 1 + step.target.chars().count(),
        None => step.target.chars().count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dante::{Device, Receiver},
        pipewire::{Endpoint, PipewireStatus},
        studio::HostStatus,
    };
    use std::net::Ipv4Addr;

    fn sample_studio() -> Studio {
        Studio {
            dante: DanteStatus {
                interface: Ipv4Addr::LOCALHOST,
                devices: vec![
                    Device {
                        name: "AVIOUSBC-0563aa".to_owned(),
                        host: Some("desktop".to_owned()),
                        product: None,
                        model: None,
                        manufacturer: None,
                        address: "192.168.1.50:4440".to_owned(),
                        transmitters: Vec::new(),
                        receivers: vec![
                            Receiver {
                                channel: 1,
                                name: Some("Left".to_owned()),
                                source: Some(Source {
                                    device: "saavys-Mac-mini".to_owned(),
                                    channel: "Scarlett 18i20:Channel 9".to_owned(),
                                    local: false,
                                    names: vec!["mac-send-left".to_owned()],
                                }),
                                names: vec!["desktop-in-left".to_owned()],
                            },
                            Receiver {
                                channel: 2,
                                name: Some("Right".to_owned()),
                                source: None,
                                names: vec!["desktop-in-right".to_owned()],
                            },
                            Receiver {
                                channel: 3,
                                name: Some("LocalOnly".to_owned()),
                                source: Some(Source {
                                    device: "AVIOUSBC-0563aa".to_owned(),
                                    channel: "App".to_owned(),
                                    local: true,
                                    names: Vec::new(),
                                }),
                                names: Vec::new(),
                            },
                            Receiver {
                                channel: 4,
                                name: Some("IdleUnnamed".to_owned()),
                                source: None,
                                names: Vec::new(),
                            },
                        ],
                        error: None,
                    },
                    Device {
                        name: "Broken".to_owned(),
                        host: None,
                        product: None,
                        model: None,
                        manufacturer: None,
                        address: "192.168.1.99:4440".to_owned(),
                        transmitters: Vec::new(),
                        receivers: Vec::new(),
                        error: Some("timeout".to_owned()),
                    },
                ],
                error: None,
            },
            hosts: vec![HostStatus {
                name: "desktop".to_owned(),
                local: true,
                fingerprint: None,
                focusrite: None,
                pipewire: Some(PipewireStatus {
                    outputs: vec![Endpoint {
                        node: "alsa_output.dante".to_owned(),
                        description: Some("Dante".to_owned()),
                        device: None,
                        state: Some("running".to_owned()),
                        default: true,
                        streams: Vec::new(),
                        names: vec!["desktop-out".to_owned()],
                    }],
                    inputs: vec![Endpoint {
                        node: "alsa_input.dante".to_owned(),
                        description: Some("Dante".to_owned()),
                        device: None,
                        state: Some("idle".to_owned()),
                        default: true,
                        streams: Vec::new(),
                        names: Vec::new(),
                    }],
                    unlinked_streams: Vec::new(),
                    unavailable: None,
                    error: None,
                }),
                intent: Vec::new(),
                unavailable: None,
                error: None,
            }],
        }
    }

    #[test]
    fn snapshot_captures_named_and_subscribed_state_and_round_trips() {
        let studio = sample_studio();
        let (scene, warnings) = Scene::from_studio(&studio, Some("Daily desk".to_owned()));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Broken"));
        assert_eq!(scene.dante.len(), 2);
        assert_eq!(scene.dante["desktop-in-left"], "mac-send-left");
        assert_eq!(scene.dante["desktop-in-right"], "");
        let desktop_pw = scene.hosts["desktop"].pipewire.as_ref().unwrap();
        assert_eq!(desktop_pw.default_sink.as_deref(), Some("desktop-out"));
        assert_eq!(
            desktop_pw.default_source.as_deref(),
            Some("alsa_input.dante")
        );

        let dir = std::env::temp_dir().join(format!("xlr-scene-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = resolve_scene_path(&dir, "daily").unwrap();
        scene.save(&path).unwrap();
        let loaded = Scene::load(&path).unwrap();
        assert_eq!(loaded, scene);

        let listed = list(&dir).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "daily");
        assert_eq!(listed[0].dante_routes, 2);
        assert_eq!(listed[0].host_count, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scene_path_resolution_validates_names_and_accepts_paths() {
        let home = Path::new("/tmp/xlr");
        assert_eq!(
            resolve_scene_path(home, "desk-daily").unwrap(),
            PathBuf::from("/tmp/xlr/scenes/desk-daily.toml")
        );
        assert_eq!(
            resolve_scene_path(home, "./custom.toml").unwrap(),
            PathBuf::from("./custom.toml")
        );
        assert!(resolve_scene_path(home, "").is_err());
        assert!(resolve_scene_path(home, "..").is_err());
        assert!(resolve_scene_path(home, "bad name!").is_err());
    }

    #[test]
    fn matches_dante_state_checks_live_subscriptions() {
        let studio = sample_studio();
        let config = Config::parse(
            r#"
[names]
desktop-in-left = "dante/AVIOUSBC-0563aa/rx/Left"
desktop-in-right = "dante/AVIOUSBC-0563aa/rx/Right"
mac-send-left = "dante/saavys-Mac-mini/tx/Scarlett 18i20:Channel 9"
"#,
        )
        .unwrap();
        assert_eq!(
            matches_dante_state(
                &studio.dante,
                &config,
                "desktop-in-left",
                Some("mac-send-left")
            ),
            Some(true)
        );
        assert_eq!(
            matches_dante_state(&studio.dante, &config, "desktop-in-right", None),
            Some(true)
        );
        assert_eq!(
            matches_dante_state(
                &studio.dante,
                &config,
                "desktop-in-right",
                Some("mac-send-left")
            ),
            Some(false)
        );
    }
}
