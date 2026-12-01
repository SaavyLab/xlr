//! Per-host change journal (`<home>/journal.jsonl`) for `xlr undo` and
//! `xlr history`.
//!
//! Every confirmed mutation writes one line under an exclusive file lock and
//! trims to the latest `MAX_ENTRIES` entries atomically.

use crate::{
    identity::write_private,
    ui::{Palette, StatusKind},
};
use serde::{Deserialize, Serialize};
use std::{
    fmt::Write as _,
    fs, io,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_ENTRIES: usize = 256;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceRef {
    pub device: String,
    pub channel: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Change {
    DanteRoute {
        device: String,
        receiver_channel: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receiver_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<SourceRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<SourceRef>,
    },
    PipewireDefault {
        direction: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        after: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Entry {
    pub id: u64,
    pub timestamp: u64,
    pub actor: String,
    pub change: Change,
    #[serde(default)]
    pub reverted: bool,
}

/// Appends one confirmed mutation to the host journal and returns the entry.
pub fn record(home: &Path, actor: &str, change: Change) -> Result<Entry, String> {
    let _lock = lock(home)?;
    let mut entries = load_unlocked(home)?;
    let next_id = entries.last().map_or(1, |entry| entry.id + 1);
    let entry = Entry {
        id: next_id,
        timestamp: now(),
        actor: actor.to_owned(),
        change,
        reverted: false,
    };
    entries.push(entry.clone());
    if entries.len() > MAX_ENTRIES {
        let drop_count = entries.len() - MAX_ENTRIES;
        entries.drain(0..drop_count);
    }
    save_unlocked(home, &entries)?;
    Ok(entry)
}

/// Returns the most recent entry that has not yet been reverted.
pub fn latest_unreverted(home: &Path) -> Result<Option<Entry>, String> {
    let _lock = lock(home)?;
    let entries = load_unlocked(home)?;
    Ok(entries.into_iter().rev().find(|entry| !entry.reverted))
}

/// Marks an entry as reverted so subsequent `xlr undo` steps walk further back.
pub fn mark_reverted(home: &Path, id: u64) -> Result<(), String> {
    let _lock = lock(home)?;
    let mut entries = load_unlocked(home)?;
    let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
        return Err(format!("journal entry #{id} no longer exists"));
    };
    entry.reverted = true;
    save_unlocked(home, &entries)
}

/// Returns the most recent `limit` journal entries (newest first).
pub fn recent(home: &Path, limit: usize) -> Result<Vec<Entry>, String> {
    let _lock = lock(home)?;
    let entries = load_unlocked(home)?;
    Ok(entries.into_iter().rev().take(limit).collect())
}

pub fn render_history(entries: &[Entry], ui: Palette) -> String {
    if entries.is_empty() {
        return format!("{}\n", ui.dim("No changes recorded in the journal yet."));
    }
    let mut out = String::new();
    for entry in entries {
        let badge = if entry.reverted {
            ui.dim("↺ undone")
        } else {
            ui.status_badge(StatusKind::Ok, "active", 8)
        };
        let summary = match &entry.change {
            Change::DanteRoute {
                device,
                receiver_channel,
                receiver_name,
                before,
                after,
            } => {
                let rx = receiver_name
                    .as_deref()
                    .map_or_else(|| format!("rx {receiver_channel}"), str::to_owned);
                let show = |src: &Option<SourceRef>| match src {
                    Some(src) => format!("{}@{}", src.channel, src.device),
                    None => "(nothing)".to_owned(),
                };
                format!(
                    "route {}{}  {} {} {}",
                    ui.bold(&rx),
                    ui.dim(&format!("@{device}")),
                    ui.dim(&show(before)),
                    ui.cyan("→"),
                    show(after)
                )
            }
            Change::PipewireDefault {
                direction,
                before,
                after,
            } => format!(
                "default {direction}  {} {} {}",
                ui.dim(before.as_deref().unwrap_or("(none)")),
                ui.cyan("→"),
                ui.bold(after)
            ),
        };
        let _ = writeln!(
            out,
            "{}  {badge}  {}  {summary}",
            ui.dim(&format!("#{:<4}", entry.id)),
            ui.dim(&entry.actor),
        );
    }
    out
}

fn journal_path(home: &Path) -> std::path::PathBuf {
    home.join("journal.jsonl")
}

fn lock(home: &Path) -> Result<fs::File, String> {
    fs::create_dir_all(home).map_err(|error| format!("{}: {error}", home.display()))?;
    let path = home.join(".journal.lock");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.lock()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(file)
}

fn load_unlocked(home: &Path) -> Result<Vec<Entry>, String> {
    let path = journal_path(home);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut entries = Vec::new();
    for (line_no, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry: Entry = serde_json::from_str(line)
            .map_err(|error| format!("{}:{}: {error}", path.display(), line_no + 1))?;
        entries.push(entry);
    }
    Ok(entries)
}

fn save_unlocked(home: &Path, entries: &[Entry]) -> Result<(), String> {
    let path = journal_path(home);
    let mut text = String::new();
    for entry in entries {
        let line = serde_json::to_string(entry).map_err(|error| error.to_string())?;
        text.push_str(&line);
        text.push('\n');
    }
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temporary = home.join(format!(".journal.{}.{seq}.tmp", std::process::id()));
    if let Err(error) = write_private(&temporary, text.as_bytes()) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary, &path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("{}: {error}", path.display()));
    }
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(home) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_records_reverts_and_bounds_entries() {
        let home =
            std::env::temp_dir().join(format!("xlr-journal-test-{}-{}", std::process::id(), now()));
        let first = record(
            &home,
            "local",
            Change::PipewireDefault {
                direction: "sink".to_owned(),
                before: Some("a".to_owned()),
                after: "b".to_owned(),
            },
        )
        .unwrap();
        let second = record(
            &home,
            "peer:abcd",
            Change::DanteRoute {
                device: "AVIO".to_owned(),
                receiver_channel: 1,
                receiver_name: Some("Left".to_owned()),
                before: None,
                after: Some(SourceRef {
                    device: "mac".to_owned(),
                    channel: "Ch 9".to_owned(),
                }),
            },
        )
        .unwrap();
        assert_eq!(first.id, 1);
        assert_eq!(second.id, 2);
        assert_eq!(latest_unreverted(&home).unwrap().unwrap().id, 2);

        mark_reverted(&home, 2).unwrap();
        assert_eq!(latest_unreverted(&home).unwrap().unwrap().id, 1);

        mark_reverted(&home, 1).unwrap();
        assert!(latest_unreverted(&home).unwrap().is_none());
        assert_eq!(recent(&home, 10).unwrap().len(), 2);

        fs::remove_dir_all(home).unwrap();
    }
}
