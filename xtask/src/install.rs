//! Putting a release into /Applications.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{bail, Context};

use crate::{cmd, sign, APP_NAME, EXECUTABLE};

/// What the executable was called while the browser was Bark.
const OLD_EXECUTABLE: &str = "bark-browser";

/// The copy lands next to the old bundle first, so a failed copy leaves a
/// working install behind.
pub fn install(app: &Path) -> anyhow::Result<PathBuf> {
    let info = plist::Value::from_file(app.join("Contents/Info.plist"))?;
    anyhow::ensure!(
        info.as_dictionary()
            .and_then(|info| info.get("CFBundleIdentifier"))
            .and_then(plist::Value::as_string)
            == Some(crate::IDENTIFIER),
        "{} is not the standard {APP_NAME} bundle",
        app.display()
    );
    install_into(
        app,
        Path::new("/Applications"),
        ensure_stopped,
        sign::verify_bundle,
    )
}

fn ensure_stopped() -> anyhow::Result<()> {
    // Under either name: a copy installed before the rename still runs as
    // the old one, and would be replaced under its feet.
    for executable in [EXECUTABLE, OLD_EXECUTABLE] {
        let running = Command::new("pgrep")
            .args(["-x", executable])
            .output()
            .context("could not run pgrep")?;
        if running.status.success() {
            bail!("{APP_NAME} is running; quit it first");
        }
        anyhow::ensure!(running.status.code() == Some(1), "pgrep failed");
    }
    Ok(())
}

fn install_into(
    app: &Path,
    applications: &Path,
    ensure_stopped: impl Fn() -> anyhow::Result<()>,
    verify: impl Fn(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<PathBuf> {
    ensure_stopped()?;
    verify(app)?;
    let installed = applications.join(format!("{APP_NAME}.app"));
    let stage = applications.join(format!(".{APP_NAME}.install-{}", std::process::id()));
    fs::create_dir(&stage)?;
    let incoming = stage.join(format!("{APP_NAME}.app"));
    let backup = stage.join("previous.app");
    let result = (|| {
        // ditto keeps the framework's symlinks and the signature intact.
        cmd::run(Command::new("ditto").arg(app).arg(&incoming))
            .with_context(|| format!("could not copy to {}", incoming.display()))?;
        verify(&incoming)?;
        ensure_stopped()?;
        let replace = installed.exists();
        if replace {
            fs::rename(&installed, &backup)?;
        }
        if let Err(error) = fs::rename(&incoming, &installed) {
            if replace {
                fs::rename(&backup, &installed).with_context(|| {
                    format!("previous installation kept at {}", backup.display())
                })?;
            }
            return Err(error.into());
        }
        Ok(installed)
    })();
    if result.is_ok() || !backup.exists() {
        fs::remove_dir_all(&stage)
            .with_context(|| format!("could not clean up {}", stage.display()))?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_preconditions_leave_the_installation_intact() {
        let root = crate::test_dir("install-verify");
        let installed = root.join(format!("{APP_NAME}.app"));
        let source = root.join("source.app");
        fs::create_dir(&installed).unwrap();
        fs::write(installed.join("resource"), "old").unwrap();
        fs::create_dir(&source).unwrap();
        fs::write(source.join("resource"), "new").unwrap();
        let stopped = || Ok(());
        let valid = |path: &Path| {
            anyhow::ensure!(fs::read_to_string(path.join("resource"))? == "new");
            Ok(())
        };
        let running = || bail!("running");
        assert!(install_into(&source, &root, running, valid).is_err());
        assert!(install_into(&source, &root, stopped, sign::verify_bundle).is_err());
        let damage_copy = |path: &Path| {
            if path != source {
                fs::remove_file(path.join("resource"))?;
            }
            valid(path)
        };
        assert!(install_into(&source, &root, stopped, damage_copy).is_err());
        assert_eq!(
            fs::read_to_string(installed.join("resource")).unwrap(),
            "old"
        );
        let copied = install_into(&source, &root, stopped, valid).unwrap();
        valid(&copied).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
