//! Shared subprocess, filesystem, hashing, and team-gated config helpers.

use std::{fs, path::Path, process::Command};

use anyhow::Context;
use sha2::{Digest, Sha256};

use crate::bundle::Signing;

pub fn run(command: &mut Command) -> anyhow::Result<()> {
    let status = command
        .status()
        .with_context(|| format!("could not run {:?}", command.get_program()))?;
    anyhow::ensure!(status.success(), "{:?} failed", command.get_program());
    Ok(())
}

pub fn capture(command: &mut Command) -> anyhow::Result<String> {
    let output = command
        .output()
        .with_context(|| format!("could not run {:?}", command.get_program()))?;
    anyhow::ensure!(
        output.status.success(),
        "{:?} failed: {}",
        command.get_program(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn sorted_dir(dir: &Path) -> anyhow::Result<Vec<fs::DirEntry>> {
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    Ok(entries)
}

pub fn json_field(config: &serde_json::Value, name: &str) -> String {
    config[name].as_str().unwrap_or_default().trim().to_string()
}

pub fn decide_team_gated<T>(
    config: Option<T>,
    signing: &Signing,
    label: &str,
    empty_msg: &str,
    team_of: impl FnOnce(&T) -> &str,
    on_msg: impl FnOnce(&T) -> String,
) -> (Option<T>, String) {
    let Some(config) = config else {
        return (None, format!("{label}: off, {empty_msg}"));
    };
    match signing.refusal(team_of(&config)) {
        Some(why) => (None, format!("{label}: off, {why}")),
        None => {
            let line = format!("{label}: on, {}", on_msg(&config));
            (Some(config), line)
        }
    }
}
